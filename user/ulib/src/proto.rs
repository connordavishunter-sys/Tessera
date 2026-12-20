//! Typed clients for kiln's protocols. Each module holds its protocol's
//! labels, rights and rules (from `abi::proto`) and a function per
//! request, so a client never builds a message by hand: `time::now(h)`
//! rather than a NOW message and reading its `args`. The replies with
//! several values are encoded and decoded by the same code in `abi::proto`
//! that the server uses (`time::Now`, `fs::get_stat`).
//!
//! Every request returns `Result<_, Error>`: the kernel's error (`E_DEAD`,
//! `E_PERM`...) or the server's (the reply's label), with its reason where
//! the protocol gives one. Requests to a service that can hang (a disk)
//! have a timeout; those to the console and the filters don't.

use crate::*;

pub use abi::proto::{
    glaze, outcome, protocol, protocol_index, request, Error, Protocol, Result, Rule, Text, MAX_REPLAYS, OP_CALL,
    OP_EITHER, OP_REPLAY, OP_SEND, PROTOCOLS, ST_ANY, ST_SAME, ST_UNCERTAIN,
};

/// Send `m` through `h` and wait for the reply in it, at most `ms`
/// (`TIMEOUT_NEVER`: as long as it takes). An error reply is the server's
/// error.
pub fn call_in(h: u64, m: &mut Message, ms: u64) -> Result<()> {
    let r = if ms == TIMEOUT_NEVER { call(h, m) } else { call_timeout(h, m, ms) };
    if is_err(r) {
        Err(Error::new(r))
    } else if is_err(m.label) {
        Err(Error::reply(m))
    } else {
        Ok(())
    }
}

/// As `call_in`, for a protocol whose error replies carry a reason in
/// `data` (and maybe a value in `args[0]`).
pub fn call_why(h: u64, m: &mut Message, ms: u64) -> Result<()> {
    let r = if ms == TIMEOUT_NEVER { call(h, m) } else { call_timeout(h, m, ms) };
    if is_err(r) {
        Err(Error::new(r))
    } else if is_err(m.label) {
        Err(Error::with_why(m))
    } else {
        Ok(())
    }
}

/// A request with no arguments, whose reply says nothing but whether it
/// worked: a crash request (which normally doesn't return at all), RESET.
fn simple(h: u64, label: u64, ms: u64) -> Result<()> {
    call_in(h, &mut request(label, &[], b""), ms)
}

/// Line `i` of a server's report (the LIST of usb, acpi, disk; fs INFO).
fn line(h: u64, label: u64, i: u64, ms: u64) -> Result<Text> {
    let mut m = request(label, &[i], b"");
    call_in(h, &mut m, ms)?;
    Ok(Text::of(&m))
}

/// A request whose answer is a report in its text, even when it failed.
fn report(h: u64, label: u64, ms: u64) -> Result<Text> {
    let mut m = request(label, &[], b"");
    call_why(h, &mut m, ms)?;
    Ok(Text::of(&m))
}

pub mod console {
    pub use abi::proto::console::*;
    use super::*;

    /// Write `text` (at most `MSG_DATA` bytes) to the console, or to
    /// anything else that takes WRITE: a pipe, a file.
    pub fn write(h: u64, text: &[u8]) -> Result<()> {
        call_in(h, &mut request(WRITE, &[], text), TIMEOUT_NEVER)
    }
    /// What has been typed, into `buf`: at least a byte (it waits for
    /// one); how many.
    pub fn read(h: u64, buf: &mut [u8]) -> Result<usize> {
        let mut m = request(READ, &[buf.len() as u64], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        let n = m.bytes().len().min(buf.len());
        buf[..n].copy_from_slice(&m.bytes()[..n]);
        Ok(n)
    }
    /// Keys typed (needs `R_INPUT`).
    pub fn input(h: u64, keys: &[u8]) -> Result<()> {
        call_in(h, &mut request(INPUT, &[], keys), TIMEOUT_NEVER)
    }
    pub fn clear(h: u64) -> Result<()> {
        simple(h, CLEAR, TIMEOUT_NEVER)
    }
    /// Give the screen up (`true`) or take it back (needs `R_SCREEN`).
    pub fn screen(h: u64, give_up: bool) -> Result<()> {
        call_in(h, &mut request(SCREEN, &[give_up as u64], b""), TIMEOUT_NEVER)
    }
    /// Whether someone else (the display server) has the screen.
    pub fn screen_taken(h: u64) -> Result<bool> {
        let mut m = request(SCREEN, &[2], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0] != 0)
    }
    /// Needs `R_POWER`; returns only if it fails.
    pub fn reboot(h: u64) -> Error {
        simple(h, REBOOT, TIMEOUT_NEVER).err().unwrap_or(Error::new(E_INVAL))
    }
    /// Needs `R_POWER`; returns only if it fails.
    pub fn poweroff(h: u64) -> Error {
        simple(h, POWEROFF, TIMEOUT_NEVER).err().unwrap_or(Error::new(E_INVAL))
    }
}

