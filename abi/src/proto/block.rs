//! Block protocol, spoken by the ramdisk: a device of `fs::PIECE`-byte
//! pieces, one piece per message (for glaze), whose storage the fs server
//! maps and uses directly (STORAGE), so it outlives the ramdisk.

use super::*;

/// The reply's `args[0]` is the device's size in pieces, `args[1]` the
/// piece size, `args[2]` flags (`PERSISTENT`).
pub const INFO: u64 = 1;
/// The device keeps its contents when its server restarts (a disk; the
/// ramdisk doesn't).
pub const PERSISTENT: u64 = 1;
/// Piece `args[0]`, in `data`.
pub const READ: u64 = 2;
/// Write `data` (one whole piece) to piece `args[0]`. Needs `R_WRITE`.
pub const WRITE: u64 = 3;
/// The ramdisk faults on purpose. Its storage lives on if the fs server
/// holds it (STORAGE), and the fs server gives it to the new ramdisk
/// (ADOPT); else it is gone.
pub const CRASH: u64 = 4;
/// Handles to the storage: memory objects of `OBJECT_PAGES` pages,
/// the device's bytes in order, writable. The reply carries objects
/// `2 * args[0]` and `2 * args[0] + 1` (a handle 0 past the last), and
/// `args[0]` how many there are. Needs `R_WRITE`.
pub const STORAGE: u64 = 5;
/// Take the storage objects in `handles` as objects `2 * args[0]` and
/// `2 * args[0] + 1` in place of mine: a restarted ramdisk gets back what
/// its last instance held. Needs `R_WRITE`.
pub const ADOPT: u64 = 6;
pub const OBJECT_PAGES: u64 = 256;
pub const R_WRITE: u64 = 1 << 8;

/// Reads, writes and STORAGE are replayed after a restart (writing a piece
/// twice is writing it once); CRASH and ADOPT are not.
pub const PROTOCOL: Protocol = Protocol {
    name: "block",
    states: &["ready"],
    labels: &[
        ("INFO", INFO),
        ("READ", READ),
        ("WRITE", WRITE),
        ("CRASH", CRASH),
        ("STORAGE", STORAGE),
        ("ADOPT", ADOPT),
    ],
    rules: &[
        rule(0, INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, WRITE, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
        rule(0, STORAGE, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, ADOPT, OP_CALL, R_WRITE, 0),
    ],
};

/// INFO's reply.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    /// The device's size, in pieces.
    pub pieces: u64,
    pub piece_size: u64,
    /// `PERSISTENT`.
    pub flags: u64,
}

impl Info {
    pub fn put(&self, m: &mut crate::Message) {
        m.args[..3].copy_from_slice(&[self.pieces, self.piece_size, self.flags]);
    }
    pub fn get(m: &crate::Message) -> Info {
        Info { pieces: m.args[0], piece_size: m.args[1], flags: m.args[2] }
    }
    pub fn persistent(&self) -> bool {
        self.flags & PERSISTENT != 0
    }
}
