//! Wasm protocol, spoken by the wasm runtime server, which runs WebAssembly
//! modules sent to it at run time, sandboxed in its own address space.

use super::*;

/// Start a new module (the old one is dropped).
pub const BEGIN: u64 = 1;
/// The next bytes of the module, in `data`. `E_NOSPACE` past
/// `MAX_MODULE` bytes.
pub const CHUNK: u64 = 2;
/// Run an exported function: its name in `data` (empty: "main"), up to
/// three integer arguments in `args[1..4]`, the fuel (instructions it may
/// execute; 0: `FUEL`) in `args[0]`, and in `handles[0]` a handle that
/// takes WRITE (a console, a pipe) for what the module prints. The module
/// is checked the first time it runs. The reply: label 0 with the
/// function's result in `args[0]`, the fuel used in `args[1]`, whether
/// there was a result in `args[2]` and its type (0x7F i32, 0x7E i64) in
/// `args[3]`; or `E_TRAP` with the trap in `args[0]`
/// (`TRAP_*`); or `E_INVAL` for a module the runtime can't run. Errors
/// carry a message in `data`.
pub const RUN: u64 = 3;
pub const MAX_MODULE: usize = 32 * 1024;
pub const FUEL: u64 = 50_000_000;

pub const TRAP_UNREACHABLE: u64 = 1;
/// A load or store outside linear memory.
pub const TRAP_MEMORY: u64 = 2;
pub const TRAP_DIV_ZERO: u64 = 3;
/// Signed division overflow (`i32::MIN / -1`).
pub const TRAP_OVERFLOW: u64 = 4;
/// The fuel ran out: the module ran too long.
pub const TRAP_FUEL: u64 = 5;
/// Too many nested calls, or the value stack is full.
pub const TRAP_STACK: u64 = 6;

pub const EMPTY: u8 = 0;
pub const LOADING: u8 = 1;
pub const LOADED: u8 = 2;

/// empty/any -BEGIN-> loading -CHUNK*-> loading -RUN-> loaded -RUN*->
/// loaded. A RUN that fails leaves the state alone, so a broken module is
/// still "loading": send another BEGIN. Nothing is replayed: running a
/// module twice could print twice, and a restarted server has lost the
/// module.
pub const PROTOCOL: Protocol = Protocol {
    name: "wasm",
    states: &["empty", "loading", "loaded"],
    labels: &[("BEGIN", BEGIN), ("CHUNK", CHUNK), ("RUN", RUN)],
    rules: &[
        rule(ST_ANY, BEGIN, OP_CALL, 0, LOADING),
        rule(LOADING, CHUNK, OP_CALL, 0, ST_SAME),
        rule(LOADING, RUN, OP_CALL, 0, LOADED),
        rule(LOADED, RUN, OP_CALL, 0, ST_SAME),
    ],
};

/// RUN's reply, when the function returned.
#[derive(Clone, Copy, Debug)]
pub struct Ran {
    /// What it returned, if it returns a value, and that value's type
    /// (0x7F i32, 0x7E i64).
    pub result: Option<(u64, u8)>,
    /// Instructions it ran.
    pub fuel: u64,
}

impl Ran {
    pub fn put(&self, m: &mut crate::Message) {
        let (v, ty) = self.result.unwrap_or((0, 0));
        m.args = [v, self.fuel, self.result.is_some() as u64, ty as u64];
    }
    pub fn get(m: &crate::Message) -> Ran {
        Ran { result: if m.args[2] != 0 { Some((m.args[0], m.args[3] as u8)) } else { None }, fuel: m.args[1] }
    }
}