pub mod ping {
    pub use abi::proto::ping::*;
    use super::*;

    /// `x + 1`, from the ping server.
    pub fn echo(h: u64, x: u64) -> Result<u64> {
        let mut m = request(ECHO, &[x], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0])
    }
    pub fn reset(h: u64) -> Result<()> {
        simple(h, RESET, TIMEOUT_NEVER)
    }
}

pub mod pipe {
    pub use abi::proto::pipe::*;
    use super::*;

    /// Make `down` (a client handle to a pipe or anything taking WRITE)
    /// the filter's downstream, with the stage's arguments (needs
    /// `R_WIRE`). The filter takes its own copy of `down`.
    pub fn connect(h: u64, down: u64, args: &[u8]) -> Result<()> {
        let mut m = request(CONNECT, &[], args);
        m.handles[0] = down as u32;
        call_in(h, &mut m, TIMEOUT_NEVER)
    }
    /// Open the stream: the filter opens its downstream first.
    pub fn open(h: u64) -> Result<()> {
        simple(h, OPEN, TIMEOUT_NEVER)
    }
    /// Text into the stream (at most `MSG_DATA` bytes).
    pub fn data(h: u64, text: &[u8]) -> Result<()> {
        call_in(h, &mut request(DATA, &[], text), TIMEOUT_NEVER)
    }
    /// End the stream: the filter flushes and ends its downstream.
    pub fn end(h: u64) -> Result<()> {
        simple(h, END, TIMEOUT_NEVER)
    }
}

pub mod wasm {
    pub use abi::proto::wasm::*;
    use super::*;

    /// Start a new module.
    pub fn begin(h: u64) -> Result<()> {
        simple(h, BEGIN, TIMEOUT_NEVER)
    }
    /// The next bytes of the module (at most `MSG_DATA`).
    pub fn chunk(h: u64, bytes: &[u8]) -> Result<()> {
        call_why(h, &mut request(CHUNK, &[], bytes), TIMEOUT_NEVER)
    }
    /// Run the exported function `func` ("": main) with up to three
    /// arguments, at most `fuel` instructions (0: `FUEL`), printing
    /// through `out` (0: nowhere). A trap is `E_TRAP` with the `TRAP_*` in
    /// `arg`; every error has a reason.
    pub fn run(h: u64, func: &str, args: &[u64], fuel: u64, out: u64) -> Result<Ran> {
        let mut m = request(RUN, &[fuel], func.as_bytes());
        m.args[1..1 + args.len().min(3)].copy_from_slice(&args[..args.len().min(3)]);
        m.handles[0] = out as u32;
        call_why(h, &mut m, TIMEOUT_NEVER)?;
        Ok(Ran::get(&m))
    }
}

pub mod edu {
    pub use abi::proto::edu::*;
    use super::*;

    /// The self-test's report (an error's too).
    pub fn test(h: u64) -> Result<Text> {
        report(h, TEST, 10_000)
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, 10_000)
    }
}

pub mod rng {
    pub use abi::proto::rng::*;
    use super::*;

    const MS: u64 = 5_000;

    /// `count` random bytes (1 to `MSG_DATA`; the driver refuses others,
    /// saying why) into `buf`; returns how many the device gave.
    pub fn read(h: u64, count: u64, buf: &mut [u8; MSG_DATA]) -> Result<usize> {
        let mut m = request(READ, &[count], b"");
        call_why(h, &mut m, MS)?;
        let n = m.bytes().len().min(buf.len());
        buf[..n].copy_from_slice(&m.bytes()[..n]);
        Ok(n)
    }
    /// The self-test's report (an error's too).
    pub fn test(h: u64) -> Result<Text> {
        report(h, TEST, MS)
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, MS)
    }
}

pub mod time {
    pub use abi::proto::time::*;
    use super::*;

    const MS: u64 = 5_000;

    /// The time now, and its date.
    pub fn now(h: u64) -> Result<(Now, Text)> {
        let mut m = request(NOW, &[], b"");
        call_in(h, &mut m, MS)?;
        Ok((Now::get(&m), Text::of(&m)))
    }
    /// Set the clock to `secs` since 1970 (needs `R_SET`); the time now.
    pub fn set(h: u64, secs: i64) -> Result<(Now, Text)> {
        let mut m = request(SET, &[secs as u64], b"");
        call_in(h, &mut m, MS)?;
        Ok((Now::get(&m), Text::of(&m)))
    }
    /// The date of `secs` since 1970.
    pub fn format(h: u64, secs: i64) -> Result<Text> {
        let mut m = request(FORMAT, &[secs as u64], b"");
        call_in(h, &mut m, MS)?;
        Ok(Text::of(&m))
    }
    /// Seconds since 1970 of a date (the `calendar` crate's `parse`); `E_INVAL` with
    /// why if it isn't one.
    pub fn parse(h: u64, date: &str) -> Result<i64> {
        let mut m = request(PARSE, &[], date.as_bytes());
        call_why(h, &mut m, MS)?;
        Ok(m.args[0] as i64)
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, MS)
    }
}

