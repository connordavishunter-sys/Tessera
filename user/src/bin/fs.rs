//! The fs server: the kiln file system (`abi::fs`), served over `PROTO_FS`,
//! with its log on the ramdisk (`PROTO_BLOCK`).
//!
//! Handles are capabilities: each names one file or directory by its
//! badge, the node's inode number. Opening a path mints a new handle for
//! what it names, read-only (OPEN) or writable (OPEN_RW, which needs the
//! write right on the handle it goes through, so read-only stays
//! read-only all the way down). Paths can't go up (`..`), so a directory
//! handle reaches only its own subtree. Inode numbers are never reused,
//! so handles survive this server's restarts: the new instance replays the
//! log and every badge means what it meant.
//!
//! If the ramdisk restarts (its endpoint's epoch changes), its contents
//! are gone; the volume is still here in memory, so the next request writes
//! it all back first (a compaction).
#![no_std]
#![no_main]

use abi::fs::{self, Disk, Info, Volume, KIND_DIR, KIND_FILE, PIECE};
use ulib::*;

ulib::entry!(main);

/// The ramdisk, through `H_FS_BLOCK`.
struct Blk;

impl Disk for Blk {
    fn pieces(&mut self) -> u64 {
        let mut m = Message::new(BLK_INFO);
        match blk(&mut m) {
            Ok(()) if m.args[1] == PIECE as u64 => m.args[0],
            _ => 0, // mount refuses a device this small
        }
    }
    fn read(&mut self, piece: u64, buf: &mut [u8; PIECE]) -> Result<(), u64> {
        let mut m = Message::new(BLK_READ);
        m.args[0] = piece;
        blk(&mut m)?;
        if m.len != PIECE as u64 {
            return Err(E_INVAL);
        }
        buf.copy_from_slice(&m.data[..PIECE]);
        Ok(())
    }
    fn write(&mut self, piece: u64, buf: &[u8; PIECE]) -> Result<(), u64> {
        let mut m = Message::new(BLK_WRITE);
        m.args[0] = piece;
        m.set_bytes(buf);
        blk(&mut m)
    }
}

fn blk(m: &mut Message) -> Result<(), u64> {
    let r = call(H_FS_BLOCK, m);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) { Err(r) } else { Ok(()) }
}

/// The ramdisk's epoch: how many times it has restarted.
fn blk_epoch() -> u64 {
    let mut hi = HandleInfo::default();
    handle_info(H_FS_BLOCK, &mut hi);
    hi.epoch
}

struct Fs {
    vol: &'static mut Volume,
    mounted: bool,
    epoch: u64,
    mount_us: u64,
    /// Times the ramdisk restarted and the volume was written back.
    rewrites: u64,
}

fn main() {
    console::set_output(H_FS_CONSOLE);
    let pages = core::mem::size_of::<Volume>().div_ceil(4096) as u64;
    let va = mem_alloc(pages);
    if is_err(va) {
        println!("fs: no memory for the volume ({})", err_name(va));
        loop {
            sleep(TIMEOUT_NEVER);
        }
    }
    // All zeroes is an empty Volume, and mem_alloc's pages are zeroed.
    let vol = unsafe { &mut *(va as *mut Volume) };
    let mut fs = Fs { vol, mounted: false, epoch: 0, mount_us: 0, rewrites: 0 };
    fs.mount();
    let mut m = Message::new(0);
    loop {
        let r = recv(H_SERVICE, &mut m);
        if is_err(r) {
            continue;
        }
        for &h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(h as u64); // nothing here takes handles
        }
        m.handles = [0, 0];
        fs.check_disk();
        let minted = fs.serve(&mut m);
        if r != 0 {
            m.handles[0] = minted as u32;
            if reply(r, &m) == E_NOSPACE {
                // The caller's handle table is full: say so, without one.
                m.handles[0] = 0;
                m.label = E_NOSPACE;
                reply(r, &m);
            }
        }
        if minted != 0 {
            handle_close(minted); // the caller has its own copy now
        }
    }
}

