//! The fs server: the kiln file system (`abi::fs`), served over `PROTO_FS`,
//! with its log on the ramdisk (`PROTO_BLOCK`). The same program runs a
//! second time as `diskfs`, with its log on the disk's kiln data partition
//! (the NVMe driver's `PROTO_DISK` PART labels), where it survives a
//! reboot.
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
//! it all back first (a compaction). A disk keeps its contents when its
//! driver restarts (it says so, `BLK_PERSISTENT`), so then nothing is
//! written back: a write the driver died doing is replayed to the new one
//! by the kernel.
#![no_std]
#![no_main]

use abi::fs::{self, Disk, Info, Volume, KIND_DIR, KIND_FILE, PIECE};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use ulib::*;

ulib::entry!(main);

/// Whether this is the disk fs (task `diskfs`) rather than the ramdisk's.
static ON_DISK: AtomicBool = AtomicBool::new(false);

fn on_disk() -> bool {
    ON_DISK.load(Relaxed)
}

/// How I sign what I print.
fn me() -> &'static str {
    if on_disk() { "diskfs" } else { "fs" }
}

/// The most of a kiln partition the disk fs uses: the volume holds at most
/// 1 MiB of data, so a log of 16 MiB in two regions is plenty, and a
/// partition of any size (the laptop's free space is 127 GiB) mounts as
/// quickly as a small one.
const DISK_PIECES_MAX: u64 = (16 << 20) / PIECE as u64;

/// The device, through `H_FS_BLOCK`: the ramdisk (block protocol), or the
/// disk's kiln partition (the disk protocol's PART labels, which take the
/// same messages).
struct Blk;

/// The labels for INFO, READ and WRITE.
fn labels() -> (u64, u64, u64) {
    if on_disk() { (DISK_PART_INFO, DISK_PART_READ, DISK_PART_WRITE) } else { (BLK_INFO, BLK_READ, BLK_WRITE) }
}

/// The device's INFO: size in pieces (as this server uses it), flags, and
/// the partition number on a disk.
fn dev_info() -> Result<(u64, u64, u64), u64> {
    let mut m = Message::new(labels().0);
    blk(&mut m)?;
    if m.args[1] != PIECE as u64 {
        return Err(E_INVAL);
    }
    // On a disk, whole blocks only: pieces move a block at a time.
    let pieces = if on_disk() { m.args[0].min(DISK_PIECES_MAX) / PER_BLOCK * PER_BLOCK } else { m.args[0] };
    Ok((pieces, m.args[2], m.args[3]))
}

/// Pieces in a disk block.
const PER_BLOCK: u64 = (DISK_BLOCK / PIECE) as u64;
/// Blocks in the window.
const WINDOW: u64 = 16;

/// diskfs's buffer, lent to the NVMe driver (`DISK_PART_BUF`): a window
/// onto `valid` consecutive blocks of the partition from `start`, as they
/// are on the disk. Reads fill it `WINDOW` blocks at a time (mounting reads
/// the log in order); a piece write changes the piece in it and writes its
/// block back whole.
struct Window {
    h: u64,
    va: u64,
    start: u64,
    valid: u64,
    /// The partition's size in blocks, as this server uses it.
    blocks: u64,
    /// Block calls, and times the buffer was lent again (a new driver).
    calls: u64,
    lends: u64,
}

struct WinCell(core::cell::UnsafeCell<Window>);
unsafe impl Sync for WinCell {}
static WIN: WinCell =
    WinCell(core::cell::UnsafeCell::new(Window { h: 0, va: 0, start: 0, valid: 0, blocks: 0, calls: 0, lends: 0 }));

fn win() -> &'static mut Window {
    unsafe { &mut *WIN.0.get() }
}

/// Lend the driver my buffer (making it the first time).
fn lend() -> Result<(), u64> {
    let w = win();
    if w.h == 0 {
        let h = mem_create(WINDOW);
        if is_err(h) {
            return Err(h);
        }
        let va = mem_map(h);
        if is_err(va) {
            handle_close(h);
            return Err(va);
        }
        (w.h, w.va) = (h, va);
    }
    let mut m = Message::new(DISK_PART_BUF);
    m.handles[0] = w.h as u32;
    blk(&mut m)?;
    if m.args[0] < WINDOW {
        return Err(E_INVAL);
    }
    w.lends += 1;
    Ok(())
}

/// A block call for `n` blocks from `first`, at block `at` of the window.
/// A driver that has restarted has no buffer: lend it again and retry.
fn block_call(label: u64, first: u64, n: u64, at: u64) -> Result<(), u64> {
    for _ in 0..2 {
        let mut m = Message::new(label);
        m.args = [first, n, at, 0];
        win().calls += 1;
        match blk(&mut m) {
            Err(E_BADHANDLE) => lend()?,
            r => return r,
        }
    }
    Err(E_BADHANDLE)
}

/// Make sure block `b` is in the window; returns where its bytes are.
fn window_block(b: u64) -> Result<*mut u8, u64> {
    let w = win();
    if w.h == 0 {
        lend()?;
    }
    if !(w.start <= b && b < w.start + w.valid) {
        if b >= w.blocks {
            return Err(E_INVAL);
        }
        w.valid = 0;
        let n = WINDOW.min(w.blocks - b);
        block_call(DISK_PART_READ_BLOCKS, b, n, 0)?;
        (w.start, w.valid) = (b, n);
    }
    Ok((w.va + (b - w.start) * DISK_BLOCK as u64) as *mut u8)
}