pub mod input {
    pub use abi::proto::input::*;
    use super::*;

    /// Feed `events` (a driver's; needs `R_FEED`), `EVENTS_PER_MSG` a call.
    pub fn feed(h: u64, events: &[Event]) -> Result<()> {
        for chunk in events.chunks(EVENTS_PER_MSG) {
            let mut m = request(FEED, &[], b"");
            for (i, e) in chunk.iter().enumerate() {
                e.put(&mut m.data[i * EVENT_SIZE..]);
            }
            m.len = (chunk.len() * EVENT_SIZE) as u64;
            call_in(h, &mut m, TIMEOUT_NEVER)?;
        }
        Ok(())
    }
    /// Be notified (`NOTIFY_BIT`) through client handle `to` (`R_SEND`,
    /// passed: it needs `R_GRANT`) when events are waiting.
    pub fn subscribe(h: u64, to: u64) -> Result<()> {
        let mut m = request(SUBSCRIBE, &[], b"");
        m.handles[0] = to as u32;
        call_in(h, &mut m, TIMEOUT_NEVER)
    }
    pub fn unsubscribe(h: u64) -> Result<()> {
        simple(h, UNSUBSCRIBE, TIMEOUT_NEVER)
    }
    /// The events waiting, into `out`: (how many, how many were dropped,
    /// how many are still waiting).
    pub fn read(h: u64, out: &mut [Event; EVENTS_PER_MSG]) -> Result<(usize, u64, u64)> {
        let mut m = request(READ, &[], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        let n = (m.args[0] as usize).min(EVENTS_PER_MSG);
        for (i, e) in out[..n].iter_mut().enumerate() {
            *e = Event::get(&m.data[i * EVENT_SIZE..]);
        }
        Ok((n, m.args[1], m.args[2]))
    }
    /// Events fed, subscribers, events dropped, FEED messages.
    pub fn stats(h: u64) -> Result<[u64; 4]> {
        let mut m = request(STATS, &[], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args)
    }
}

pub mod display {
    pub use abi::proto::display::*;
    use super::*;

    /// What `INFO` says.
    pub struct Info {
        pub on: bool,
        pub width: u64,
        pub height: u64,
        pub pointer: (u32, u32),
        pub frames: u64,
        pub events: u64,
        pub ticks: u64,
        pub idle_ticks: u64,
        pub surfaces: u64,
        pub composed: u64,
        pub focus: u64,
    }

    /// How a surface is shown: `CREATE`'s flags, margin, and least window
    /// size (`RESIZABLE`'s).
    #[derive(Clone, Copy, Default, Debug)]
    pub struct Style {
        pub flags: u32,
        pub margin: u32,
        pub min_w: u32,
        pub min_h: u32,
    }