impl Fs {
    fn mount(&mut self) {
        self.epoch = blk_epoch();
        let t0 = now_ns();
        if let Err(e) = self.vol.mount(&mut Blk) {
            println!("fs: can't mount the ramdisk: {}", err_name(e));
            return;
        }
        self.mount_us = (now_ns() - t0) / 1000;
        self.mounted = true;
        let i = self.vol.info();
        if i.formatted {
            println!("fs: made a new volume on the ramdisk ({} KiB)", i.pieces * PIECE as u64 / 1024);
        } else {
            println!(
                "fs: mounted: replayed {} records in {} us: {} file{}, {} director{}, {} bytes{}",
                i.replayed,
                self.mount_us,
                i.files,
                plural(i.files, "", "s"),
                i.dirs,
                plural(i.dirs, "y", "ies"),
                i.bytes,
                stop_text(&i)
            );
        }
    }

    /// If the ramdisk restarted, it has lost the log: write the volume back.
    fn check_disk(&mut self) {
        if !self.mounted {
            self.mount();
            return;
        }
        let epoch = blk_epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        match self.vol.compact(&mut Blk) {
            Ok(()) => {
                self.rewrites += 1;
                println!("fs: the ramdisk restarted and lost the log; wrote the volume back ({} records)", self.vol.info().records);
            }
            Err(e) => println!("fs: the ramdisk restarted; writing the volume back failed: {}", err_name(e)),
        }
    }

    /// Answer `m` in place (label 0 or an error). Returns a handle to pass
    /// back with the reply, or 0.
    fn serve(&mut self, m: &mut Message) -> u64 {
        let label = m.label;
        let mut minted = 0;
        let r = if !self.mounted {
            Err(E_DEAD)
        } else if m.badge > u32::MAX as u64 {
            Err(E_INVAL)
        } else {
            self.op(label, m.badge as u32, m, &mut minted)
        };
        if label != FS_READ && label != FS_LIST && label != FS_INFO {
            m.len = 0;
        }
        m.label = match r {
            Ok(()) => 0,
            Err(e) => {
                m.len = 0;
                e
            }
        };
        minted
    }

    fn op(&mut self, label: u64, ino: u32, m: &mut Message, minted: &mut u64) -> Result<(), u64> {
        let vol = &mut *self.vol;
        let mut d = Blk;
        match label {
            FS_APPEND => vol.append(&mut d, ino, m.bytes()),
            FS_WRITE => vol.write(&mut d, ino, m.args[0], m.bytes()),
            FS_TRUNCATE => vol.truncate(&mut d, ino, m.args[0]),
            FS_READ => {
                let want = match m.args[1] {
                    0 => MSG_DATA,
                    n => (n as usize).min(MSG_DATA),
                };
                let n = vol.read(ino, m.args[0], &mut m.data[..want])?;
                m.len = n as u64;
                Ok(())
            }
            FS_STAT => {
                let st = vol.stat(ino)?;
                put_stat(m, &st);
                Ok(())
            }
            FS_LIST => {
                let (name, st) = vol.entry(ino, m.args[0])?;
                let mut buf = [0u8; fs::NAME_MAX];
                buf[..name.len()].copy_from_slice(name);
                let n = name.len();
                put_stat(m, &st);
                m.set_bytes(&buf[..n]);
                Ok(())
            }
            FS_OPEN | FS_OPEN_RW => {
                let rw = label == FS_OPEN_RW;
                let flags = if rw { m.args[0] } else { 0 };
                let target = open(vol, &mut d, ino, m.bytes(), flags)?;
                let st = vol.stat(target)?;
                if rw && flags & FS_TRUNC != 0 && st.kind == KIND_FILE && st.size != 0 {
                    vol.truncate(&mut d, target, 0)?;
                }
                let rights = R_CALL | R_GRANT | if rw { R_FS_WRITE } else { 0 };
                let h = handle_mint(H_SERVICE, rights, target as u64);
                if is_err(h) {
                    return Err(h);
                }
                *minted = h;
                let st = vol.stat(target)?;
                put_stat(m, &st);
                Ok(())
            }
            FS_UNLINK => {
                if m.len == 0 {
                    return Err(E_INVAL); // not the node the handle names
                }
                let target = vol.walk(ino, m.bytes())?;
                vol.unlink(&mut d, target)
            }
            FS_INFO => {
                vol.stat(ino)?; // any live handle may ask
                let mut w = Line::new();
                let i = vol.info();
                if !info_line(&mut w, &i, m.args[0], self.mount_us, self.rewrites) {
                    return Err(E_NOENT);
                }
                m.set_bytes(w.bytes());
                Ok(())
            }
            FS_COMPACT => {
                vol.compact(&mut d)?;
                let i = vol.info();
                m.args[0] = i.records;
                m.args[1] = i.head;
                Ok(())
            }
            FS_CRASH => {
                unsafe { core::ptr::read_volatile(0x10 as *const u8) }; // page 0 is never mapped
                Ok(())
            }
            _ => Err(E_INVAL), // the kernel lets nothing else through
        }
    }
}

