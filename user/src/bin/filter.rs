//! A filter server, one stage of a glaze pipeline. The kernel starts this
//! program four times; each instance does what its task name says (and
//! init can start more, which do what their argument says):
//! - `upper` upper-cases the text;
//! - `rev` reverses each line;
//! - `grep` passes the lines that contain its pattern (the CONNECT data);
//! - `wc` counts lines, words and bytes, and sends the counts at the end.
//!
//! It speaks `PROTO_PIPE` on its endpoint. CONNECT gives it a downstream
//! handle: the next filter, or a console. It sends text on as DATA calls
//! (the console's WRITE is the same label) and answers each call only after
//! its downstream has answered, with the first error if there was one, so a
//! failure anywhere in the chain reaches whoever sent the text. The kernel
//! enforces the order of the calls, so the filter never checks it.
#![no_std]
#![no_main]

use core::fmt::Write;
use ulib::*;

ulib::entry!(main);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Upper,
    Rev,
    Grep,
    Wc,
}

const LINE: usize = 256;

struct Filter {
    kind: Kind,
    /// Handle to the next stage (0: not connected).
    down: u64,
    /// The next stage is a filter (gets OPEN and END), not a console.
    down_pipe: bool,
    /// A stream is open (from the first OPEN to END).
    open: bool,
    args: [u8; MSG_DATA],
    nargs: usize,
    /// The line being collected (`rev`, `grep`).
    line: [u8; LINE],
    nline: usize,
    /// `wc`: lines, words, bytes, and whether the last byte was in a word.
    counts: [u64; 3],
    in_word: bool,
    /// Output waiting to go downstream, sent when full or at the end of the
    /// call that produced it.
    out: Message,
    /// The first error from downstream in this call.
    err: u64,
}

impl Filter {
    fn emit(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.out.len as usize == MSG_DATA {
                self.flush();
            }
            self.out.data[self.out.len as usize] = b;
            self.out.len += 1;
        }
    }

    fn flush(&mut self) {
        if self.out.len == 0 {
            return;
        }
        let r = call(self.down, &mut self.out);
        let r = if is_err(r) { r } else { self.out.label };
        if is_err(r) && self.err == 0 {
            self.err = r;
        }
        self.out = Message::new(PIPE_DATA);
    }

    fn text(&mut self, bytes: &[u8]) {
        match self.kind {
            Kind::Upper => {
                for &b in bytes {
                    self.emit(&[b.to_ascii_uppercase()]);
                }
            }
            Kind::Wc => {
                for &b in bytes {
                    self.counts[2] += 1;
                    if b == b'\n' {
                        self.counts[0] += 1;
                    }
                    let space = b.is_ascii_whitespace();
                    if !space && !self.in_word {
                        self.counts[1] += 1;
                    }
                    self.in_word = !space;
                }
            }
            Kind::Rev | Kind::Grep => {
                for &b in bytes {
                    if b == b'\n' {
                        self.end_line(true);
                    } else {
                        if self.nline == LINE {
                            self.end_line(false); // too long: pass it on in pieces
                        }
                        self.line[self.nline] = b;
                        self.nline += 1;
                    }
                }
            }
        }
    }

    /// A whole line (without its newline) is in `line`.
    fn end_line(&mut self, newline: bool) {
        let line = self.line;
        let l = &line[..self.nline];
        self.nline = 0;
        match self.kind {
            Kind::Rev => {
                for &b in l.iter().rev() {
                    self.emit(&[b]);
                }
            }
            _ => {
                let pat = &self.args[..self.nargs];
                if !pat.is_empty() && !l.windows(pat.len()).any(|w| w == pat) {
                    return;
                }
                self.emit(l);
            }
        }
        if newline {
            self.emit(b"\n");
        }
    }

    /// End of the stream: let go of what is held back.
    fn finish(&mut self) {
        match self.kind {
            Kind::Rev | Kind::Grep if self.nline > 0 => self.end_line(false),
            Kind::Wc => {
                let mut b = Buf { b: [0; 64], n: 0 };
                let _ = writeln!(b, "{:>7} {:>7} {:>7}", self.counts[0], self.counts[1], self.counts[2]);
                let (bytes, n) = (b.b, b.n);
                self.emit(&bytes[..n]);
            }
            _ => {}
        }
        self.flush();
    }

    fn reset(&mut self) {
        self.nline = 0;
        self.counts = [0; 3];
        self.in_word = false;
        self.out = Message::new(PIPE_DATA);
        self.err = 0;
    }

    fn disconnect(&mut self) {
        if self.down != 0 {
            handle_close(self.down);
            self.down = 0;
        }
    }
}

