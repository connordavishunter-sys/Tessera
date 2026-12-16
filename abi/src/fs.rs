//! What the fs protocol (`proto::fs`) and the block protocol's pieces
//! carry. The on-disk format itself is the `storage` crate's.

/// The unit of the block protocol's piece labels (the ramdisk's and the
/// disk's `PART_READ`/`PART_WRITE`).
pub const PIECE: usize = 128;

/// The root directory's inode number: an fs handle's badge is the inode
/// of the directory it opens paths from.
pub const ROOT: u32 = 1;

/// A node's kind, in `Stat` and directory listings.
pub const KIND_FILE: u8 = 1;
pub const KIND_DIR: u8 = 2;

/// `STAT`'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub ino: u32,
    pub kind: u8,
    /// Bytes (a file) or entries (a directory).
    pub size: u64,
    /// When it last changed: ns since 1970 (0: not known). A file's when
    /// it was written or truncated, a directory's when an entry was made,
    /// removed or renamed in or out of it.
    pub mtime: u64,
}
