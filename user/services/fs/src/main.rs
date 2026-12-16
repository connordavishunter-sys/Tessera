//! The fs server: the kiln file system (`storage::fs`), served over `proto::fs::PROTOCOL`,
//! with its log on the ramdisk (`proto::block::PROTOCOL`). The same program runs a
//! second time as `diskfs`, with its log on a disk's kiln data partition
//! (a disk driver's `proto::disk::PROTOCOL` PART labels), where it survives a
//! reboot. The disk fs has two drivers to ask, the virtio block driver and
//! the NVMe driver, and mounts the kiln partition of the first one whose
//! disk has one.
//!
//! Handles are capabilities: each names one file or directory by its
//! badge, the node's inode number. Opening a path mints a new handle for
//! what it names, read-only (OPEN) or writable (OPEN_RW, which needs the
//! write right on the handle it goes through, so read-only stays
//! read-only all the way down). Paths can't go up (`..`), so a directory
//! handle reaches only its own subtree. Inode numbers are never reused,
//! so handles survive this server's restarts: the new instance mounts the
//! volume again and every badge means what it meant.
//!
//! The ramdisk's storage is memory objects this server maps (`proto::block::STORAGE`)
//! and uses directly. If the ramdisk restarts (its endpoint's epoch
//! changes), this server still holds the storage, and gives it to the new
//! ramdisk (`proto::block::ADOPT`): nothing is lost. On a disk, blocks move through a
//! buffer lent to the driver; a disk keeps its contents when its driver
//! restarts (it says so, `proto::block::PERSISTENT`), and a write the driver died
//! doing is replayed to the new one by the kernel.
#![no_std]
#![no_main]

use storage::fs::{self, BLOCK, Block, Disk, Info, Volume, KIND_DIR, KIND_FILE, PIECE};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use ulib::*;

ulib::entry!(main);

/// Whether this is the disk fs (task `diskfs`) rather than the ramdisk's.
static ON_DISK: AtomicBool = AtomicBool::new(false);

fn on_disk() -> bool {
    ON_DISK.load(Relaxed)
}

/// The disk fs's drivers, the one it prefers first: each handle's name,
/// and what its disk is called.
const DISKS: [(&str, &str); 2] = [("vblk", "virtio disk"), ("nvme", "NVMe disk")];
/// The handles to `DISKS`, and the fs server's to the ramdisk (`block`),
/// found when it starts.
static DISK_HANDLES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static RAMDISK: AtomicU64 = AtomicU64::new(0);
/// Which of `DISKS` the device is.
static DISK: AtomicU64 = AtomicU64::new(1);

/// The device's handle.
fn dev_handle() -> u64 {
    if on_disk() { DISK_HANDLES[DISK.load(Relaxed) as usize].load(Relaxed) } else { RAMDISK.load(Relaxed) }
}

fn disk_name() -> &'static str {
    DISKS[DISK.load(Relaxed) as usize].1
}

/// How I sign what I print.
fn me() -> &'static str {
    if on_disk() { "diskfs" } else { "fs" }
}

/// The device's INFO: size in bytes, flags, and the partition number on a
/// disk.
fn dev_info() -> Result<(u64, u64, u64), u64> {
    let (info, part) = if on_disk() {
        let p = proto::disk::part_info(dev_handle()).map_err(|e| e.code)?;
        (p.info, p.partition)
    } else {
        (proto::block::info(dev_handle()).map_err(|e| e.code)?, 0)
    };
    if info.piece_size != PIECE as u64 {
        return Err(E_INVAL);
    }
    Ok((info.pieces * PIECE as u64, info.flags, part))
}

/// Blocks in the window.
const WINDOW: u64 = 16;
/// The ramdisk's storage objects, at most (kiln.kconfig's RAMDISK_MIB is 2 to
/// 16: with the mappings for lent buffers, that stays within MEM_MAPS).
const RAM_OBJECTS: usize = 16;
const RAM_OBJECT: u64 = proto::block::OBJECT_PAGES * 4096;

