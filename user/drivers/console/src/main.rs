//! Console server (task 1): a user-space driver for
//!   * the UEFI GOP framebuffer (text rendering, scrolling, a little ANSI),
//!   * the COM1 serial port (input + output),
//!   * the PS/2 keyboard.
//! Interrupts arrive as IPC messages from the kernel. Clients talk to it with
//! `call`: proto::console::WRITE, proto::console::READ (deferred reply until input arrives), ...
//! The display server may take the screen (`SCREEN`): the text is kept
//! meanwhile, and redrawn when the screen comes back; the USB keyboard's
//! keys are the display server's meanwhile (serial and PS/2 still type).
#![no_std]
#![no_main]

mod font;

use font::{FIRST, GLYPHS, LAST};
use ulib::io::{inb, outb};
use ulib::*;

ulib::entry!(main);

const COM1: u16 = 0x3F8;
const IRQ_KBD: u64 = 1;
const IRQ_COM1: u64 = 4;
/// After asking the hardware to reset or power off, how long to wait before
/// replying that it didn't happen. Neither takes effect at once (QEMU acts on
/// the request asynchronously), and a reply in between would have the caller
/// report a failure just before the machine goes down.
const POWER_GRACE_MS: u64 = 500;
const CW: usize = 8;
const CH: usize = 16;
/// Largest text grid: a 3840x2160 screen in 8x16 cells. A bigger screen
/// uses its top-left corner.
const MAX_COLS: usize = 480;
const MAX_ROWS: usize = 135;

const PALETTE: [u32; 16] = [
    0x000000, 0xCD3131, 0x0DBC79, 0xE5E510, 0x2472C8, 0xBC3FBC, 0x11A8CD, 0xC8C8C8,
    0x666666, 0xF14C4C, 0x23D18B, 0xF5F543, 0x3B8EEA, 0xD670D6, 0x29B8DB, 0xFFFFFF,
];
const DEFAULT_FG: usize = 7;
const BG: u32 = 0x101820;

// ---------------------------------------------------------------------------
// Framebuffer terminal
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
enum Esc {
    None,
    Esc,
    Csi,
}

/// What each cell of the screen shows: colour index << 8 | character. The
/// terminal redraws from this and never reads the framebuffer back: on real
/// hardware it is video memory across PCIe, and reading it is very slow.
static mut CELLS: [u16; MAX_COLS * MAX_ROWS] = [0; MAX_COLS * MAX_ROWS];

struct Term {
    base: *mut u32,
    cells: &'static mut [u16],
    /// Where the cursor is drawn, if it is.
    cursor: Option<(usize, usize)>,
    stride: usize,
    bgr: bool,
    cols: usize,
    rows: usize,
    cx: usize,
    cy: usize,
    fg: usize,
    bold: bool,
    esc: Esc,
    params: [u16; 4],
    nparams: usize,
    /// Someone else (the display server) has the screen: keep the cells,
    /// draw nothing.
    hidden: bool,
}

impl Term {
    fn new(fb: &FbMapping) -> Term {
        let (cols, rows) = ((fb.width as usize / CW).min(MAX_COLS), (fb.height as usize / CH).min(MAX_ROWS));
        Term {
            base: fb.vaddr as *mut u32,
            cells: unsafe { &mut (&mut *core::ptr::addr_of_mut!(CELLS))[..cols * rows] },
            cursor: None,
            stride: fb.stride as usize,
            bgr: fb.format == 1,
            cols,
            rows,
            cx: 0,
            cy: 0,
            fg: DEFAULT_FG,
            bold: false,
            esc: Esc::None,
            params: [0; 4],
            nparams: 0,
            hidden: false,
        }
    }

    fn pixel(&self, rgb: u32) -> u32 {
        if self.bgr {
            rgb // memory order B,G,R,X == little-endian 0x00RRGGBB
        } else {
            let (r, g, b) = (rgb >> 16 & 0xFF, rgb >> 8 & 0xFF, rgb & 0xFF);
            b << 16 | g << 8 | r
        }
    }

    fn fill_rows(&mut self, y0: usize, y1: usize) {
        if self.hidden {
            return;
        }
        let bg = self.pixel(BG);
        for y in y0..y1 {
            let row = unsafe { self.base.add(y * self.stride) };
            for x in 0..self.cols * CW {
                unsafe { row.add(x).write_volatile(bg) };
            }
        }
    }

