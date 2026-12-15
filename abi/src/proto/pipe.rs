//! Pipe protocol, spoken by the filter servers (upper, rev, grep, wc), which
//! glaze chains into pipelines. Text flows downstream as calls, so each stage
//! answers only once everything after it has taken the text, and an error
//! anywhere comes back up the chain.

use super::*;

/// Text in `data`. The same label as the console's WRITE, so a filter's
/// last stage can write straight to a console handle.
pub const DATA: u64 = 1;
/// Start a stream. The filter opens its own downstream (if that is a pipe)
/// before answering, so opening the first stage opens the whole chain. On a
/// stream that is already open, OPEN just joins it: protocol state is per
/// handle, so anyone else given a handle to write into the stream (such as
/// the wasm server) opens a session of its own first.
pub const OPEN: u64 = 2;
/// End the stream: the filter flushes what it holds (`wc` sends its counts),
/// ends its downstream and lets go of it. Allowed in any state, so it also
/// recovers a handle left uncertain by a filter that died.
pub const END: u64 = 3;
/// Set the filter's downstream: a client handle in `handles[0]` (a pipe or
/// a console), and the stage's arguments in `data` (`grep`'s pattern).
/// Needs `R_WIRE`, so only whoever builds pipelines can rewire one.
pub const CONNECT: u64 = 4;
/// Pipe protocol right: may connect a filter (`CONNECT`).
pub const R_WIRE: u64 = 1 << 8;

pub const IDLE: u8 = 0;
pub const STREAMING: u8 = 1;

const _: () = assert!(DATA == super::console::WRITE);

/// idle -OPEN-> streaming -END-> idle; DATA only while streaming, CONNECT
/// only while idle. None of them is replayed: a restarted filter has lost
/// its downstream, so the stream has to be built again.
pub const PROTOCOL: Protocol = Protocol {
    name: "pipe",
    states: &["idle", "streaming"],
    labels: &[("DATA", DATA), ("OPEN", OPEN), ("END", END), ("CONNECT", CONNECT)],
    rules: &[
        rule(IDLE, CONNECT, OP_CALL, R_WIRE, ST_SAME),
        rule(IDLE, OPEN, OP_CALL, 0, STREAMING),
        rule(STREAMING, DATA, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, END, OP_CALL, 0, IDLE),
    ],
};
