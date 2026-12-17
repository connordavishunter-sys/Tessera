//! kiln's GUI toolkit, the part that talks to the system: an app's window
//! (a surface of the display server, shown again if that restarts), the
//! loop that waits for its frames and input, and fonts read from the file
//! system. What an app draws, it draws with `gfx` into `App::canvas`,
//! clipped to `App::content`; then `present` shows what changed.
//!
//! The window has a frame (`gfx::Frame`): a transparent surface with the
//! shadow in its margin, a title bar the window is dragged by (a double
//! click maximizes it, or puts it back), whose title shows whether the
//! window has the keyboard, and the controls: minimize, maximize and
//! close (which the app hears as `Event::Close`). The display server
//! resizes the window by its edges: the toolkit draws the frame at the new
//! size in a new buffer, and the app its content (`Event::Resized`), and
//! the next `present` hands the buffer over. The app's events come with
//! positions in its content area; `Keyboard` turns them into the widgets'
//! input (`gfx::widget`).
#![no_std]

pub use gfx;

use gfx::frame::Control;
use gfx::{Canvas, Font, Frame, Rect, Theme};
use ulib::alloc::string::String;
use ulib::alloc::vec;
use ulib::proto::{display, fs, input};
use ulib::*;

/// What `App::next` returns.
pub enum Event {
    /// Input for the window (`input::KEY`, `display::FOCUS`, ...).
    Input(input::Event),
    /// The last `present` is on screen: a good time to draw the next.
    Frame,
    /// The display server was restarted, and the window shown again.
    Shown,
    /// The window has a new size (`App::content`): draw the content again.
    Resized,
    /// The close button was pressed.
    Close,
    /// A call to the app's endpoint (an app that `serve`s): the message is
    /// `App::msg`; answer it with `reply(r, ..)` through this reply handle,
    /// now or later.
    Call(u64),
    /// The tick `set_tick` asked for.
    Tick,
}

/// Two presses on the title bar this close (ns, pixels) are a double click.
const DOUBLE_NS: u64 = 500_000_000;
const DOUBLE_PX: i32 = 4;

/// A buffer for the window's pixels: a memory object and where it is mapped.
struct Buffer {
    mem: u64,
    px: &'static mut [u32],
}

impl Buffer {
    fn new(w: u32, h: u32) -> Result<Buffer, u64> {
        let mem = mem_create((w as u64 * h as u64 * 4).div_ceil(4096));
        if is_err(mem) {
            return Err(mem);
        }
        let va = mem_map(mem);
        if is_err(va) {
            handle_close(mem);
            return Err(va);
        }
        Ok(Buffer { mem, px: unsafe { core::slice::from_raw_parts_mut(va as *mut u32, (w * h) as usize) } })
    }

    fn free(self) {
        mem_unmap(self.px.as_ptr() as u64);
        handle_close(self.mem);
    }
}

pub struct App {
    pub canvas: Canvas,
    /// The interface's font (the title's), for the app's drawing too.
    pub ui: Font,
    pub theme: Theme,
    pub focused: bool,
    frame: Frame,
    title: String,
    disp: u64,
    to: u64,
    buf: Buffer,
    /// A buffer at a new size, drawn but not handed over yet.
    next_buf: Option<Buffer>,
    /// The content's least size.
    min: (i32, i32),
    /// The last press on the title bar: when, and where.
    last_press: (u64, i32, i32),
    win: Option<display::Window>,
    ep: u64,
    m: Message,
    evs: [input::Event; input::EVENTS_PER_MSG],
    /// Events read but not yet returned: `evs[next..have]`.
    next: usize,
    have: usize,
    /// More are waiting at the server.
    more: bool,
    x: i32,
    y: i32,
    /// `set_tick`'s period (us; 0: none), and when the display server was
    /// last checked on (ns).
    tick: u64,
    checked: u64,
}

/// How often a window checks it is still shown (us).
const CHECK_US: u64 = 1_000_000;