    fn clear(&mut self) {
        self.cells.fill(Self::BLANK);
        self.fill_rows(0, self.rows * CH);
        self.cx = 0;
        self.cy = 0;
    }

    const BLANK: u16 = (DEFAULT_FG as u16) << 8 | b' ' as u16;

    /// Draw cell (x, y) from `cells`, with the cursor's underline if asked.
    fn draw_cell(&mut self, x: usize, y: usize, cursor: bool) {
        if self.hidden {
            return;
        }
        let cell = self.cells[y * self.cols + x];
        let c = cell as u8;
        let glyph = if (FIRST..=LAST).contains(&c) { GLYPHS[(c - FIRST) as usize] } else { [0; 16] };
        let (fg, bg) = (self.pixel(PALETTE[(cell >> 8) as usize & 15]), self.pixel(BG));
        let under = self.pixel(PALETTE[DEFAULT_FG]);
        for (row, bits) in glyph.iter().enumerate() {
            let p = unsafe { self.base.add((y * CH + row) * self.stride + x * CW) };
            let line = cursor && row >= CH - 2;
            for i in 0..CW {
                let v = if line { under } else if bits & (0x80 >> i) != 0 { fg } else { bg };
                unsafe { p.add(i).write_volatile(v) };
            }
        }
    }

    fn draw_glyph(&mut self, c: u8) {
        let color = if self.bold && self.fg < 8 { self.fg + 8 } else { self.fg };
        self.cells[self.cy * self.cols + self.cx] = (color as u16) << 8 | c as u16;
        self.draw_cell(self.cx, self.cy, false);
    }

    fn show_cursor(&mut self) {
        let (x, y) = (self.cx.min(self.cols - 1), self.cy);
        self.draw_cell(x, y, true);
        self.cursor = Some((x, y));
    }

    fn hide_cursor(&mut self) {
        if let Some((x, y)) = self.cursor.take() {
            self.draw_cell(x, y, false);
        }
    }

    /// Scroll up a line: redraw, from `cells`, only the cells that change.
    fn newline(&mut self) {
        self.cx = 0;
        self.cy += 1;
        if self.cy == self.rows {
            let cols = self.cols;
            for y in 0..self.rows - 1 {
                for x in 0..cols {
                    let below = self.cells[(y + 1) * cols + x];
                    if self.cells[y * cols + x] != below {
                        self.cells[y * cols + x] = below;
                        self.draw_cell(x, y, false);
                    }
                }
            }
            self.cells[(self.rows - 1) * cols..].fill(Self::BLANK);
            self.fill_rows((self.rows - 1) * CH, self.rows * CH);
            self.cy = self.rows - 1;
        }
    }

    fn sgr(&mut self) {
        if self.nparams == 0 {
            self.fg = DEFAULT_FG;
            self.bold = false;
        }
        for &p in &self.params[..self.nparams] {
            match p {
                0 => {
                    self.fg = DEFAULT_FG;
                    self.bold = false;
                }
                1 => self.bold = true,
                30..=37 => self.fg = (p - 30) as usize,
                39 => self.fg = DEFAULT_FG,
                90..=97 => self.fg = (p - 90 + 8) as usize,
                _ => {}
            }
        }
    }

    fn put(&mut self, c: u8) {
        match self.esc {
            Esc::Esc => {
                self.esc = if c == b'[' { Esc::Csi } else { Esc::None };
                self.params = [0; 4];
                self.nparams = 0;
                return;
            }
            Esc::Csi => {
                match c {
                    b'0'..=b'9' => {
                        if self.nparams == 0 {
                            self.nparams = 1;
                        }
                        let p = &mut self.params[self.nparams - 1];
                        *p = p.saturating_mul(10).saturating_add((c - b'0') as u16);
                    }
                    b';' => self.nparams = (self.nparams + 1).min(4),
                    b'm' => {
                        self.sgr();
                        self.esc = Esc::None;
                    }
                    b'J' => {
                        self.clear();
                        self.esc = Esc::None;
                    }
                    b'H' => {
                        self.cx = 0;
                        self.cy = 0;
                        self.esc = Esc::None;
                    }
                    _ => self.esc = Esc::None,
                }
                return;
            }
            Esc::None => {}
        }
        match c {
            0x1B => self.esc = Esc::Esc,
            b'\n' => self.newline(),
            b'\r' => self.cx = 0,
            8 => self.cx = self.cx.saturating_sub(1),
            b'\t' => {
                for _ in 0..(4 - self.cx % 4) {
                    self.put(b' ');
                }
            }
            c => {
                self.draw_glyph(c);
                self.cx += 1;
                if self.cx == self.cols {
                    self.newline();
                }
            }
        }
    }