    /// Show `w` x `h` pixels from memory object `mem` at (`x`, `y`),
    /// notified through `to` when damage is on screen; the surface's id.
    pub fn create(h: u64, mem: u64, to: u64, w: u32, h_px: u32, x: i32, y: i32) -> Result<u64> {
        create_styled(h, mem, to, w, h_px, x, y, Style::default())
    }
    /// `create`, transparent or with a margin.
    #[allow(clippy::too_many_arguments)]
    pub fn create_styled(h: u64, mem: u64, to: u64, w: u32, h_px: u32, x: i32, y: i32, style: Style) -> Result<u64> {
        let mut style_bytes = [0u8; 16];
        for (i, v) in [style.flags, style.margin, style.min_w, style.min_h].iter().enumerate() {
            style_bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut m = request(CREATE, &[w as u64, h_px as u64, x as u32 as u64, y as u32 as u64], &style_bytes);
        m.handles[0] = mem as u32;
        m.handles[1] = to as u32;
        call_in(h, &mut m, 5_000)?;
        Ok(m.args[0])
    }
    /// What changed in surface `id` (`w` 0: all of it).
    pub fn damage(h: u64, id: u64, x: u32, y: u32, w: u32, h_px: u32) -> Result<()> {
        let a = [id, (x as u64) << 32 | y as u64, (w as u64) << 32 | h_px as u64];
        call_in(h, &mut request(DAMAGE, &a, b""), 5_000)
    }
    pub fn destroy(h: u64, id: u64) -> Result<()> {
        call_in(h, &mut request(DESTROY, &[id], b""), 5_000)
    }
    pub fn move_to(h: u64, id: u64, x: i32, y: i32) -> Result<()> {
        call_in(h, &mut request(MOVE, &[id, x as u32 as u64, y as u32 as u64], b""), 5_000)
    }
    /// Surface `id`'s events waiting, into `out`: (how many, how many were
    /// dropped, how many are still waiting).
    pub fn read(h: u64, id: u64, out: &mut [input::Event; input::EVENTS_PER_MSG]) -> Result<(usize, u64, u64)> {
        let mut m = request(READ, &[id], b"");
        call_in(h, &mut m, 5_000)?;
        let n = (m.args[0] as usize).min(input::EVENTS_PER_MSG);
        for (i, e) in out[..n].iter_mut().enumerate() {
            *e = input::Event::get(&m.data[i * input::EVENT_SIZE..]);
        }
        Ok((n, m.args[1], m.args[2]))
    }
    /// Move surface `id` with the pointer while the left button is down.
    pub fn grab(h: u64, id: u64) -> Result<()> {
        call_in(h, &mut request(GRAB, &[id], b""), 5_000)
    }
    /// Surface `id` shows `w` x `h` pixels of `mem` from now on; where its
    /// corner is now.
    pub fn attach(h: u64, id: u64, mem: u64, w: u32, h_px: u32) -> Result<(i32, i32)> {
        let mut m = request(ATTACH, &[id, (w as u64) << 32 | h_px as u64], b"");
        m.handles[0] = mem as u32;
        call_in(h, &mut m, 5_000)?;
        Ok((m.args[0] as u32 as i32, m.args[1] as u32 as i32))
    }
    /// Ask for surface `id` to be `NORMAL`, `MAXIMIZED` or `MINIMIZED`.
    pub fn set_state(h: u64, id: u64, state: u64) -> Result<()> {
        call_in(h, &mut request(SET_STATE, &[id, state], b""), 5_000)
    }
    /// Show surface `id`, raise it and give it the keyboard.
    pub fn activate(h: u64, id: u64) -> Result<()> {
        call_in(h, &mut request(ACTIVATE, &[id], b""), 5_000)
    }
    /// Minimize window `id` (any client's).
    pub fn minimize(h: u64, id: u64) -> Result<()> {
        call_in(h, &mut request(MINIMIZE, &[id], b""), 5_000)
    }
    /// Make surface `id` a `WINDOW` or a `PANEL`.
    pub fn set_role(h: u64, id: u64, role: u64) -> Result<()> {
        call_in(h, &mut request(SET_ROLE, &[id, role], b""), 5_000)
    }
    /// Name surface `id` (cut to `TITLE_MAX` bytes, at a character).
    pub fn set_title(h: u64, id: u64, title: &str) -> Result<()> {
        call_in(h, &mut request(SET_TITLE, &[id], cut(title, TITLE_MAX).as_bytes()), 5_000)
    }
    /// `s`, no longer than `n` bytes, cut at a character.
    pub fn cut(s: &str, n: usize) -> &str {
        let mut end = s.len().min(n);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    }
    /// The windows, bottom to top, into `out`: (id, `LIST_*` flags); how
    /// many.
    pub fn list(h: u64, out: &mut [(u64, u32); MAX_SURFACES]) -> Result<usize> {
        let mut m = request(LIST, &[], b"");
        call_in(h, &mut m, 5_000)?;
        let n = (m.args[0] as usize).min(MAX_SURFACES);
        for (i, e) in out[..n].iter_mut().enumerate() {
            let d = &m.data[i * LIST_ENTRY..];
            *e = (u64::from_le_bytes(d[..8].try_into().unwrap()), u32::from_le_bytes(d[8..12].try_into().unwrap()));
        }
        Ok(n)
    }
    /// Surface `id`'s title, into `out`; its length.
    pub fn title(h: u64, id: u64, out: &mut [u8; TITLE_MAX]) -> Result<usize> {
        let mut m = request(TITLE, &[id], b"");
        call_in(h, &mut m, 5_000)?;
        let b = m.bytes();
        let n = b.len().min(TITLE_MAX);
        out[..n].copy_from_slice(&b[..n]);
        Ok(n)
    }

    /// Put `text` on the clipboard (cut to `CLIP_MAX` bytes, at a
    /// character), sent in pieces.
    pub fn clip_set(h: u64, text: &str) -> Result<()> {
        let b = cut(text, CLIP_MAX).as_bytes();
        let mut off = 0;
        loop {
            let end = (off + MSG_DATA).min(b.len());
            call_in(h, &mut request(CLIP_SET, &[off as u64, b.len() as u64], &b[off..end]), 5_000)?;
            off = end;
            if off >= b.len() {
                return Ok(());
            }
        }
    }
    /// The clipboard's text (what is not UTF-8 is dropped), read again if
    /// another program changed it meanwhile.
    pub fn clip_get(h: u64) -> Result<alloc::string::String> {
        'again: for _ in 0..4 {
            let mut data = alloc::vec::Vec::new();
            let mut seen = None;
            loop {
                let mut m = request(CLIP_GET, &[data.len() as u64], b"");
                call_in(h, &mut m, 5_000)?;
                let (total, g) = (m.args[0] as usize, m.args[1]);
                if *seen.get_or_insert(g) != g {
                    continue 'again;
                }
                data.extend_from_slice(m.bytes());
                if data.len() >= total || m.bytes().is_empty() {
                    break;
                }
            }
            return Ok(alloc::string::String::from_utf8_lossy(&data).into_owned());
        }
        Err(Error::new(E_AGAIN))
    }