/// The node `path` names below `dir`, made first if `flags` has FS_CREATE
/// (a directory with FS_DIR). Something already there must be of the kind
/// asked for.
fn open(vol: &mut Volume, d: &mut Blk, dir: u32, path: &[u8], flags: u64) -> Result<u32, u64> {
    if flags & FS_CREATE == 0 || path.is_empty() {
        return vol.walk(dir, path);
    }
    let kind = if flags & FS_DIR != 0 { KIND_DIR } else { KIND_FILE };
    let (parent, name) = match path.iter().rposition(|&c| c == b'/') {
        Some(i) => (vol.walk(dir, &path[..i])?, &path[i + 1..]),
        None => (dir, path),
    };
    if vol.stat(parent)?.kind != KIND_DIR {
        return Err(E_NOENT); // as walk: a file has no entries
    }
    match vol.walk(parent, name) {
        Ok(ino) if vol.stat(ino)?.kind == kind => Ok(ino),
        Ok(_) => Err(E_EXIST),
        Err(E_NOENT) => vol.create(d, parent, name, kind),
        Err(e) => Err(e),
    }
}

fn plural(n: u64, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn put_stat(m: &mut Message, st: &fs::Stat) {
    m.args[0] = st.kind as u64;
    m.args[1] = st.size;
    m.args[2] = st.ino as u64;
}

fn stop_text(i: &Info) -> &'static str {
    match i.stop {
        fs::STOP_TORN => "; erased a torn record at the end",
        fs::STOP_BAD => "; erased a bad record (the log stops there)",
        _ => "",
    }
}

/// Line `n` of the volume report.
fn info_line(w: &mut Line, i: &Info, n: u64, mount_us: u64, rewrites: u64) -> bool {
    use core::fmt::Write;
    let _ = match n {
        0 => write!(
            w,
            "volume:   ramdisk, {} KiB in {}-byte pieces; epoch {}",
            i.pieces * PIECE as u64 / 1024,
            PIECE,
            i.seq
        ),
        1 => write!(
            w,
            "log:      region {}, {} of {} pieces used ({}%), {} records",
            i.region,
            i.head,
            i.region_pieces,
            i.head * 100 / i.region_pieces.max(1),
            i.records
        ),
        2 => write!(
            w,
            "contents: {} file{} ({} bytes), {} director{}; {} of {} data blocks; next inode {}",
            i.files,
            plural(i.files, "", "s"),
            i.bytes,
            i.dirs,
            plural(i.dirs, "y", "ies"),
            i.blocks_used,
            fs::DATA_BLOCKS,
            i.next_ino
        ),
        3 if i.formatted => write!(w, "mount:    made a new volume"),
        3 => write!(w, "mount:    replayed {} records in {} us{}", i.replayed, mount_us, stop_text(i)),
        4 => write!(w, "since:    {} compactions, {} ramdisk restarts written back", i.compactions, rewrites),
        _ => return false,
    };
    true
}

/// A line of text in a message-sized buffer.
struct Line {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Line { buf: [0; MSG_DATA], len: 0 }
    }
    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(MSG_DATA - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}