/// The device, through `dev_handle()`.
///
/// The ramdisk: its storage objects, mapped.
///
/// A disk: a buffer lent to its driver (`proto::disk::PART_BUF`), a window
/// onto `valid` consecutive blocks of the partition from `start`, as they
/// are on the disk. Reads fill it `WINDOW` blocks at a time (mounting reads
/// the log in order); a write of up to `WINDOW` blocks goes through it in
/// one call, and leaves it holding them.
struct Dev {
    ram_h: [u64; RAM_OBJECTS],
    ram_va: [u64; RAM_OBJECTS],
    ram_n: usize,
    h: u64,
    va: u64,
    start: u64,
    valid: u64,
    /// The device's size in blocks.
    blocks: u64,
    /// Block calls, and times the buffer was lent again (a new driver).
    calls: u64,
    lends: u64,
}

struct DevCell(core::cell::UnsafeCell<Dev>);
unsafe impl Sync for DevCell {}
static DEV: DevCell = DevCell(core::cell::UnsafeCell::new(Dev {
    ram_h: [0; RAM_OBJECTS],
    ram_va: [0; RAM_OBJECTS],
    ram_n: 0,
    h: 0,
    va: 0,
    start: 0,
    valid: 0,
    blocks: 0,
    calls: 0,
    lends: 0,
}));

fn dev() -> &'static mut Dev {
    unsafe { &mut *DEV.0.get() }
}

/// Map the ramdisk's storage (once: then it is mine as much as its).
fn ram_storage() -> Result<(), u64> {
    let d = dev();
    if d.ram_n != 0 {
        return Ok(());
    }
    let mut i = 0;
    loop {
        let (objects, n) = proto::block::storage(dev_handle(), i as u64).map_err(|e| e.code)?;
        let total = (n as usize).min(RAM_OBJECTS);
        for (k, &h) in objects.iter().enumerate() {
            if h == 0 {
                continue;
            }
            let o = i * 2 + k;
            let va = if o < total { mem_map(h) } else { E_INVAL };
            if is_err(va) {
                handle_close(h);
                return Err(va);
            }
            (d.ram_h[o], d.ram_va[o]) = (h, va);
        }
        i += 1;
        if i * 2 >= total {
            d.ram_n = total;
            return Ok(());
        }
    }
}

/// Give a restarted ramdisk the storage back.
fn ram_adopt() -> Result<(), u64> {
    let d = dev();
    for i in 0..d.ram_n.div_ceil(2) {
        let objects = [d.ram_h[i * 2], if i * 2 + 1 < d.ram_n { d.ram_h[i * 2 + 1] } else { 0 }];
        proto::block::adopt(dev_handle(), i as u64, objects).map_err(|e| e.code)?;
    }
    Ok(())
}

/// Lend the driver my buffer (making it the first time).
fn lend() -> Result<(), u64> {
    let w = dev();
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
    if proto::disk::part_buf(dev_handle(), w.h).map_err(|e| e.code)? < WINDOW {
        return Err(E_INVAL);
    }
    w.lends += 1;
    Ok(())
}

/// A block call for `n` blocks from `first`, at block `at` of the window.
/// A driver that has restarted has no buffer: lend it again and retry.
fn block_call(write: bool, first: u64, n: u64, at: u64) -> Result<(), u64> {
    if dev().h == 0 {
        lend()?;
    }
    for _ in 0..2 {
        dev().calls += 1;
        let r = if write {
            proto::disk::part_write_blocks(dev_handle(), first, n, at)
        } else {
            proto::disk::part_read_blocks(dev_handle(), first, n, at)
        };
        match r.map_err(|e| e.code) {
            Err(E_BADHANDLE) => lend()?,
            r => return r,
        }
    }
    Err(E_BADHANDLE)
}

impl Dev {
    fn window(&self, i: u64) -> *mut u8 {
        (self.va + i * BLOCK as u64) as *mut u8
    }

    fn ram(&self, b: u64) -> *mut u8 {
        let at = b * BLOCK as u64;
        (self.ram_va[(at / RAM_OBJECT) as usize] + at % RAM_OBJECT) as *mut u8
    }
}