    /// A surface that outlives the display server: it remembers its memory,
    /// size and place, and when the server has been restarted (a call says
    /// `E_NOENT` or `E_DEAD`, or `check` finds the endpoint's epoch moved
    /// on) it shows itself again, with a new `id`.
    pub struct Window {
        pub disp: u64,
        mem: u64,
        to: u64,
        pub id: u64,
        pub w: u32,
        pub h: u32,
        pub x: i32,
        pub y: i32,
        pub style: Style,
        /// Its role (`set_role`) and title (`set_title`), given again
        /// when it is shown again.
        role: u64,
        title: [u8; TITLE_MAX],
        title_len: usize,
    }

    /// How many times the display server behind `h` has been restarted
    /// (as an id's top half says it).
    fn epoch(h: u64) -> u64 {
        let mut hi = HandleInfo::default();
        handle_info(h, &mut hi);
        hi.epoch & 0xFFFF_FFFF
    }

    impl Window {
        /// Show `w` x `h` pixels of `mem` at (`x`, `y`), notified through
        /// `to` (see `create`).
        pub fn new(disp: u64, mem: u64, to: u64, w: u32, h: u32, x: i32, y: i32) -> Result<Window> {
            Window::styled(disp, mem, to, w, h, x, y, Style::default())
        }

        /// `new`, transparent or with a margin.
        #[allow(clippy::too_many_arguments)]
        pub fn styled(disp: u64, mem: u64, to: u64, w: u32, h: u32, x: i32, y: i32, style: Style) -> Result<Window> {
            let mut win = Window { disp, mem, to, id: 0, w, h, x, y, style, role: WINDOW, title: [0; TITLE_MAX], title_len: 0 };
            win.attach()?;
            Ok(win)
        }

        fn attach(&mut self) -> Result<()> {
            let mut r = Err(Error::new(E_DEAD));
            // A call that meets the server dying fails: the restarted one
            // takes the next.
            for _ in 0..3 {
                r = create_styled(self.disp, self.mem, self.to, self.w, self.h, self.x, self.y, self.style);
                match r {
                    Ok(id) => {
                        self.id = id;
                        if self.role != WINDOW {
                            set_role(self.disp, id, self.role)?;
                        }
                        if self.title_len > 0 {
                            let t = core::str::from_utf8(&self.title[..self.title_len]).unwrap_or("");
                            set_title(self.disp, id, t)?;
                        }
                        return Ok(());
                    }
                    Err(ref e) if e.code == E_DEAD => sleep(10),
                    Err(_) => break,
                }
            }
            r.map(|_| ())
        }

        /// Shown again if the display server was restarted since; call it
        /// now and then (once a second), as nothing else may. Whether it was.
        pub fn check(&mut self) -> Result<bool> {
            if epoch(self.disp) == self.id >> 32 {
                return Ok(false);
            }
            self.attach()?;
            Ok(true)
        }

        /// `f`, and once more after showing the surface again if the
        /// server that had it is gone.
        fn again<T>(&mut self, mut f: impl FnMut(&Self) -> Result<T>) -> Result<T> {
            match f(self) {
                Err(e) if e.code == E_NOENT || e.code == E_DEAD => {
                    self.attach()?;
                    f(self)
                }
                r => r,
            }
        }

        pub fn damage(&mut self, x: u32, y: u32, w: u32, h: u32) -> Result<()> {
            self.again(|s| damage(s.disp, s.id, x, y, w, h))
        }
        pub fn read(&mut self, out: &mut [input::Event; input::EVENTS_PER_MSG]) -> Result<(usize, u64, u64)> {
            self.again(|s| read(s.disp, s.id, out))
        }
        pub fn grab(&mut self) -> Result<()> {
            self.again(|s| grab(s.disp, s.id))
        }
        /// Show `w` x `h` pixels of `mem` from now on (the answer to a
        /// `CONFIGURE`); the server places it.
        pub fn attach_buffer(&mut self, mem: u64, w: u32, h: u32) -> Result<()> {
            let (old, ow, oh) = (self.mem, self.w, self.h);
            (self.mem, self.w, self.h) = (mem, w, h);
            // A restarted server gets the new memory from `create`: the
            // second try attaches it again, which changes nothing.
            match self.again(|s| attach(s.disp, s.id, mem, w, h)) {
                Ok((x, y)) => {
                    (self.x, self.y) = (x, y);
                    Ok(())
                }
                Err(e) => {
                    (self.mem, self.w, self.h) = (old, ow, oh);
                    Err(e)
                }
            }
        }
        pub fn set_state(&mut self, state: u64) -> Result<()> {
            self.again(|s| set_state(s.disp, s.id, state))
        }
        /// Make it a `PANEL` (or a `WINDOW` again).
        pub fn set_role(&mut self, role: u64) -> Result<()> {
            self.role = role;
            self.again(|s| set_role(s.disp, s.id, role))
        }
        /// Name it.
        pub fn set_title(&mut self, title: &str) -> Result<()> {
            let t = cut(title, TITLE_MAX);
            self.title[..t.len()].copy_from_slice(t.as_bytes());
            self.title_len = t.len();
            self.again(|s| set_title(s.disp, s.id, t))
        }
        pub fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
            self.again(|s| move_to(s.disp, s.id, x, y))?;
            (self.x, self.y) = (x, y);
            Ok(())
        }
        /// Take in an event: a drag's end says where the surface is now.
        pub fn event(&mut self, e: &input::Event) {
            if e.kind == PLACED {
                (self.x, self.y) = (e.x, e.y);
            }
        }
        pub fn destroy(self) -> Result<()> {
            destroy(self.disp, self.id)
        }
    }