impl Disk for Blk {
    fn pieces(&mut self) -> u64 {
        let pieces = dev_info().map_or(0, |i| i.0); // mount refuses a device this small
        win().blocks = pieces / PER_BLOCK;
        win().valid = 0;
        pieces
    }
    fn read(&mut self, piece: u64, buf: &mut [u8; PIECE]) -> Result<(), u64> {
        if on_disk() {
            let at = window_block(piece / PER_BLOCK)?;
            let off = (piece % PER_BLOCK) as usize * PIECE;
            unsafe { core::ptr::copy_nonoverlapping(at.add(off), buf.as_mut_ptr(), PIECE) };
            return Ok(());
        }
        let mut m = Message::new(labels().1);
        m.args[0] = piece;
        blk(&mut m)?;
        if m.len != PIECE as u64 {
            return Err(E_INVAL);
        }
        buf.copy_from_slice(&m.data[..PIECE]);
        Ok(())
    }
    fn write(&mut self, piece: u64, buf: &[u8; PIECE]) -> Result<(), u64> {
        if on_disk() {
            let b = piece / PER_BLOCK;
            let at = window_block(b)?;
            let off = (piece % PER_BLOCK) as usize * PIECE;
            unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), at.add(off), PIECE) };
            let r = block_call(DISK_PART_WRITE_BLOCKS, b, 1, b - win().start);
            if r.is_err() {
                win().valid = 0; // what the block holds now is anyone's guess
            }
            return r;
        }
        let mut m = Message::new(labels().2);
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
    /// Times the device's server restarted (a disk: nothing to write back).
    restarts: u64,
    /// The device keeps its contents across its server's restarts.
    persistent: bool,
    /// The kiln partition's number, on a disk.
    part: u64,
    /// Why the last mount failed, so it is said once, not on every request.
    failed: u64,
}

fn main() {
    console::set_output(H_FS_CONSOLE);
    let mut ti = TaskInfo::default();
    task_info(TASK_SELF, &mut ti);
    ON_DISK.store(ti.name.starts_with(b"diskfs"), Relaxed);
    let pages = core::mem::size_of::<Volume>().div_ceil(4096) as u64;
    let va = mem_alloc(pages);
    if is_err(va) {
        println!("{}: no memory for the volume ({})", me(), err_name(va));
        loop {
            sleep(TIMEOUT_NEVER);
        }
    }
    // All zeroes is an empty Volume, and mem_alloc's pages are zeroed.
    let vol = unsafe { &mut *(va as *mut Volume) };
    let mut fs = Fs { vol, mounted: false, epoch: 0, mount_us: 0, rewrites: 0, restarts: 0, persistent: false, part: 0, failed: 0 };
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
        let r = dev_info().and_then(|(_, flags, part)| {
            self.persistent = flags & BLK_PERSISTENT != 0;
            self.part = part;
            self.vol.mount(&mut Blk)
        });
        if let Err(e) = r {
            if e != self.failed {
                self.failed = e;
                match (on_disk(), e) {
                    (true, E_NOENT) => println!("diskfs: the disk has no kiln data partition: nothing to mount"),
                    (true, E_UNSUPPORTED) => println!("diskfs: no disk: nothing to mount"),
                    (true, _) => println!("diskfs: can't mount the kiln partition: {}", err_name(e)),
                    (false, _) => println!("fs: can't mount the ramdisk: {}", err_name(e)),
                }
            }
            return;
        }
        self.mount_us = (now_ns() - t0) / 1000;
        self.mounted = true;
        self.failed = 0;
        let i = self.vol.info();
        let mut place = Line::new();
        let _ = if on_disk() {
            core::fmt::Write::write_fmt(&mut place, format_args!("the disk's kiln partition (p{})", self.part))
        } else {
            core::fmt::Write::write_str(&mut place, "the ramdisk")
        };
        let place = core::str::from_utf8(place.bytes()).unwrap_or("?");
        if i.formatted {
            println!("{}: made a new volume on {} ({} KiB)", me(), place, i.pieces * PIECE as u64 / 1024);
        } else {
            println!(
                "{}: mounted{}{}: replayed {} records in {} us: {} file{}, {} director{}, {} bytes{}",
                me(),
                if on_disk() { " " } else { "" },
                if on_disk() { place } else { "" },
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
    /// (A disk hasn't: nothing to do.)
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
        self.restarts += 1;
        if self.persistent {
            return;
        }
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
                if !info_line(&mut w, &i, m.args[0], self.mount_us, self.rewrites, self.restarts, self.part) {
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
fn info_line(w: &mut Line, i: &Info, n: u64, mount_us: u64, rewrites: u64, restarts: u64, part: u64) -> bool {
    use core::fmt::Write;
    let _ = match n {
        0 if on_disk() => write!(
            w,
            "volume:   disk, kiln partition p{}: {} KiB in {}-byte pieces; epoch {}",
            part,
            i.pieces * PIECE as u64 / 1024,
            PIECE,
            i.seq
        ),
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
        4 if on_disk() => write!(
            w,
            "since:    {} compactions, {} disk driver restarts (nothing lost); {} block calls, buffer lent {} times",
            i.compactions,
            restarts,
            win().calls,
            win().lends
        ),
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
