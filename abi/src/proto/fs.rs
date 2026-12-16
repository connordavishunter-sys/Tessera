//! File system protocol, spoken by the fs server. A handle is a file or a
//! directory: its badge is the node's inode number, which is never reused,
//! so handles keep working across fs restarts. Writing needs `R_WRITE`,
//! which the kernel checks, so a copy made without it (`handle_dup`) and
//! everything opened through that copy is read-only. Paths are relative to
//! the directory handle they are sent through, and can't contain `.` or
//! `..`: a directory handle reaches only what is below it.

use super::*;

/// Append `data` to the file. The same label as the console's WRITE and the
/// pipe's DATA, so a file can take any task's output.
pub const APPEND: u64 = 1;
/// Up to `args[1]` bytes (at most `MSG_DATA`) from offset `args[0]`, in
/// `data`; none at the end.
pub const READ: u64 = 2;
/// Write `data` at offset `args[0]`.
pub const WRITE: u64 = 3;
/// Set the file's size to `args[0]`.
pub const TRUNCATE: u64 = 4;
/// The reply's `args[0]` is the kind (`fs::KIND_FILE`, `fs::KIND_DIR`),
/// `args[1]` the size (bytes, or entries), `args[2]` the inode number,
/// `args[3]` when it last changed (ns since 1970; 0: not known).
pub const STAT: u64 = 5;
/// Directory entry `args[0]`: its name in `data`, and `args` as for STAT.
/// E_NOENT past the last one.
pub const LIST: u64 = 6;
/// Open the path in `data` (empty: this node): a read-only handle comes
/// back in `handles[0]`, and `args` as for STAT.
pub const OPEN: u64 = 7;
/// Open the path in `data` for writing, as OPEN but the handle has
/// `R_WRITE`. Flags in `args[0]`: `CREATE` makes it if it isn't
/// there (`DIR`: as a directory), `TRUNC` empties a file.
pub const OPEN_RW: u64 = 8;
/// Remove the file or empty directory at the path in `data`.
pub const UNLINK: u64 = 9;
/// Line `args[0]` of the volume's report, in `data`; E_NOENT past the last.
pub const INFO: u64 = 10;
/// Clean the log now: a checkpoint, the segments at most half live moved
/// to its head, and a checkpoint (it cleans by itself when space runs
/// low). The reply's `args[0]` is how many segments were cleaned, `args[1]`
/// and `args[2]` the free segments and all of them.
pub const COMPACT: u64 = 11;
/// The fs server faults on purpose; the restarted one mounts the volume
/// again.
pub const CRASH: u64 = 12;
/// Read up to `args[1]` bytes from offset `args[0]` into the memory object
/// in `handles[0]` (it needs `R_MEM_WRITE`), at byte `args[2]` of it: for
/// big reads, a message's worth of data each is slow. The reply's `args[0]`
/// is the bytes read (0 at the end). The server maps the object for the
/// call only.
pub const READ_MEM: u64 = 13;
/// Write `args[1]` bytes at offset `args[0]` from the memory object in
/// `handles[0]`, from byte `args[2]` of it.
pub const WRITE_MEM: u64 = 14;
/// Rename or move the node at the first path in `data` to the second (a
/// NUL between them), both below the directory the handle names: one
/// atomic step. A file at the new path is replaced by a file; anything
/// else there fails with E_EXIST, and a directory can't move below itself
/// (E_INVAL).
pub const RENAME: u64 = 15;
pub const R_WRITE: u64 = 1 << 8;
pub const CREATE: u64 = 1;
pub const DIR: u64 = 2;
pub const TRUNC: u64 = 4;

/// Everything but UNLINK, RENAME and CRASH is safe to replay: writes put the same
/// bytes in the same place, and creating what is already there just opens
/// it. (APPEND is the exception that proves the rule: appending twice adds
/// twice, so it isn't replayed.) READ_MEM and WRITE_MEM carry a handle,
/// which a replay doesn't: a client whose call failed with E_DEAD sends it
/// again.
pub const PROTOCOL: Protocol = Protocol {
    name: "fs",
    states: &["ready"],
    labels: &[
        ("APPEND", APPEND),
        ("READ", READ),
        ("WRITE", WRITE),
        ("TRUNCATE", TRUNCATE),
        ("STAT", STAT),
        ("LIST", LIST),
        ("OPEN", OPEN),
        ("OPEN_RW", OPEN_RW),
        ("UNLINK", UNLINK),
        ("INFO", INFO),
        ("COMPACT", COMPACT),
        ("CRASH", CRASH),
        ("READ_MEM", READ_MEM),
        ("WRITE_MEM", WRITE_MEM),
        ("RENAME", RENAME),
    ],
    rules: &[
        rule(0, APPEND, OP_CALL, R_WRITE, 0),
        rule(0, READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, WRITE, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, TRUNCATE, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, STAT, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, OPEN, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, OPEN_RW, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, UNLINK, OP_CALL, R_WRITE, 0),
        rule(0, INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, COMPACT, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
        rule(0, READ_MEM, OP_CALL, 0, 0),
        rule(0, WRITE_MEM, OP_CALL, R_WRITE, 0),
        rule(0, RENAME, OP_CALL, R_WRITE, 0),
    ],
};

const _: () = assert!(APPEND == super::console::WRITE);

/// STAT's reply, and OPEN's, OPEN_RW's and LIST's.
pub fn put_stat(m: &mut crate::Message, st: &crate::fs::Stat) {
    m.args[0] = st.kind as u64;
    m.args[1] = st.size;
    m.args[2] = st.ino as u64;
    m.args[3] = st.mtime;
}

pub fn get_stat(m: &crate::Message) -> crate::fs::Stat {
    crate::fs::Stat { kind: m.args[0] as u8, size: m.args[1], ino: m.args[2] as u32, mtime: m.args[3] }
}

/// COMPACT's reply.
#[derive(Clone, Copy, Debug)]
pub struct Compacted {
    /// Segments cleaned.
    pub cleaned: u64,
    /// Free segments now, and all of them.
    pub free: u64,
    pub total: u64,
}

impl Compacted {
    pub fn put(&self, m: &mut crate::Message) {
        m.args = [self.cleaned, self.free, self.total, 0];
    }
    pub fn get(m: &crate::Message) -> Compacted {
        Compacted { cleaned: m.args[0], free: m.args[1], total: m.args[2] }
    }
}