    pub fn on(h: u64) -> Result<()> {
        simple(h, ON, 5_000)
    }
    pub fn off(h: u64) -> Result<()> {
        simple(h, OFF, 5_000)
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, 5_000)
    }
    pub fn info(h: u64) -> Result<Info> {
        let mut m = request(INFO, &[], b"");
        call_in(h, &mut m, 5_000)?;
        let n = |i: usize| u64::from_le_bytes(m.data[i * 8..i * 8 + 8].try_into().unwrap());
        Ok(Info {
            on: m.args[0] != 0,
            width: m.args[1],
            height: m.args[2],
            pointer: ((m.args[3] >> 32) as u32, m.args[3] as u32),
            frames: n(0),
            events: n(1),
            ticks: n(2),
            idle_ticks: n(3),
            surfaces: n(4),
            composed: n(5),
            focus: n(6),
        })
    }
}

pub mod usb {
    pub use abi::proto::usb::*;
    use super::*;

    pub fn list(h: u64, i: u64) -> Result<Text> {
        line(h, LIST, i, 5_000)
    }
    pub fn poke(h: u64) -> Result<()> {
        simple(h, POKE, 5_000)
    }
}

pub mod acpi {
    pub use abi::proto::acpi::*;
    use super::*;

    pub fn list(h: u64, i: u64) -> Result<Text> {
        line(h, LIST, i, 5_000)
    }
    /// Needs `R_POWER`; returns only if it fails.
    pub fn poweroff(h: u64) -> Error {
        simple(h, POWEROFF, 5_000).err().unwrap_or(Error::new(E_INVAL))
    }
    /// What the kernel refuses the ACPI server: the report (with the
    /// error, if something it should refuse got through).
    pub fn check(h: u64) -> Result<Text> {
        report(h, CHECK, 5_000)
    }
}

pub mod block {
    pub use abi::proto::block::*;
    use super::*;

    pub fn info(h: u64) -> Result<Info> {
        let mut m = request(INFO, &[], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(Info::get(&m))
    }
    /// Storage objects `2 * i` and `2 * i + 1` (0 past the last), and how
    /// many there are. Needs `R_WRITE`.
    pub fn storage(h: u64, i: u64) -> Result<([u64; 2], u64)> {
        let mut m = request(STORAGE, &[i], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(([m.handles[0] as u64, m.handles[1] as u64], m.args[0]))
    }
    /// Give back storage objects `2 * i` and `2 * i + 1`. Needs `R_WRITE`.
    pub fn adopt(h: u64, i: u64, objects: [u64; 2]) -> Result<()> {
        let mut m = request(ADOPT, &[i], b"");
        m.handles = [objects[0] as u32, objects[1] as u32];
        call_in(h, &mut m, TIMEOUT_NEVER)
    }
}

pub mod disk {
    pub use abi::proto::disk::*;
    use super::*;

    /// How long a request for the report or a raw read may take. The
    /// partition's requests, the disk fs's, wait as long as the disk
    /// takes.
    pub const MS: u64 = 10_000;

    pub fn list(h: u64, i: u64) -> Result<Text> {
        line(h, LIST, i, TIMEOUT_NEVER)
    }
    /// Up to `buf.len()` bytes (at most `MSG_DATA`) at byte `at` of the
    /// disk, stopping at the end of a block: how many, and the block size.
    pub fn read(h: u64, at: u64, buf: &mut [u8]) -> Result<(usize, u64)> {
        let mut m = request(READ, &[at, buf.len() as u64], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        let n = m.bytes().len().min(buf.len());
        buf[..n].copy_from_slice(&m.bytes()[..n]);
        Ok((n, m.args[0]))
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, TIMEOUT_NEVER)
    }
    pub fn part_info(h: u64) -> Result<PartInfo> {
        let mut m = request(PART_INFO, &[], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(PartInfo::get(&m))
    }
    /// Lend the driver `buf` (a writable memory object) for whole blocks;
    /// its size in blocks.
    pub fn part_buf(h: u64, buf: u64) -> Result<u64> {
        let mut m = request(PART_BUF, &[], b"");
        m.handles[0] = buf as u32;
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0])
    }
    /// `n` blocks of the partition from block `from`, into the buffer at
    /// block `at`.
    pub fn part_read_blocks(h: u64, from: u64, n: u64, at: u64) -> Result<()> {
        call_in(h, &mut request(PART_READ_BLOCKS, &[from, n, at], b""), TIMEOUT_NEVER)
    }
    /// `n` blocks from the buffer at block `at` to the partition from
    /// block `to`. Needs `R_WRITE`.
    pub fn part_write_blocks(h: u64, to: u64, n: u64, at: u64) -> Result<()> {
        call_in(h, &mut request(PART_WRITE_BLOCKS, &[to, n, at], b""), TIMEOUT_NEVER)
    }
}

pub mod names {
    pub use abi::proto::names::*;
    use super::*;

