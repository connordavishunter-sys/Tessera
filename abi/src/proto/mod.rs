//! Protocols: the rules the kernel checks each message against, and one
//! module per protocol with its labels, rights and rules.

pub mod console;
pub mod ping;
pub mod glaze;
pub mod pipe;
pub mod wasm;
pub mod edu;
pub mod rng;
pub mod time;
pub mod usb;
pub mod acpi;
pub mod block;
pub mod disk;
pub mod names;
pub mod fs;
pub mod input;
pub mod display;
pub mod net;

// ---------------------------------------------------------------------------
// Protocols
//
// A protocol lists which labels a client may send in which state, whether as a
// `call` or a one-way `send`, which protocol right each needs, and the state it
// leads to. The kernel checks every message against the protocol of the
// endpoint it is sent to; anything without a matching rule fails with
// `E_PROTOCOL` (or `E_PERM` for a missing right) and is never delivered.
// State is kept per client handle and starts at 0.
// ---------------------------------------------------------------------------

/// Rule state: matches in every state, including `ST_UNCERTAIN`.
pub const ST_ANY: u8 = 0xFF;
/// Rule next state: leave the state as it is.
pub const ST_SAME: u8 = 0xFF;
/// A handle's state after a call that was delivered but never answered (it
/// timed out, or the server died) in a protocol with more than one state.
/// Only `ST_ANY` rules match until one of them sets a known state again.
pub const ST_UNCERTAIN: u8 = 0xFE;

pub const OP_CALL: u8 = 1;
pub const OP_SEND: u8 = 2;
pub const OP_EITHER: u8 = OP_CALL | OP_SEND;
/// With `OP_CALL`: the call is safe to perform twice. If the server dies
/// before answering it and is restarted, the kernel delivers the call again
/// to the new instance (at most `MAX_REPLAYS` times) instead of failing it
/// with `E_DEAD`. The caller just sees the answer.
pub const OP_REPLAY: u8 = 4;
/// How many times one call is replayed. A request that kills its server
/// every time then fails with `E_DEAD` instead of crashing it forever.
pub const MAX_REPLAYS: u64 = 1;

#[derive(Clone, Copy)]
pub struct Rule {
    pub state: u8,
    pub label: u64,
    pub op: u8,
    /// Protocol rights the handle needs (0: none).
    pub right: u64,
    pub next: u8,
}

pub struct Protocol {
    pub name: &'static str,
    /// State names; state 0 is the initial state. At most 8.
    pub states: &'static [&'static str],
    /// Label names, for tools such as glaze's `call` command.
    pub labels: &'static [(&'static str, u64)],
    pub rules: &'static [Rule],
}

impl Protocol {
    pub fn state_name(&self, st: u64) -> &'static str {
        match st {
            s if s == ST_UNCERTAIN as u64 => "uncertain",
            s => self.states.get(s as usize).copied().unwrap_or("?"),
        }
    }
    pub fn label(&self, name: &str) -> Option<u64> {
        self.labels.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|&(_, l)| l)
    }
    pub fn label_name(&self, label: u64) -> Option<&'static str> {
        self.labels.iter().find(|&&(_, l)| l == label).map(|&(n, _)| n)
    }
}

pub(crate) const fn rule(state: u8, label: u64, op: u8, right: u64, next: u8) -> Rule {
    Rule { state, label, op, right, next }
}

pub const PROTOCOLS: [&Protocol; 17] = [
    &console::PROTOCOL,
    &ping::PROTOCOL,
    &glaze::PROTOCOL,
    &pipe::PROTOCOL,
    &wasm::PROTOCOL,
    &edu::PROTOCOL,
    &usb::PROTOCOL,
    &acpi::PROTOCOL,
    &block::PROTOCOL,
    &fs::PROTOCOL,
    &disk::PROTOCOL,
    &names::PROTOCOL,
    &rng::PROTOCOL,
    &time::PROTOCOL,
    &input::PROTOCOL,
    &display::PROTOCOL,
    &net::PROTOCOL,
];

/// A protocol's index in `PROTOCOLS` (what `ep_create` takes).
pub fn protocol_index(name: &str) -> Option<u64> {
    PROTOCOLS.iter().position(|p| p.name == name).map(|i| i as u64)
}

pub fn protocol(name: &str) -> Option<&'static Protocol> {
    PROTOCOLS.iter().copied().find(|p| p.name == name)
}

/// Text a message carries in `data`: a copy, so it outlives the message.
#[derive(Clone, Copy)]
pub struct Text {
    len: usize,
    buf: [u8; crate::MSG_DATA],
}

impl Text {
    pub const EMPTY: Text = Text { len: 0, buf: [0; crate::MSG_DATA] };

    pub fn of(m: &crate::Message) -> Text {
        let mut t = Text::EMPTY;
        let b = m.bytes();
        t.buf[..b.len()].copy_from_slice(b);
        t.len = b.len();
        t
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    /// The text, or "?" if it isn't UTF-8.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("?")
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Honours width and alignment (`{:<16}`), as `str` does.
impl core::fmt::Display for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.pad(self.as_str())
    }
}

/// A request that failed: the error (the kernel's, or the server's reply
/// label), the reply's `args[0]` and its text, for protocols whose errors
/// carry them (a wasm trap and its message, a parse error's reason).
#[derive(Clone, Copy)]
pub struct Error {
    pub code: u64,
    pub arg: u64,
    pub why: Text,
    /// The server answered with it (else the kernel failed the call).
    pub server: bool,
}

impl Error {
    pub const fn new(code: u64) -> Error {
        Error { code, arg: 0, why: Text::EMPTY, server: false }
    }
    /// From an error reply.
    pub fn reply(m: &crate::Message) -> Error {
        Error { code: m.label, arg: 0, why: Text::EMPTY, server: true }
    }
    /// From an error reply whose `args[0]` and text mean something.
    pub fn with_why(m: &crate::Message) -> Error {
        Error { code: m.label, arg: m.args[0], why: Text::of(m), server: true }
    }
}

/// The server's reason if it gave one, else the error's name.
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        if self.why.is_empty() { f.pad(crate::err_name(self.code)) } else { self.why.fmt(f) }
    }
}

impl Error {
    pub fn name(&self) -> &'static str {
        crate::err_name(self.code)
    }
    /// The error's name, then its reason if it has one: "E_IO: why".
    pub fn detail(&self) -> Detail<'_> {
        Detail(self)
    }
}

pub struct Detail<'a>(&'a Error);

impl core::fmt::Display for Detail<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str(self.0.name())?;
        if !self.0.why.is_empty() {
            write!(f, ": {}", self.0.why)?;
        }
        Ok(())
    }
}

pub type Result<T> = core::result::Result<T, Error>;

/// "ok", or the error's name: what a request came to.
pub fn outcome<T>(r: &Result<T>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(e) => e.name(),
    }
}

/// A request: `label`, up to four `args`, `data`.
pub fn request(label: u64, args: &[u64], data: &[u8]) -> crate::Message {
    let mut m = crate::Message::new(label);
    m.args[..args.len()].copy_from_slice(args);
    m.set_bytes(data);
    m
}