impl App {
    /// A window called `title` with a `w` x `h` content area, its top left
    /// corner (the frame's, not the shadow's) at (`x`, `y`), shown on the
    /// display server behind `disp` at the first `present`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(disp: u64, theme: Theme, ui: Font, title: &str, w: i32, h: i32, x: i32, y: i32) -> Result<App, u64> {
        let frame = Frame::new(&theme, w, h + theme.title_h);
        let (w, h) = Frame::size(&theme, w, h + theme.title_h);
        let canvas = Canvas::new(w, h).ok_or(E_INVAL)?;
        let (x, y) = (x - theme.margin, y - theme.margin);
        // My endpoint, where the display server notifies me.
        let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
        if is_err(ep) {
            return Err(ep);
        }
        let to = handle_mint(ep, R_SEND | R_GRANT, 0);
        if is_err(to) {
            return Err(to);
        }
        let buf = Buffer::new(w, h)?;
        // Once a second: is it the same display server? (A window waiting
        // for input makes no calls that would say.)
        timer(ep, CHECK_US, CHECK_US);
        let none = input::Event::default();
        let min = (160, 80);
        let mut app = App { canvas, ui, theme, focused: false, frame, title: String::from(title), disp, to, buf, next_buf: None, min, last_press: (0, 0, 0), win: None, ep, m: Message::new(0), evs: [none; input::EVENTS_PER_MSG], next: 0, have: 0, more: false, x, y, tick: 0, checked: 0 };
        app.frame.draw(&mut app.canvas, &app.theme, &mut app.ui, &app.title, false);
        app.frame.clip(&mut app.canvas);
        Ok(app)
    }

    /// Serve `protocol` on the window's endpoint as well (before the first
    /// `present`): calls through the handle this returns (with `rights`
    /// and `badge`) come as `Event::Call`.
    pub fn serve(&mut self, protocol: &str, rights: u64, badge: u64) -> Result<u64, u64> {
        if self.win.is_some() {
            return Err(E_INVAL);
        }
        let ep = ep_create(proto::protocol_index(protocol).ok_or(E_INVAL)?);
        if is_err(ep) {
            return Err(ep);
        }
        let to = handle_mint(ep, R_SEND | R_GRANT, 0);
        let client = handle_mint(ep, rights, badge);
        if is_err(to) || is_err(client) {
            handle_close(ep);
            return Err(if is_err(to) { to } else { client });
        }
        handle_close(core::mem::replace(&mut self.to, to));
        handle_close(core::mem::replace(&mut self.ep, ep));
        self.set_tick(self.tick);
        Ok(client)
    }

    /// The message of the last `Event::Call`, for its reply too.
    pub fn msg(&mut self) -> &mut Message {
        &mut self.m
    }

    /// `Event::Tick` every `us` microseconds from now (0: no more).
    pub fn set_tick(&mut self, us: u64) {
        self.tick = us;
        let p = if us == 0 { CHECK_US } else { us };
        timer(self.ep, p, p);
    }

    /// Where the app draws: the window below its title bar.
    pub fn content(&self) -> Rect {
        self.frame.content()
    }

    /// The content's least size, when the window is resized (before the
    /// first `present`).
    pub fn set_min(&mut self, w: i32, h: i32) {
        self.min = (w, h);
    }

    /// Change the theme: the frame is drawn again (the app draws its
    /// content again after).
    pub fn set_theme(&mut self, t: Theme) {
        let (b, old) = (self.frame.body, self.theme);
        self.theme = t;
        if (t.margin, t.title_h, t.radius, t.shadow_blur, t.shadow_y, t.shadow_alpha)
            != (old.margin, old.title_h, old.radius, old.shadow_blur, old.shadow_y, old.shadow_alpha)
        {
            let (hover, pressed) = (self.frame.hover, self.frame.pressed);
            self.frame = Frame::with(&t, b.w(), b.h(), self.frame.maximized);
            (self.frame.hover, self.frame.pressed) = (hover, pressed);
            self.frame.clip(&mut self.canvas);
        }
        self.frame.draw(&mut self.canvas, &self.theme, &mut self.ui, &self.title, self.focused);
    }

    /// Name the window (its title bar, and the taskbar's button).
    pub fn set_title(&mut self, title: &str) {
        if self.title == title {
            return;
        }
        self.title = String::from(title);
        if let Some(w) = self.win.as_mut() {
            let _ = w.set_title(&self.title);
        }
        self.redraw_title();
    }

    /// Take the window away (the program may go on, or end).
    pub fn close(&mut self) {
        if let Some(w) = self.win.take() {
            let _ = w.destroy();
        }
    }

    /// Whether the window is maximized.
    pub fn maximized(&self) -> bool {
        self.frame.maximized
    }

    /// Its surface's id (0 before the first `present`).
    pub fn id(&self) -> u64 {
        self.win.as_ref().map_or(0, |w| w.id)
    }

    /// Where its frame's top left corner is on the screen (as far as it
    /// knows: drags say).
    pub fn place(&self) -> (i32, i32) {
        let (x, y) = self.win.as_ref().map_or((self.x, self.y), |w| (w.x, w.y));
        (x + self.frame.body.x0, y + self.frame.body.y0)
    }

    /// Show what was drawn since the last time; `Frame` comes once it is
    /// on screen.
    pub fn present(&mut self) -> Result<(), u64> {
        let Some(r) = self.canvas.take_damage() else { return Ok(()) };
        let w = self.canvas.w() as usize;
        if let Some(nb) = self.next_buf.take() {
            // A new size: all of it, in the new buffer, handed over.
            let all = Rect::new(0, 0, self.canvas.w(), self.canvas.h());
            self.canvas.copy_to(all, nb.px, w);
            if let Some(win) = self.win.as_mut()
                && let Err(e) = win.attach_buffer(nb.mem, self.canvas.w() as u32, self.canvas.h() as u32)
            {
                nb.free();
                return Err(e.code);
            }
            core::mem::replace(&mut self.buf, nb).free();
            return Ok(());
        }
        self.canvas.copy_to(r, self.buf.px, w);
        match self.win.as_mut() {
            Some(win) => win.damage(r.x0 as u32, r.y0 as u32, r.w() as u32, r.h() as u32).map_err(|e| e.code),
            None => {
                let (cw, ch) = (self.canvas.w() as u32, self.canvas.h() as u32);
                let t = &self.theme;
                let (min_w, min_h) = (self.min.0 as u32, (self.min.1 + t.title_h) as u32);
                let style = display::Style { flags: display::ALPHA | display::RESIZABLE, margin: t.margin as u32, min_w, min_h };
                let mut win = display::Window::styled(self.disp, self.buf.mem, self.to, cw, ch, self.x, self.y, style).map_err(|e| e.code)?;
                // Named, for the taskbar.
                let _ = win.set_title(&self.title);
                self.win = Some(win);
                Ok(())
            }
        }
    }

    /// Wait for what happens next.
    pub fn next(&mut self) -> Event {
        loop {
            if self.next < self.have {
                let e = self.evs[self.next];
                self.next += 1;
                match self.take(e) {
                    Some(ev) => return ev,
                    None => continue,
                }
            }
            if self.more && self.read() {
                return Event::Shown;
            }
            if self.next < self.have {
                continue;
            }
            let r = recv(self.ep, &mut self.m);
            if is_err(r) {
                continue;
            }
            if r != 0 {
                return Event::Call(r);
            }
            if self.m.badge == IRQ_BADGE | TIMER_IRQ {
                let now = now_ns();
                if now.saturating_sub(self.checked) >= CHECK_US * 1000 - 1_000_000 {
                    self.checked = now;
                    if let Some(w) = self.win.as_mut()
                        && matches!(w.check(), Ok(true))
                    {
                        return Event::Shown;
                    }
                }
                if self.tick != 0 {
                    return Event::Tick;
                }
            } else if self.m.badge == IRQ_BADGE | NOTIFY_IRQ {
                let bits = self.m.args[0];
                if bits & display::INPUT_BIT != 0 {
                    self.more = true;
                }
                if bits & display::FRAME_BIT != 0 {
                    return Event::Frame;
                }
            }
        }
    }

    /// What the frame does with an event (the title shows focus, the
    /// controls the pointer, a press on the title bar drags, a size asked
    /// for is drawn), and what the app hears of it, positions in its
    /// content area (`None`: nothing).
    fn take(&mut self, mut e: input::Event) -> Option<Event> {
        if let Some(w) = self.win.as_mut() {
            w.event(&e);
        }
        match e.kind {
            display::CONFIGURE => {
                let max = e.value as u64 == display::MAXIMIZED;
                return self.resize(e.x, e.y, max).then_some(Event::Resized);
            }
            display::FOCUS => {
                self.focused = e.value != 0;
                self.redraw_title();
            }
            display::POINTER => self.hover(self.frame.control_at(e.x, e.y)),
            display::LEAVE => self.hover(None),
            input::BUTTON if e.code == 1 => {
                let bar = self.frame.title_bar();
                let on_bar = (bar.x0..bar.x1).contains(&e.x) && (bar.y0..bar.y1).contains(&e.y);
                if e.value != 0 {
                    if let Some(c) = self.frame.control_at(e.x, e.y) {
                        self.frame.pressed = Some(c);
                        self.redraw_title();
                        return None;
                    }
                    if on_bar {
                        self.title_press(e.x, e.y);
                        return None;
                    }
                } else if let Some(c) = self.frame.pressed.take() {
                    self.redraw_title();
                    if self.frame.hover == Some(c) {
                        return self.control(c);
                    }
                    return None;
                } else if on_bar {
                    return None;
                }
            }
            _ => {}
        }
        if matches!(e.kind, display::POINTER | input::BUTTON | input::WHEEL) {
            let c = self.frame.content();
            (e.x, e.y) = (e.x - c.x0, e.y - c.y0);
        }
        Some(Event::Input(e))
    }

    /// The pointer is over control `c` (or none).
    fn hover(&mut self, c: Option<Control>) {
        if self.frame.hover != c {
            self.frame.hover = c;
            self.redraw_title();
        }
    }

    fn redraw_title(&mut self) {
        self.frame.title(&mut self.canvas, &self.theme, &mut self.ui, &self.title, self.focused);
        let _ = self.present();
    }

    /// A press on the title bar (not a control): a drag, or the second of
    /// a double click, which maximizes the window or puts it back.
    fn title_press(&mut self, x: i32, y: i32) {
        let t = now_ns();
        let (t0, x0, y0) = self.last_press;
        if t.saturating_sub(t0) < DOUBLE_NS && (x - x0).abs() <= DOUBLE_PX && (y - y0).abs() <= DOUBLE_PX {
            self.last_press = (0, 0, 0);
            self.toggle_maximized();
            return;
        }
        self.last_press = (t, x, y);
        if !self.frame.maximized
            && let Some(w) = self.win.as_mut()
        {
            let _ = w.grab();
        }
    }

    fn toggle_maximized(&mut self) {
        let state = if self.frame.maximized { display::NORMAL } else { display::MAXIMIZED };
        if let Some(w) = self.win.as_mut() {
            let _ = w.set_state(state);
        }
    }

    /// A control was clicked.
    fn control(&mut self, c: Control) -> Option<Event> {
        match c {
            Control::Close => return Some(Event::Close),
            Control::Maximize => self.toggle_maximized(),
            Control::Minimize => {
                self.hover(None);
                if let Some(w) = self.win.as_mut() {
                    let _ = w.set_state(display::MINIMIZED);
                }
            }
        }
        None
    }

    /// The display server asked for the window `w` x `h` (title bar
    /// included): the frame at that size, in a new buffer, which the next
    /// `present` hands over. Whether it could.
    fn resize(&mut self, w: i32, h: i32, maximized: bool) -> bool {
        let t = self.theme;
        let (w, h) = (w.max(self.min.0).min(8192 - 2 * t.margin), h.max(self.min.1 + t.title_h).min(8192 - 2 * t.margin));
        let (cw, ch) = Frame::size(&t, w, h);
        let (Some(canvas), Ok(nb)) = (Canvas::new(cw, ch), Buffer::new(cw, ch)) else { return false };
        if let Some(old) = self.next_buf.replace(nb) {
            old.free();
        }
        self.canvas = canvas;
        self.frame = Frame::with(&t, w, h, maximized);
        self.frame.draw(&mut self.canvas, &self.theme, &mut self.ui, &self.title, self.focused);
        self.frame.clip(&mut self.canvas);
        true
    }

    /// Fetch waiting events; whether the window was shown again meanwhile.
    fn read(&mut self) -> bool {
        let Some(w) = self.win.as_mut() else {
            self.more = false;
            return false;
        };
        let id = w.id;
        match w.read(&mut self.evs) {
            Ok((n, _, left)) => {
                (self.next, self.have, self.more) = (0, n, left > 0);
            }
            Err(_) => self.more = false,
        }
        w.id != id
    }

    /// Draw everything again (after `Shown`, the new server has the
    /// pixels already: nothing to do).
    pub fn redraw_all(&mut self) {
        let (w, h) = (self.canvas.w(), self.canvas.h());
        self.canvas.mark(Rect::new(0, 0, w, h));
    }
}