    /// Register `service` (a client handle with `R_GRANT`) as `name`.
    /// Needs `R_REGISTER`.
    pub fn register(h: u64, name: &str, service: u64) -> Result<()> {
        let mut m = request(REGISTER, &[], name.as_bytes());
        m.handles[0] = service as u32;
        call_in(h, &mut m, TIMEOUT_NEVER)
    }
    /// A copy of the handle registered as `name`, and its protocol's index
    /// in `PROTOCOLS`.
    pub fn lookup(h: u64, name: &str) -> Result<(u64, u64)> {
        let mut m = request(LOOKUP, &[], name.as_bytes());
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok((m.handles[0] as u64, m.args[0]))
    }
    /// Entry `i`: its name and its protocol's index. `E_NOENT` past the
    /// last.
    pub fn list(h: u64, i: u64) -> Result<(Text, u64)> {
        let mut m = request(LIST, &[i], b"");
        call_in(h, &mut m, TIMEOUT_NEVER)?;
        Ok((Text::of(&m), m.args[1]))
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, TIMEOUT_NEVER)
    }
    /// Wait for as long as this instance of the name server lives: `E_DEAD`
    /// when it dies (its registrations went with it). Needs `R_REGISTER`.
    pub fn watch(h: u64) -> Result<()> {
        simple(h, WATCH, TIMEOUT_NEVER)
    }
}

pub mod fs {
    pub use abi::fs::Stat;
    pub use abi::proto::fs::*;
    use super::*;

    /// How long one fs request may take.
    pub const MS: u64 = 10_000;

    fn ask(h: u64, label: u64, args: &[u64], data: &[u8]) -> Result<Message> {
        let mut m = request(label, args, data);
        call_in(h, &mut m, MS)?;
        Ok(m)
    }

    /// Open `path` below directory `dir` ("": `dir` itself) read-only: a
    /// new handle (close it when done) and what it is.
    pub fn open(dir: u64, path: &str) -> Result<(u64, Stat)> {
        let m = ask(dir, OPEN, &[], path.as_bytes())?;
        Ok((m.handles[0] as u64, get_stat(&m)))
    }
    /// Open `path` for writing (`CREATE`, `DIR`, `TRUNC` in `flags`).
    pub fn open_rw(dir: u64, path: &str, flags: u64) -> Result<(u64, Stat)> {
        let m = ask(dir, OPEN_RW, &[flags], path.as_bytes())?;
        Ok((m.handles[0] as u64, get_stat(&m)))
    }
    /// Up to `buf.len()` bytes (at most `MSG_DATA`) from offset `off`;
    /// how many (0 at the end).
    pub fn read(h: u64, off: u64, buf: &mut [u8]) -> Result<usize> {
        let m = ask(h, READ, &[off, buf.len() as u64], b"")?;
        let n = m.bytes().len().min(buf.len());
        buf[..n].copy_from_slice(&m.bytes()[..n]);
        Ok(n)
    }
    /// Write `data` (at most `MSG_DATA` bytes) at offset `off`.
    pub fn write(h: u64, off: u64, data: &[u8]) -> Result<()> {
        ask(h, WRITE, &[off], data).map(|_| ())
    }
    pub fn append(h: u64, data: &[u8]) -> Result<()> {
        ask(h, APPEND, &[], data).map(|_| ())
    }
    pub fn truncate(h: u64, size: u64) -> Result<()> {
        ask(h, TRUNCATE, &[size], b"").map(|_| ())
    }
    pub fn stat(h: u64) -> Result<Stat> {
        ask(h, STAT, &[], b"").map(|m| get_stat(&m))
    }
    /// Directory entry `i`: what it is and its name. `E_NOENT` past the
    /// last.
    pub fn list(dir: u64, i: u64) -> Result<(Stat, Text)> {
        let m = ask(dir, LIST, &[i], b"")?;
        Ok((get_stat(&m), Text::of(&m)))
    }
    pub fn unlink(dir: u64, path: &str) -> Result<()> {
        ask(dir, UNLINK, &[], path.as_bytes()).map(|_| ())
    }
    /// Rename or move `from` to `to`, both below directory `dir` (see
    /// `RENAME`).
    pub fn rename(dir: u64, from: &str, to: &str) -> Result<()> {
        let (f, t) = (from.as_bytes(), to.as_bytes());
        if f.len() + 1 + t.len() > MSG_DATA || f.contains(&0) || t.contains(&0) {
            return Err(Error::new(E_INVAL));
        }
        let mut buf = [0u8; MSG_DATA];
        buf[..f.len()].copy_from_slice(f);
        buf[f.len() + 1..f.len() + 1 + t.len()].copy_from_slice(t);
        ask(dir, RENAME, &[], &buf[..f.len() + 1 + t.len()]).map(|_| ())
    }
    /// Line `i` of the volume's report.
    pub fn info(h: u64, i: u64) -> Result<Text> {
        line(h, INFO, i, MS)
    }
    pub fn compact(h: u64) -> Result<Compacted> {
        ask(h, COMPACT, &[], b"").map(|m| Compacted::get(&m))
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, MS)
    }
    /// Read up to `len` bytes from offset `off` into memory object `mem`
    /// at byte `at`; how many (0 at the end).
    pub fn read_mem(h: u64, off: u64, len: u64, mem: u64, at: u64) -> Result<u64> {
        let mut m = request(READ_MEM, &[off, len, at], b"");
        m.handles[0] = mem as u32;
        call_in(h, &mut m, MS)?;
        Ok(m.args[0])
    }
    /// Write `len` bytes at offset `off` from memory object `mem`, from
    /// byte `at`.
    pub fn write_mem(h: u64, off: u64, len: u64, mem: u64, at: u64) -> Result<()> {
        let mut m = request(WRITE_MEM, &[off, len, at], b"");
        m.handles[0] = mem as u32;
        call_in(h, &mut m, MS)
    }
}