/// The device as the volume sees it.
struct Blk;

impl Disk for Blk {
    fn blocks(&mut self) -> u64 {
        let d = dev();
        d.valid = 0;
        d.blocks = 0;
        if !on_disk() && ram_storage().is_err() {
            return 0;
        }
        let bytes = dev_info().map_or(0, |i| i.0); // mount refuses a device this small
        d.blocks = if on_disk() { bytes / BLOCK as u64 } else { (bytes / BLOCK as u64).min(d.ram_n as u64 * proto::block::OBJECT_PAGES) };
        d.blocks
    }

    fn read(&mut self, b: u64, out: &mut Block) -> Result<(), u64> {
        let d = dev();
        if b >= d.blocks {
            return Err(E_INVAL);
        }
        if !on_disk() {
            unsafe { core::ptr::copy_nonoverlapping(d.ram(b), out.as_mut_ptr(), BLOCK) };
            return Ok(());
        }
        if !(d.start <= b && b < d.start + d.valid) {
            d.valid = 0;
            let n = WINDOW.min(d.blocks - b);
            block_call(false, b, n, 0)?;
            (d.start, d.valid) = (b, n);
        }
        unsafe { core::ptr::copy_nonoverlapping(d.window(b - d.start), out.as_mut_ptr(), BLOCK) };
        Ok(())
    }

    fn write(&mut self, first: u64, data: &[Block]) -> Result<(), u64> {
        let d = dev();
        let n = data.len() as u64;
        if first + n > d.blocks {
            return Err(E_INVAL);
        }
        if !on_disk() {
            for (i, blk) in data.iter().enumerate() {
                unsafe { core::ptr::copy_nonoverlapping(blk.as_ptr(), d.ram(first + i as u64), BLOCK) };
            }
            return Ok(());
        }
        for part in 0..n.div_ceil(WINDOW) {
            let (at, k) = (part * WINDOW, WINDOW.min(n - part * WINDOW));
            d.valid = 0; // until the write is done, what it holds is anyone's guess
            for i in 0..k {
                unsafe { core::ptr::copy_nonoverlapping(data[(at + i) as usize].as_ptr(), d.window(i), BLOCK) };
            }
            block_call(true, first + at, k, 0)?;
            (d.start, d.valid) = (first + at, k);
        }
        Ok(())
    }
}

/// The ramdisk's epoch: how many times it has restarted.
fn blk_epoch() -> u64 {
    let mut hi = HandleInfo::default();
    handle_info(dev_handle(), &mut hi);
    hi.epoch
}

struct Fs {
    vol: &'static mut Volume,
    mounted: bool,
    epoch: u64,
    mount_us: u64,
    /// Times the ramdisk restarted and took its storage back from me.
    adopted: u64,
    /// Times the device's server restarted.
    restarts: u64,
    /// The device keeps its contents across its server's restarts.
    persistent: bool,
    /// The kiln partition's number, on a disk.
    part: u64,
    /// Why the last mount failed, so it is said once, not on every request.
    failed: u64,
}