    /// Give the screen up (`true`) or take it back, drawing all of it.
    fn set_hidden(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        self.hidden = hidden;
        if !hidden {
            self.fill_rows(0, self.rows * CH);
            for y in 0..self.rows {
                for x in 0..self.cols {
                    self.draw_cell(x, y, false);
                }
            }
            self.cursor = None;
            self.show_cursor();
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.hide_cursor();
        for &b in bytes {
            self.put(b);
        }
        self.show_cursor();
    }
}

// ---------------------------------------------------------------------------
// Serial port
// ---------------------------------------------------------------------------

/// Is there a UART at COM1? Most laptops have none, and then every port
/// reads 0xFF: "data ready" forever, which would fill the input with 0xFF
/// bytes. The scratch register holds what is written to it only if a UART
/// is there.
static mut HAVE_COM1: bool = false;

fn have_com1() -> bool {
    unsafe { HAVE_COM1 }
}

fn serial_init() {
    let present = [0x5A, 0xA5].iter().all(|&v| {
        outb(COM1 + 7, v);
        inb(COM1 + 7) == v
    });
    unsafe { HAVE_COM1 = present };
    if !present {
        return;
    }
    outb(COM1 + 1, IER_RX);
    outb(COM1 + 4, 0x0B); // DTR | RTS | OUT2 (OUT2 gates the IRQ line)
}

/// LSR bits: transmit holding register empty (room for a byte, or with the
/// FIFO on, an empty FIFO) and transmitter empty (the line is idle).
const LSR_THRE: u8 = 0x20;
const LSR_TEMT: u8 = 0x40;
/// IER: interrupt on received data; also on the holding register emptying.
const IER_RX: u8 = 0x01;
const IER_TX: u8 = 0x02;
/// How many bytes in a row must still be on the line just after we wrote
/// them before the console takes the UART for one that sends at line rate.
const SLOW_PROBES: u8 = 3;
/// Output waiting for the UART, when it sends at line rate.
const TX_RING: usize = 8192;

#[derive(PartialEq)]
enum TxMode {
    /// Not yet known: polling, and looking at each byte just written.
    Probing(u8),
    /// The UART takes a byte at once (QEMU sends it before the write
    /// returns): polling costs nothing.
    Poll,
    /// The UART sends at line rate (115200 baud: 87 us a byte, on real
    /// hardware and in Bochs): output goes into a ring and the UART's
    /// transmit interrupt drains it, instead of the console spinning.
    Interrupt,
}

/// COM1 output.
struct Tx {
    mode: TxMode,
    ring: [u8; TX_RING],
    head: usize,
    len: usize,
    /// Bytes the UART takes per transmit interrupt: 16 with a FIFO.
    burst: usize,
    /// Where in the kernel's log to relay from, once the kernel has handed
    /// the port over (in interrupt mode): its lines then go out through the
    /// ring, in order with ours, instead of in the middle of them.
    klog: Option<u64>,
    /// The switch to interrupts is still to be reported (at the next line).
    notice: bool,
}

impl Tx {
    const fn new() -> Tx {
        Tx { mode: TxMode::Probing(0), ring: [0; TX_RING], head: 0, len: 0, burst: 1, klog: None, notice: false }
    }

    fn write(&mut self, bytes: &[u8]) {
        if !have_com1() {
            return;
        }
        self.queue(bytes);
        if self.mode == TxMode::Interrupt {
            self.refill();
        }
    }

