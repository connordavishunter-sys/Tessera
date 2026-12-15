//! Ping server test protocol (message labels).

use super::*;

/// Replies with `args[0] + 1`, in any state.
pub const ECHO: u64 = 1;
/// Gets no reply, so the caller can test its timeout.
pub const DROP: u64 = 2;
pub const BEGIN: u64 = 3;
pub const END: u64 = 4;
/// Back to idle from any state, including uncertain.
pub const RESET: u64 = 5;
/// Passes a console handle in `handles[0]`; ping writes `"ping: " + data`
/// through it, then closes it. The reply's `args[0]` is the name the
/// handle arrived with (`HandleInfo::name`).
pub const PRINT: u64 = 6;
/// Ping keeps the handles passed with it; the reply's `args[0]` is how many
/// it now holds. For filling a handle table in tests.
pub const KEEP: u64 = 7;
/// Ping closes every handle it kept; `args[0]` is how many.
pub const FREE: u64 = 8;
/// Ping faults on purpose (and the kernel restarts it). Not replayed.
pub const CRASH: u64 = 9;
/// Replayable. Ping faults while the call has been replayed fewer than
/// `args[0]` times, then answers with `args[0]` = the replay count. So
/// `args[0] = 1` succeeds through one replay, and 2 runs out of replays.
pub const FLAKY: u64 = 10;

pub const IDLE: u8 = 0;
pub const SESSION: u8 = 1;

/// Two states, to exercise transitions and recovery: idle -BEGIN-> session
/// -END-> idle, with ECHO, DROP and RESET allowed anywhere. ECHO, RESET and
/// FLAKY are replayed after a crash; BEGIN and END are not, because the new
/// instance has no record of the session they act on.
pub const PROTOCOL: Protocol = Protocol {
    name: "ping",
    states: &["idle", "session"],
    labels: &[
        ("ECHO", ECHO),
        ("DROP", DROP),
        ("BEGIN", BEGIN),
        ("END", END),
        ("RESET", RESET),
        ("PRINT", PRINT),
        ("KEEP", KEEP),
        ("FREE", FREE),
        ("CRASH", CRASH),
        ("FLAKY", FLAKY),
    ],
    rules: &[
        rule(ST_ANY, ECHO, OP_CALL | OP_REPLAY, 0, ST_SAME),
        rule(ST_ANY, DROP, OP_CALL, 0, ST_SAME),
        rule(IDLE, BEGIN, OP_CALL, 0, SESSION),
        rule(SESSION, END, OP_CALL, 0, IDLE),
        rule(ST_ANY, RESET, OP_CALL | OP_REPLAY, 0, IDLE),
        rule(ST_ANY, PRINT, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, KEEP, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, FREE, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, CRASH, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, FLAKY, OP_CALL | OP_REPLAY, 0, ST_SAME),
    ],
};