fn main() {
    let mut ti = TaskInfo::default();
    task_info(TASK_SELF, &mut ti);
    ON_DISK.store(ti.name.starts_with(b"diskfs"), Relaxed);
    RAMDISK.store(handle("block"), Relaxed);
    for (h, (name, _)) in DISK_HANDLES.iter().zip(DISKS) {
        h.store(handle(name), Relaxed);
    }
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
    let mut fs = Fs { vol, mounted: false, epoch: 0, mount_us: 0, adopted: 0, restarts: 0, persistent: false, part: 0, failed: 0 };
    fs.mount();
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        // Only READ_MEM and WRITE_MEM take a handle, for the call.
        let got = m.handles;
        m.handles = [0, 0];
        fs.check_disk();
        // Only what may change a node needs the time: `sysinfo` is not cheap
        // (it counts every task's page tables), and reads are most calls.
        use proto::fs::{APPEND, OPEN_RW, RENAME, TRUNCATE, UNLINK, WRITE, WRITE_MEM};
        if [APPEND, WRITE, TRUNCATE, OPEN_RW, UNLINK, RENAME, WRITE_MEM].contains(&m.label) {
            fs.vol.set_time(wall_ns());
        }
        let minted = fs.serve(&mut m, got[0] as u64);
        for h in got.into_iter().filter(|&h| h != 0) {
            handle_close(h as u64);
        }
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
        let t0 = now_ns();
        let r = self.pick().and_then(|(_, flags, part)| {
            self.persistent = flags & proto::block::PERSISTENT != 0;
            self.part = part;
            self.vol.mount(&mut Blk)
        });
        if let Err(e) = r {
            if e != self.failed {
                self.failed = e;
                match (on_disk(), e) {
                    (true, E_NOENT) => println!("diskfs: no disk has a kiln data partition: nothing to mount"),
                    (true, E_UNSUPPORTED) => println!("diskfs: no disk: nothing to mount"),
                    (true, _) => println!("diskfs: can't mount the {}'s kiln partition: {}", disk_name(), err_name(e)),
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
            core::fmt::Write::write_fmt(&mut place, format_args!("the {}'s kiln partition (p{})", disk_name(), self.part))
        } else {
            core::fmt::Write::write_str(&mut place, "the ramdisk")
        };
        let place = core::str::from_utf8(place.bytes()).unwrap_or("?");
        if i.formatted {
            println!("{}: made a new volume on {} ({} KiB)", me(), place, i.blocks * BLOCK as u64 / 1024);
        } else {
            println!(
                "{}: mounted{}{}: replayed {} chunks in {} us: {} file{}, {} director{}, {} bytes{}",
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

    /// The device to mount, and its INFO. The fs server has one; the disk
    /// fs takes the first of its drivers whose disk has a kiln partition.
    /// If none has, the error that says most: a disk without one (E_NOENT)
    /// before no disk (E_UNSUPPORTED), or a driver that isn't there (E_DEAD).
    fn pick(&mut self) -> Result<(u64, u64, u64), u64> {
        if !on_disk() {
            self.epoch = blk_epoch();
            return dev_info();
        }
        let mut why = E_UNSUPPORTED;
        for i in 0..DISKS.len() {
            DISK.store(i as u64, Relaxed);
            self.epoch = blk_epoch();
            match dev_info() {
                Ok(info) => return Ok(info),
                Err(E_DEAD | E_UNSUPPORTED) => {}
                Err(e) if why == E_UNSUPPORTED => why = e,
                Err(_) => {}
            }
        }
        DISK.store(0, Relaxed);
        Err(why)
    }

    /// If the ramdisk restarted, give it back its storage, which I hold.
    /// (A disk keeps its own: nothing to do.)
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
        match ram_adopt() {
            Ok(()) => {
                self.adopted += 1;
                println!("fs: the ramdisk restarted; gave it back its storage ({} KiB, nothing lost)", dev().blocks * BLOCK as u64 / 1024);
            }
            // I still have it all; only what glaze reads is stale.
            Err(e) => println!("fs: the ramdisk restarted; giving it back its storage failed: {}", err_name(e)),
        }
    }

    /// Answer `m` in place (label 0 or an error). Returns a handle to pass
    /// back with the reply, or 0.
    fn serve(&mut self, m: &mut Message, mem: u64) -> u64 {
        let label = m.label;
        let mut minted = 0;
        let r = if !self.mounted {
            Err(E_DEAD)
        } else if m.badge > u32::MAX as u64 {
            Err(E_INVAL)
        } else {
            self.op(label, m.badge as u32, m, mem, &mut minted)
        };
        if label != proto::fs::READ && label != proto::fs::LIST && label != proto::fs::INFO {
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

    fn op(&mut self, label: u64, ino: u32, m: &mut Message, mem: u64, minted: &mut u64) -> Result<(), u64> {
        let vol = &mut *self.vol;
        let mut d = Blk;
        match label {
            proto::fs::APPEND => vol.append(&mut d, ino, m.bytes()),
            proto::fs::WRITE => vol.write(&mut d, ino, m.args[0], m.bytes()),
            proto::fs::TRUNCATE => vol.truncate(&mut d, ino, m.args[0]),
            proto::fs::READ => {
                let want = match m.args[1] {
                    0 => MSG_DATA,
                    n => (n as usize).min(MSG_DATA),
                };
                let n = vol.read(&mut d, ino, m.args[0], &mut m.data[..want])?;
                m.len = n as u64;
                Ok(())
            }
            proto::fs::STAT => {
                let st = vol.stat(ino)?;
                proto::fs::put_stat(m, &st);
                Ok(())
            }
            proto::fs::LIST => {
                let (name, st) = vol.entry(ino, m.args[0])?;
                let mut buf = [0u8; fs::NAME_MAX];
                buf[..name.len()].copy_from_slice(name);
                let n = name.len();
                proto::fs::put_stat(m, &st);
                m.set_bytes(&buf[..n]);
                Ok(())
            }
            proto::fs::OPEN | proto::fs::OPEN_RW => {
                let rw = label == proto::fs::OPEN_RW;
                let flags = if rw { m.args[0] } else { 0 };
                let target = open(vol, &mut d, ino, m.bytes(), flags)?;
                let st = vol.stat(target)?;
                if rw && flags & proto::fs::TRUNC != 0 && st.kind == KIND_FILE && st.size != 0 {
                    vol.truncate(&mut d, target, 0)?;
                }
                let rights = R_CALL | R_GRANT | if rw { proto::fs::R_WRITE } else { 0 };
                let h = handle_mint(service(), rights, target as u64);
                if is_err(h) {
                    return Err(h);
                }
                *minted = h;
                let st = vol.stat(target)?;
                proto::fs::put_stat(m, &st);
                Ok(())
            }
            proto::fs::UNLINK => {
                if m.len == 0 {
                    return Err(E_INVAL); // not the node the handle names
                }
                let target = vol.walk(ino, m.bytes())?;
                vol.unlink(&mut d, target)
            }
            proto::fs::RENAME => {
                let b = m.bytes();
                let i = b.iter().position(|&c| c == 0).ok_or(E_INVAL)?;
                let (from, to) = (&b[..i], &b[i + 1..]);
                if from.is_empty() || to.is_empty() {
                    return Err(E_INVAL); // not the node the handle names
                }
                let node = vol.walk(ino, from)?;
                let (dir, name) = match to.iter().rposition(|&c| c == b'/') {
                    Some(i) => (vol.walk(ino, &to[..i])?, &to[i + 1..]),
                    None => (ino, to),
                };
                if vol.stat(dir)?.kind != KIND_DIR {
                    return Err(E_NOENT); // as walk: a file has no entries
                }
                vol.rename(&mut d, node, dir, name)
            }
            proto::fs::INFO => {
                vol.stat(ino)?; // any live handle may ask
                let mut w = Line::new();
                let i = vol.info();
                if !info_line(&mut w, &i, m.args[0], self.mount_us, self.adopted, self.restarts, self.part) {
                    return Err(E_NOENT);
                }
                m.set_bytes(w.bytes());
                Ok(())
            }
            proto::fs::COMPACT => {
                let cleaned = vol.compact(&mut d)?;
                let i = vol.info();
                proto::fs::Compacted { cleaned, free: i.free_segs, total: i.segs }.put(m);
                Ok(())
            }
            proto::fs::READ_MEM | proto::fs::WRITE_MEM => {
                let write = label == proto::fs::WRITE_MEM;
                let [off, len, at, _] = m.args;
                let mut hi = HandleInfo::default();
                if mem == 0 || handle_info(mem, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
                    return Err(E_BADHANDLE);
                }
                if !write && hi.rights & R_MEM_WRITE == 0 {
                    return Err(E_PERM);
                }
                let end = at.checked_add(len).ok_or(E_INVAL)?;
                if end > hi.badge * 4096 {
                    return Err(E_INVAL);
                }
                let va = mem_map(mem);
                if is_err(va) {
                    return Err(va);
                }
                let buf = unsafe { core::slice::from_raw_parts_mut((va + at) as *mut u8, len as usize) };
                let r = if write { vol.write(&mut d, ino, off, buf).map(|_| len) } else { vol.read(&mut d, ino, off, buf).map(|n| n as u64) };
                mem_unmap(va);
                m.args[0] = r?;
                Ok(())
            }
            proto::fs::CRASH => {
                unsafe { core::ptr::read_volatile(0x10 as *const u8) }; // page 0 is never mapped
                Ok(())
            }
            _ => Err(E_INVAL), // the kernel lets nothing else through
        }
    }
}

/// The node `path` names below `dir`, made first if `flags` has proto::fs::CREATE
/// (a directory with proto::fs::DIR). Something already there must be of the kind
/// asked for.
fn open(vol: &mut Volume, d: &mut Blk, dir: u32, path: &[u8], flags: u64) -> Result<u32, u64> {
    if flags & proto::fs::CREATE == 0 || path.is_empty() {
        return vol.walk(dir, path);
    }
    let kind = if flags & proto::fs::DIR != 0 { KIND_DIR } else { KIND_FILE };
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

/// The time now, in ns since 1970, for the nodes' times: the CMOS clock
/// the kernel read at boot, counted on with the uptime (as the time
/// service starts; a time set there later isn't seen here). With no clock,
/// the uptime, as if the machine booted in 1970.
fn wall_ns() -> u64 {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    if si.rtc_ns == 0 {
        return si.uptime_ns;
    }
    (si.rtc_secs.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(si.uptime_ns.saturating_sub(si.rtc_ns))
}

fn plural(n: u64, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn stop_text(i: &Info) -> &'static str {
    match i.stop {
        fs::STOP_TORN => "; left a torn chunk behind at the end",
        fs::STOP_BAD => "; left a bad chunk behind (the log stops there)",
        _ => "",
    }
}

/// Line `n` of the volume report.
fn info_line(w: &mut Line, i: &Info, n: u64, mount_us: u64, adopted: u64, restarts: u64, part: u64) -> bool {
    use core::fmt::Write;
    let kib = i.blocks * BLOCK as u64 / 1024;
    let _ = match n {
        0 if on_disk() => write!(
            w,
            "volume:   {}, kiln partition p{}: {} KiB used of {} KiB, {}-byte blocks; {} segments, {} free",
            disk_name(),
            part,
            kib,
            dev().blocks * BLOCK as u64 / 1024,
            BLOCK,
            i.segs,
            i.free_segs
        ),
        0 => write!(w, "volume:   ramdisk, {} KiB, {}-byte blocks; {} segments, {} free", kib, BLOCK, i.segs, i.free_segs),
        1 => write!(
            w,
            "log:      head at block {}, chunk {}; checkpoint {}, {} chunks since; {} blocks live ({}%)",
            i.head,
            i.seq,
            i.checkpoint,
            i.since_checkpoint,
            i.live,
            i.live * 100 / (i.segs * fs::SEG_BLOCKS).max(1)
        ),
        2 => write!(
            w,
            "contents: {} file{} ({} bytes), {} director{}; {} of {} nodes; next inode {}",
            i.files,
            plural(i.files, "", "s"),
            i.bytes,
            i.dirs,
            plural(i.dirs, "y", "ies"),
            i.nodes,
            fs::MAX_NODES,
            i.next_ino
        ),
        3 if i.formatted => write!(w, "mount:    made a new volume"),
        3 => write!(w, "mount:    replayed {} chunks in {} us{}", i.replayed, mount_us, stop_text(i)),
        4 if on_disk() => write!(
            w,
            "since:    {} chunks, {} checkpoints, {} segments cleaned; {} disk driver restarts (nothing lost); {} block calls, buffer lent {} times",
            i.chunks,
            i.checkpoints,
            i.cleaned,
            restarts,
            dev().calls,
            dev().lends
        ),
        4 => write!(
            w,
            "since:    {} chunks, {} checkpoints, {} segments cleaned; {} ramdisk restarts (nothing lost)",
            i.chunks,
            i.checkpoints,
            i.cleaned,
            adopted
        ),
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