pub mod net {
    pub use abi::proto::net::*;
    use super::*;

    /// How long a call that doesn't wait on the network may take.
    const MS: u64 = 5_000;

    /// Line `i` of the network server's report.
    pub fn info(h: u64, i: u64) -> Result<Text> {
        line(h, INFO, i, MS)
    }
    /// The IPv4 addresses of `name` (at most `ADDRS`; `a.b.c.d` is its own
    /// answer).
    pub fn resolve(h: u64, name: &str) -> Result<([u32; ADDRS], usize)> {
        let mut m = request(RESOLVE, &[], name.as_bytes());
        call_in(h, &mut m, 30_000)?;
        let n = (m.args[0] as usize).min(ADDRS);
        let mut a = [0u32; ADDRS];
        for (k, x) in a.iter_mut().enumerate().take(n) {
            *x = m.args[1 + k] as u32;
        }
        Ok((a, n))
    }
    /// A TCP connection to `ip`, `port`, waiting at most `ms` (0:
    /// `CONNECT_MS`): its handle (CLOSE it, then close the handle).
    pub fn connect(h: u64, ip: u32, port: u16, ms: u64) -> Result<u64> {
        let mut m = request(CONNECT, &[ip as u64, port as u64, ms], b"");
        call_in(h, &mut m, ms.max(CONNECT_MS) + 30_000)?;
        Ok(m.handles[0] as u64)
    }
    /// Send `data` (at most `MSG_DATA` bytes); how many were taken.
    pub fn send(c: u64, data: &[u8]) -> Result<usize> {
        let mut m = request(SEND, &[], data);
        call_in(c, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0] as usize)
    }
    /// Up to `buf.len()` bytes (at most `MSG_DATA`) that arrived, waiting
    /// at most `ms` (0: forever); 0 at the end.
    pub fn recv(c: u64, buf: &mut [u8], ms: u64) -> Result<usize> {
        let want = buf.len().min(MSG_DATA);
        let mut m = request(RECV, &[want as u64, ms], b"");
        call_in(c, &mut m, TIMEOUT_NEVER)?;
        let n = m.bytes().len().min(want);
        buf[..n].copy_from_slice(&m.bytes()[..n]);
        Ok(n)
    }
    /// Send `len` bytes from byte `off` of memory object `mem`; how many
    /// were taken.
    pub fn send_mem(c: u64, mem: u64, off: u64, len: u64) -> Result<u64> {
        let mut m = request(SEND_MEM, &[off, len], b"");
        m.handles[0] = mem as u32;
        call_in(c, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0])
    }
    /// Up to `len` bytes into memory object `mem` at `off`, waiting at
    /// most `ms` (0: forever); how many (0 at the end).
    pub fn recv_mem(c: u64, mem: u64, off: u64, len: u64, ms: u64) -> Result<u64> {
        let mut m = request(RECV_MEM, &[off, len, ms], b"");
        m.handles[0] = mem as u32;
        call_in(c, &mut m, TIMEOUT_NEVER)?;
        Ok(m.args[0])
    }
    /// Close the connection (what is buffered still goes out).
    pub fn close(c: u64) -> Result<()> {
        simple(c, CLOSE, MS)
    }
    pub fn crash(h: u64) -> Result<()> {
        simple(h, CRASH, MS)
    }
}