/// The window's input as the widgets (`gfx::widget`) take it: the keys
/// through the keymap (`abi::keymap`, the USB keyboard's and the
/// terminal's), with Shift and Ctrl tracked; positions moved back from the
/// content's into the canvas's.
#[derive(Default)]
pub struct Keyboard {
    keys: abi::keymap::Keys,
}

/// HID usages of the keys that move the caret.
const KEY_RIGHT: u16 = 0x4F;
const KEY_LEFT: u16 = 0x50;
const KEY_HOME: u16 = 0x4A;
const KEY_END: u16 = 0x4D;
const KEY_DELETE: u16 = 0x4C;
const KEY_PAGE_UP: u16 = 0x4B;
const KEY_PAGE_DOWN: u16 = 0x4E;
const KEY_DOWN: u16 = 0x51;
const KEY_UP: u16 = 0x52;
/// The letters' usages: `a` is 0x04.
const KEY_A: u16 = 0x04;
const KEY_Z: u16 = 0x1D;

impl Keyboard {
    /// `e`, which `App::next` gave as `Event::Input` with the content's
    /// top left corner at `content`'s, for the widgets (`None`: nothing for
    /// them).
    pub fn input(&mut self, e: &input::Event, content: Rect) -> Option<gfx::widget::Input> {
        use gfx::widget::{Input, Key};
        let (x, y) = (e.x + content.x0, e.y + content.y0);
        Some(match e.kind {
            display::POINTER => Input::Move(x, y),
            display::LEAVE => Input::Leave,
            display::FOCUS => Input::Focus(e.value != 0),
            input::WHEEL => Input::Wheel(x, y, e.value),
            input::BUTTON if e.code == 1 => {
                if e.value != 0 {
                    Input::Press(x, y)
                } else {
                    Input::Release(x, y)
                }
            }
            input::KEY => {
                let down = e.value != 0;
                let c = self.keys.key(e.code, down);
                if !down {
                    return None;
                }
                let shift = self.keys.mods & abi::keymap::MOD_SHIFT != 0;
                if self.keys.mods & abi::keymap::MOD_CTRL != 0 && (KEY_A..=KEY_Z).contains(&e.code) {
                    return Some(Input::Ctrl((b'a' + (e.code - KEY_A) as u8) as char));
                }
                match (e.code, c) {
                    (KEY_UP, _) => Input::Key(Key::Up),
                    (KEY_DOWN, _) => Input::Key(Key::Down),
                    (KEY_PAGE_UP, _) => Input::Key(Key::PageUp),
                    (KEY_PAGE_DOWN, _) => Input::Key(Key::PageDown),
                    (_, Some(0x1B)) => Input::Key(Key::Escape),
                    (KEY_RIGHT, _) => Input::Key(Key::Right),
                    (KEY_LEFT, _) => Input::Key(Key::Left),
                    (KEY_HOME, _) => Input::Key(Key::Home),
                    (KEY_END, _) => Input::Key(Key::End),
                    (KEY_DELETE, _) => Input::Key(Key::Delete),
                    (_, Some(b'\t')) => Input::Key(if shift { Key::BackTab } else { Key::Tab }),
                    (_, Some(b'\n')) => Input::Key(Key::Enter),
                    (_, Some(8)) => Input::Key(Key::Backspace),
                    (_, Some(c)) if (b' '..=b'~').contains(&c) => Input::Char(c as char),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}

/// The font at `path` below directory `dir`.
pub fn load_font(dir: u64, path: &str) -> Result<Font, &'static str> {
    let (h, st) = fs::open(dir, path).map_err(|_| "can't open it")?;
    let mut data = vec![0u8; st.size as usize];
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        match fs::read(h, off as u64, &mut data[off..end]) {
            Ok(0) | Err(_) => break,
            Ok(n) => off += n,
        }
    }
    handle_close(h);
    if off < data.len() {
        return Err("can't read it");
    }
    Font::from_bytes(&data)
}
