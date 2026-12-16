//! Names protocol, spoken by the name server: a directory of services. A
//! service registers a client handle to itself under a name; anyone who
//! asks gets a copy of it. A name whose endpoint has died is dropped. The
//! registrations die with the server's instance: a registrar WATCHes it,
//! to register again after a restart (init does).

use super::*;

/// Register the client handle in `handles[0]` (it needs `R_GRANT`, so it
/// can be handed on) under the name in `data` (1-15 characters: letters,
/// digits, `-`, `_`). `E_EXIST` if the name is taken. Needs
/// `R_REGISTER`.
pub const REGISTER: u64 = 1;
/// A copy of the handle registered under the name in `data`, in the
/// reply's `handles[0]`; `args[0]` is the protocol's index in `PROTOCOLS`.
/// `E_NOENT` if there is none.
pub const LOOKUP: u64 = 2;
/// Entry `args[0]`: its name in `data`, its protocol's index in `args[1]`.
/// `E_NOENT` past the last one.
pub const LIST: u64 = 3;
/// Fault, to show what a restart loses (the registrations) and who
/// registers again.
pub const CRASH: u64 = 4;
/// Never answered: the call waits as long as this instance of the server
/// lives, and fails with `E_DEAD` when it dies (it isn't replayed), so the
/// caller knows to register again. `E_NOSPACE` if the server holds
/// `WATCHERS` already. Needs `R_REGISTER`.
pub const WATCH: u64 = 5;
/// WATCH calls the server holds at once.
pub const WATCHERS: usize = 4;
/// Names protocol right: may register.
pub const R_REGISTER: u64 = 1 << 8;
pub const NAME_LEN: usize = 15;

pub const PROTOCOL: Protocol = Protocol {
    name: "names",
    states: &["ready"],
    labels: &[("REGISTER", REGISTER), ("LOOKUP", LOOKUP), ("LIST", LIST), ("CRASH", CRASH), ("WATCH", WATCH)],
    rules: &[
        rule(0, REGISTER, OP_CALL, R_REGISTER, 0),
        rule(0, LOOKUP, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
        rule(0, WATCH, OP_CALL, R_REGISTER, 0),
    ],
};

/// A valid service name.
pub fn valid_service_name(n: &[u8]) -> bool {
    !n.is_empty() && n.len() <= NAME_LEN && n.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