    fn queue(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                self.putc(b'\r');
            }
            self.putc(b);
            if b == b'\n' && self.notice {
                self.say_switched();
            }
        }
    }

    fn putc(&mut self, b: u8) {
        if self.mode != TxMode::Interrupt {
            while inb(COM1 + 5) & LSR_THRE == 0 {}
            outb(COM1, b);
            if let TxMode::Probing(n) = self.mode {
                self.mode = if inb(COM1 + 5) & LSR_TEMT != 0 {
                    TxMode::Poll
                } else if n + 1 < SLOW_PROBES {
                    TxMode::Probing(n + 1)
                } else {
                    self.mode = TxMode::Interrupt;
                    self.interrupt_mode();
                    TxMode::Interrupt
                };
            }
            return;
        }
        while self.len == TX_RING {
            // Full: wait for the UART (as polling would) rather than drop.
            while inb(COM1 + 5) & LSR_THRE == 0 {}
            self.refill();
        }
        self.ring[(self.head + self.len) % TX_RING] = b;
        self.len += 1;
    }

    /// Turn on the FIFO if the UART has one (a 16550A reports it in IIR),
    /// and take the port over from the kernel's log.
    fn interrupt_mode(&mut self) {
        // The last probe's byte is still going out: clearing the FIFO now
        // would cut it short.
        while inb(COM1 + 5) & LSR_TEMT == 0 {}
        outb(COM1 + 2, 0x07); // FIFO on, both cleared, receive trigger at 1 byte
        self.burst = if inb(COM1 + 2) & 0xC0 == 0xC0 { 16 } else { 1 };
        let cursor = klog_serial(service());
        self.klog = (!is_err(cursor)).then_some(cursor);
        self.notice = true;
    }

    /// Say so, between lines: the switch comes in the middle of one.
    fn say_switched(&mut self) {
        self.notice = false;
        self.queue(b"console: COM1 sends at line rate: output through interrupts, ");
        self.queue(if self.burst == 16 { b"a 16-byte FIFO" } else { b"no FIFO" });
        self.queue(if self.klog.is_some() { b", the kernel's log relayed\n" } else { b"\n" });
    }

    /// The kernel's log grew: queue what is new.
    fn relay_klog(&mut self) {
        let Some(mut cursor) = self.klog else { return };
        let mut buf = [0u8; 512];
        loop {
            let n = klog_read(cursor, &mut buf);
            if n == 0 || is_err(n) {
                break;
            }
            self.queue(&buf[..n as usize]);
            cursor += n;
        }
        self.klog = Some(cursor);
        self.refill();
    }

    /// Give the UART what it has room for, and ask for an interrupt when
    /// it has room again while output is waiting.
    fn refill(&mut self) {
        if inb(COM1 + 5) & LSR_THRE != 0 {
            for _ in 0..self.burst.min(self.len) {
                outb(COM1, self.ring[self.head]);
                self.head = (self.head + 1) % TX_RING;
                self.len -= 1;
            }
        }
        outb(COM1 + 1, if self.len > 0 { IER_RX | IER_TX } else { IER_RX });
    }

    /// A COM1 interrupt: read IIR until nothing is pending (IRQ 4 is edge
    /// triggered, so a cause left pending would never interrupt again).
    fn interrupt(&mut self, input: &mut Input) {
        for _ in 0..16 {
            if inb(COM1 + 2) & 1 != 0 {
                break;
            }
            drain_com1(input);
            if self.mode == TxMode::Interrupt {
                self.refill();
            }
        }
    }

    /// Send everything waiting (before the machine resets or powers off).
    fn flush(&mut self) {
        while self.mode == TxMode::Interrupt && self.len > 0 {
            while inb(COM1 + 5) & LSR_THRE == 0 {}
            self.refill();
        }
    }
}

// ---------------------------------------------------------------------------
// PS/2 keyboard (scan code set 1, via the controller's translation)
// ---------------------------------------------------------------------------

const KEYMAP: &[u8; 58] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const KEYMAP_SHIFT: &[u8; 58] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

fn ps2_wait_write() {
    for _ in 0..100_000 {
        if inb(0x64) & 2 == 0 {
            return;
        }
    }
}

fn ps2_wait_read() -> bool {
    for _ in 0..100_000 {
        if inb(0x64) & 1 != 0 {
            return true;
        }
    }
    false
}

/// At most this many bytes are read in one go. Without a PS/2 controller
/// (many new machines), port 0x64 reads back 0xFF, "output full" forever.
const PS2_DRAIN_MAX: usize = 64;