/// A fixed buffer to format into.
struct Buf {
    b: [u8; 64],
    n: usize,
}

impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &c in s.as_bytes() {
            if self.n < self.b.len() {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        Ok(())
    }
}

fn call_label(h: u64, label: u64) -> u64 {
    let mut m = Message::new(label);
    let r = call(h, &mut m);
    if is_err(r) { r } else { m.label }
}

fn main() {
    // A boot filter is what its task name says; a spawned one, what its
    // argument says (init starts one as `shout`, with `upper`).
    let mut me = TaskInfo::default();
    task_info(TASK_SELF, &mut me);
    let mut buf = [0u8; ARGS_MAX];
    let args = task_args(&mut buf);
    let role = if args.is_empty() { &me.name[..] } else { args };
    let kind = match role {
        [b'u', b'p', b'p', b'e', b'r', ..] => Kind::Upper,
        [b'r', b'e', b'v', ..] => Kind::Rev,
        [b'g', b'r', b'e', b'p', ..] => Kind::Grep,
        _ => Kind::Wc,
    };
    let mut f = Filter {
        kind,
        down: 0,
        down_pipe: false,
        open: false,
        args: [0; MSG_DATA],
        nargs: 0,
        line: [0; LINE],
        nline: 0,
        counts: [0; 3],
        in_word: false,
        out: Message::new(PIPE_DATA),
        err: 0,
    };
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) || r == 0 {
            continue; // only calls come here
        }
        let passed = m.handles;
        let result = match m.label {
            PIPE_CONNECT if passed[0] != 0 => {
                f.disconnect();
                f.down = passed[0] as u64;
                let mut hi = HandleInfo::default();
                handle_info(f.down, &mut hi);
                f.down_pipe = hi.protocol.starts_with(b"pipe\0");
                f.nargs = m.bytes().len();
                f.args[..f.nargs].copy_from_slice(m.bytes());
                0
            }
            PIPE_OPEN if f.down == 0 => E_INVAL,
            // Another writer (with its own handle, so its own session) joins
            // the stream that is already open.
            PIPE_OPEN if f.open => 0,
            PIPE_OPEN => {
                f.reset();
                let r = if f.down_pipe { call_label(f.down, PIPE_OPEN) } else { 0 };
                f.open = !is_err(r);
                r
            }
            PIPE_DATA if f.down != 0 => {
                f.err = 0;
                let data = m.data;
                f.text(&data[..m.bytes().len()]);
                f.flush();
                f.err
            }
            PIPE_END => {
                let mut err = 0;
                if f.down != 0 {
                    f.err = 0;
                    f.finish();
                    err = f.err;
                    if f.down_pipe {
                        let r = call_label(f.down, PIPE_END);
                        if err == 0 && is_err(r) {
                            err = r;
                        }
                    }
                }
                f.disconnect();
                f.open = false;
                err
            }
            _ => E_INVAL,
        };
        // Handles passed with anything but a CONNECT we used are not kept.
        for &h in passed.iter().filter(|&&h| h != 0 && h as u64 != f.down) {
            handle_close(h as u64);
        }
        reply(r, &Message::new(result));
    }
}