fn kbd_init() {
    if inb(0x64) == 0xFF {
        return; // no controller
    }
    for _ in 0..PS2_DRAIN_MAX {
        if inb(0x64) & 1 == 0 {
            break;
        }
        inb(0x60);
    }
    ps2_wait_write();
    outb(0x64, 0x20); // read controller configuration byte
    if !ps2_wait_read() {
        return;
    }
    let cfg = (inb(0x60) | 0x01 | 0x40) & !0x10; // IRQ1 on, translation on, clock on
    ps2_wait_write();
    outb(0x64, 0x60);
    ps2_wait_write();
    outb(0x60, cfg);
    ps2_wait_write();
    outb(0x64, 0xAE); // enable first port
}

struct Kbd {
    shift: bool,
    ctrl: bool,
    extended: bool,
}

impl Kbd {
    fn scancode(&mut self, sc: u8) -> Option<u8> {
        if sc == 0xE0 {
            self.extended = true;
            return None;
        }
        let ext = core::mem::take(&mut self.extended);
        match sc {
            0x2A | 0x36 => self.shift = true,
            0xAA | 0xB6 => self.shift = false,
            0x1D => self.ctrl = true,
            0x9D => self.ctrl = false,
            _ if sc & 0x80 != 0 || ext => {}
            _ if (sc as usize) < KEYMAP.len() => {
                let c = if self.shift { KEYMAP_SHIFT } else { KEYMAP }[sc as usize];
                if c == 0 {
                    return None;
                }
                if self.ctrl && c.is_ascii_alphabetic() {
                    return Some(c.to_ascii_lowercase() - b'a' + 1);
                }
                return Some(c);
            }
            _ => {}
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Server loop
// ---------------------------------------------------------------------------

struct Input {
    buf: [u8; 256],
    head: usize,
    tail: usize,
}

impl Input {
    fn push(&mut self, c: u8) {
        let next = (self.head + 1) % self.buf.len();
        if next != self.tail {
            self.buf[self.head] = c;
            self.head = next;
        }
    }
    /// Copy up to `max` buffered bytes into `m` without consuming them.
    fn peek_into(&self, m: &mut Message, max: usize) {
        let mut i = self.tail;
        while i != self.head && (m.len as usize) < max {
            m.data[m.len as usize] = self.buf[i];
            m.len += 1;
            i = (i + 1) % self.buf.len();
        }
    }
    fn consume(&mut self, n: usize) {
        self.tail = (self.tail + n) % self.buf.len();
    }
    fn is_empty(&self) -> bool {
        self.head == self.tail
    }
    fn is_full(&self) -> bool {
        (self.head + 1) % self.buf.len() == self.tail
    }
}

/// Move what COM1 has received into `input`, as long as there is room. What
/// doesn't fit stays in the UART (whose sender, such as QEMU, then waits)
/// rather than being dropped, so pasted text arrives whole however slowly
/// it is read; it is picked up once a reader has made room.
fn drain_com1(input: &mut Input) {
    if !have_com1() {
        return;
    }
    while !input.is_full() && inb(COM1 + 5) & 1 != 0 {
        let c = match inb(COM1) {
            b'\r' => b'\n',
            0x7F => 8,
            c => c,
        };
        input.push(c);
    }
}

/// Clients blocked in proto::console::READ, as (reply handle, max bytes), served first
/// come, first served.
struct Readers {
    q: [(u64, usize); 8],
    len: usize,
}

impl Readers {
    fn push(&mut self, r: u64, max: usize) -> bool {
        if self.len == self.q.len() {
            return false;
        }
        self.q[self.len] = (r, max);
        self.len += 1;
        true
    }
    fn front(&self) -> Option<(u64, usize)> {
        (self.len > 0).then(|| self.q[0])
    }
    fn pop_front(&mut self) {
        self.q.copy_within(1..self.len, 0);
        self.len -= 1;
    }
}

fn main() {
    let mut fbm = FbMapping::default();
    let mut term = if map_framebuffer(&mut fbm) == 0 { Some(Term::new(&fbm)) } else { None };
    if let Some(t) = term.as_mut() {
        t.clear();
        // The kernel's log so far: on a machine without a serial port it is
        // the only place to see how the boot went (serial has its own copy).
        let mut buf = [0u8; 512];
        let mut cursor = 0;
        loop {
            let n = klog_read(cursor, &mut buf);
            if n == 0 || is_err(n) {
                break;
            }
            t.write(&buf[..n as usize]);
            cursor += n;
        }
        t.show_cursor();
    }
    serial_init();
    kbd_init();
    // Interrupts arrive on the service endpoint, with badge IRQ_BADGE | n.
    irq_register(IRQ_KBD, service());
    if have_com1() {
        irq_register(IRQ_COM1, service());
    }

    let mut input = Input { buf: [0; 256], head: 0, tail: 0 };
    let mut kbd = Kbd { shift: false, ctrl: false, extended: false };
    let mut readers = Readers { q: [(0, 0); 8], len: 0 };
    let mut m = Message::new(0);
    // In a static: the ring is too big for the stack.
    static mut TX: Tx = Tx::new();
    let tx = unsafe { &mut *core::ptr::addr_of_mut!(TX) };

    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if m.badge & IRQ_BADGE != 0 {
            match m.badge & !IRQ_BADGE {
                IRQ_KBD => {
                    for _ in 0..PS2_DRAIN_MAX {
                        if inb(0x64) & 1 == 0 {
                            break;
                        }
                        if let Some(c) = kbd.scancode(inb(0x60)) {
                            input.push(c);
                        }
                    }
                }
                IRQ_COM1 => tx.interrupt(&mut input),
                KLOG_IRQ => tx.relay_klog(),
                _ => {}
            }
        } else if r == 0 {
            // A one-way send: the console only answers calls.
        } else {
            match m.label {
                proto::console::WRITE => {
                    tx.write(m.bytes());
                    if let Some(t) = term.as_mut() {
                        t.write(m.bytes());
                    }
                    m.len = 0;
                    reply(r, &m);
                }
                proto::console::READ => {
                    // Deferred reply: the client stays blocked until input arrives.
                    let max = (m.args[0] as usize).clamp(1, MSG_DATA);
                    if !readers.push(r, max) {
                        m.label = E_INVAL; // too many waiting readers
                        m.len = 0;
                        reply(r, &m);
                    }
                }
                proto::console::CLEAR => {
                    tx.write(b"\x1b[2J\x1b[H");
                    if let Some(t) = term.as_mut() {
                        t.hide_cursor();
                        t.clear();
                        t.show_cursor();
                    }
                    reply(r, &m);
                }
                proto::console::INPUT => {
                    // Key presses from the USB keyboard driver, as typed;
                    // while the display server has the screen they are
                    // its (it hears them from the input server).
                    if !term.as_ref().is_some_and(|t| t.hidden) {
                        for &c in m.bytes() {
                            input.push(c);
                        }
                    }
                    m.label = 0;
                    m.len = 0;
                    reply(r, &m);
                }
                proto::console::SCREEN => {
                    let what = m.args[0];
                    m.label = match term.as_mut() {
                        Some(t) => {
                            m.args[0] = t.hidden as u64;
                            if what != 2 {
                                t.set_hidden(what != 0);
                            }
                            0
                        }
                        None => E_INVAL, // no framebuffer
                    };
                    m.len = 0;
                    reply(r, &m);
                }
                proto::console::REBOOT => {
                    tx.flush();
                    // The kernel tries every reset method it knows; it
                    // returns only if none worked.
                    m.label = power(POWER_RESET);
                    m.len = 0;
                    reply(r, &m);
                }
                proto::console::POWEROFF => {
                    tx.flush();
                    let e = power(POWER_OFF);
                    if e == 0 {
                        sleep(POWER_GRACE_MS);
                        m.label = E_INVAL; // still running: it didn't work
                    } else {
                        m.label = e;
                    }
                    m.len = 0;
                    reply(r, &m);
                }
                _ => {
                    m.label = E_INVAL;
                    reply(r, &m);
                }
            }
        }

        // Hand buffered input to waiting readers, oldest first. Input is only
        // consumed once a reply is delivered, so a reader that is no longer
        // waiting (it died or timed out) doesn't swallow keystrokes.
        while let Some((rh, max)) = readers.front() {
            if input.is_empty() {
                break;
            }
            let mut out = Message::new(proto::console::READ);
            input.peek_into(&mut out, max);
            if reply(rh, &out) == 0 {
                input.consume(out.len as usize);
            }
            readers.pop_front();
            drain_com1(&mut input); // what waited in the UART for room
        }
    }
}
