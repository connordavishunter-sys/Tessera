//! Files: the fs server, through handles. My root directory handle is `fs`;
//! the current directory is another directory handle (or `fs` itself).
//! /disk is the disk fs's root, `diskfs`: a second volume, a second server.

use crate::*;

/// The current directory's handle, and whether `cd` opened it (and so
/// closes it when it moves on) or it is one I hold anyway.
/// 0 until `cd` first moves: the root directory (`fs`).
pub(crate) static CWD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub(crate) static CWD_OPENED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Its path, for `pwd` (the fs server keeps none: a handle is all there is).
pub(crate) static mut CWD_PATH: ([u8; 128], usize) = ([0; 128], 0);

pub(crate) fn cwd() -> u64 {
    match CWD.load(core::sync::atomic::Ordering::Relaxed) {
        0 => handle("fs"),
        h => h,
    }
}

/// Which handle a path starts from, and the rest of it: `/disk/x` from the
/// disk volume's root, `/x` from the root, `x` from the current directory.
/// Trailing slashes are dropped.
pub(crate) fn resolve(path: &str) -> (u64, &str) {
    match path.strip_prefix('/') {
        Some(rest) => {
            let rest = rest.trim_matches('/');
            match rest.strip_prefix("disk") {
                Some(r) if r.is_empty() || r.starts_with('/') => (handle("diskfs"), r.trim_start_matches('/')),
                _ => (handle("fs"), rest),
            }
        }
        None => (cwd(), path.trim_end_matches('/')),
    }
}

/// Open `path`: a new handle in my table (close it when done), and what
/// it is.
pub(crate) fn open(path: &str, rw: bool, flags: u64) -> proto::Result<(u64, Stat)> {
    let (h, rest) = resolve(path);
    if rw { proto::fs::open_rw(h, rest, flags) } else { proto::fs::open(h, rest) }
}

pub(crate) fn fs_err(cmd: &str, path: &str, e: proto::Error) {
    println!("{}: {}: {}", cmd, path, e.name());
}

pub(crate) fn cat_file(path: &str) {
    let (h, st) = match open(path, false, 0) {
        Ok(x) => x,
        Err(e) => return fs_err("cat", path, e),
    };
    if st.kind != abi::fs::KIND_FILE {
        handle_close(h);
        return fs_err("cat", path, proto::Error::new(E_INVAL));
    }
    let mut off = 0;
    let mut last = b'\n';
    let mut buf = [0u8; MSG_DATA];
    loop {
        match proto::fs::read(h, off, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                last = buf[n - 1];
                // Through my output, so `cat f | upper` and `cat a > b` work.
                let r = console::write_to(console::output(), &buf[..n]);
                if is_err(r) {
                    break; // the pipeline or file reports it
                }
                off += n as u64;
            }
            Err(e) => {
                fs_err("cat", path, e);
                break;
            }
        }
    }
    if last != b'\n' && console::output() == console::handle() {
        println!(); // keep the prompt on a line of its own
    }
    handle_close(h);
}

/// A node's time (`Stat::mtime`, ns since 1970) as `2026-12-16 11:43:53`
/// (UTC), or `-` if it isn't known.
pub(crate) struct When(pub u64);

impl core::fmt::Display for When {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        if self.0 == 0 {
            return f.pad("-");
        }
        let c = calendar::Civil::from_secs((self.0 / 1_000_000_000) as i64);
        let mut b = [0u8; 24];
        let mut w = Buf { b: &mut b, n: 0 };
        let _ = core::fmt::Write::write_fmt(
            &mut w,
            format_args!("{}-{:02}-{:02} {:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second),
        );
        let n = w.n;
        f.pad(core::str::from_utf8(&b[..n]).unwrap_or("?"))
    }
}

/// One line of `ls`: the size (or `dir`), with `long` the time, and the
/// name.
fn ls_line(st: &Stat, name: &str, long: bool) {
    let dir = st.kind == abi::fs::KIND_DIR;
    if dir {
        print!("{:>8}  ", "dir");
    } else {
        print!("{:>8}  ", st.size);
    }
    if long {
        print!("{:<19}  ", When(st.mtime));
    }
    println!("{}{}", name, if dir { "/" } else { "" });
}

/// `ls [-l] [path]`: a directory's entries (or a file), with `long` when
/// each last changed.
pub(crate) fn ls(path: &str, long: bool) {
    let (h, opened) = if path.is_empty() {
        (cwd(), false)
    } else {
        match open(path, false, 0) {
            Ok((h, st)) if st.kind == abi::fs::KIND_DIR => (h, true),
            Ok((h, st)) => {
                ls_line(&st, path, long);
                handle_close(h);
                return;
            }
            Err(e) => return fs_err("ls", path, e),
        }
    };
    for i in 0.. {
        match proto::fs::list(h, i) {
            Ok((st, name)) => ls_line(&st, name.as_str(), long),
            Err(e) if e.code == E_NOENT => break,
            Err(e) => {
                fs_err("ls", path, e);
                break;
            }
        }
    }
    if opened {
        handle_close(h);
    }
}

pub(crate) fn stat(path: &str) {
    let (h, rest) = resolve(path);
    match proto::fs::open(h, rest) {
        Ok((f, st)) => {
            handle_close(f);
            let dir = st.kind == abi::fs::KIND_DIR;
            let (kind, unit) = if dir { ("directory", "entries") } else { ("file", "bytes") };
            println!("{}: {}, {} {}, inode {}, changed {}", if path.is_empty() { "." } else { path }, kind, st.size, unit, st.ino, When(st.mtime));
        }
        Err(e) => fs_err("stat", path, e),
    }
}

/// `cp from to`: read one file, write another (made, or emptied first),
/// 256 KiB at a time through a memory object; either may be on either
/// volume.
pub(crate) fn cp(from: &str, to: &str) {
    let bulk = match Bulk::new() {
        Ok(b) => b,
        Err(e) => return println!("cp: no buffer: {}", err_name(e)),
    };
    let (src, st) = match open(from, false, 0) {
        Ok(x) => x,
        Err(e) => return fs_err("cp", from, e),
    };
    if st.kind != abi::fs::KIND_FILE {
        handle_close(src);
        return fs_err("cp", from, proto::Error::new(E_INVAL));
    }
    let (dst, _) = match open(to, true, proto::fs::CREATE | proto::fs::TRUNC) {
        Ok(x) => x,
        Err(e) => {
            handle_close(src);
            return fs_err("cp", to, e);
        }
    };
    let mut off = 0;
    let r = loop {
        let n = match proto::fs::read_mem(src, off, BULK, bulk.h, 0) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err((from, e)),
        };
        if let Err(e) = proto::fs::write_mem(dst, off, n, bulk.h, 0) {
            break Err((to, e));
        }
        off += n;
    };
    handle_close(src);
    handle_close(dst);
    match r {
        Ok(()) => println!("cp: {} bytes", off),
        Err((path, e)) => fs_err("cp", path, e),
    }
}

pub(crate) fn mkdir(path: &str) {
    match open(path, true, proto::fs::CREATE | proto::fs::DIR) {
        Ok((h, _)) => {
            handle_close(h);
        }
        Err(e) => fs_err("mkdir", path, e),
    }
}

pub(crate) fn rm(path: &str) {
    let (h, rest) = resolve(path);
    if let Err(e) = proto::fs::unlink(h, rest) {
        fs_err("rm", path, e);
    }
}

/// `path` from the root: as it is if it starts with `/`, else after the
/// current directory's path (if that is one: not after `cd +slot`).
fn absolute<'a>(path: &'a str, buf: &'a mut [u8; 256]) -> Option<&'a str> {
    if path.starts_with('/') {
        return Some(path);
    }
    let cwd = cwd_path();
    if !cwd.is_empty() && !cwd.starts_with('/') {
        return None;
    }
    let mut w = Buf { b: buf, n: 0 };
    core::fmt::Write::write_fmt(&mut w, format_args!("{}/{}", cwd, path)).ok()?;
    let n = w.n;
    core::str::from_utf8(&buf[..n]).ok()
}

/// `mv from to`: rename or move a file or directory, in one step, on the
/// volume both are on (a file at `to` is replaced).
pub(crate) fn mv(from: &str, to: &str) {
    let (fh, f) = resolve(from);
    let (th, t) = resolve(to);
    let r = if fh == th {
        proto::fs::rename(fh, f, t)
    } else {
        // One relative and one from the root: both from the root.
        let (mut a, mut b) = ([0u8; 256], [0u8; 256]);
        match (absolute(from, &mut a), absolute(to, &mut b)) {
            (Some(af), Some(at)) => {
                let ((fh, f), (th, t)) = (resolve(af), resolve(at));
                if fh != th {
                    return println!("mv: {} and {} are on different volumes (cp, then rm)", from, to);
                }
                proto::fs::rename(fh, f, t)
            }
            _ => Err(proto::Error::new(E_INVAL)),
        }
    };
    if let Err(e) = r {
        fs_err("mv", from, e);
    }
}

pub(crate) fn set_cwd(h: u64, opened: bool, path: &[u8]) {
    use core::sync::atomic::Ordering::Relaxed;
    let old = CWD.swap(h, Relaxed);
    if CWD_OPENED.swap(opened, Relaxed) && old != h {
        handle_close(old);
    }
    // Only this task's one thread touches it.
    let p = unsafe { &mut *core::ptr::addr_of_mut!(CWD_PATH) };
    let n = path.len().min(p.0.len());
    p.0[..n].copy_from_slice(&path[..n]);
    p.1 = n;
}

pub(crate) fn cwd_path() -> &'static str {
    let p = unsafe { &*core::ptr::addr_of!(CWD_PATH) };
    core::str::from_utf8(&p.0[..p.1]).unwrap_or("?")
}

/// `cd path`: open the directory and make that handle the current one (a
/// writable handle if my current one can write, else read-only). `cd /`
/// goes back to the root; `cd +slot` uses a handle I already hold.
pub(crate) fn cd(path: &str) {
    if path == "/" {
        return set_cwd(handle("fs"), false, b"");
    }
    if let Some(slot) = path.strip_prefix('+').and_then(slot_arg) {
        return match proto::fs::stat(slot) {
            Ok(st) if st.kind == abi::fs::KIND_DIR => {
                let mut label = [0u8; 16];
                let mut w = Buf { b: &mut label, n: 0 };
                let _ = core::fmt::Write::write_fmt(&mut w, format_args!("<slot {}>", slot));
                let n = w.n;
                set_cwd(slot, false, &label[..n]);
            }
            Ok(_) => fs_err("cd", path, proto::Error::new(E_INVAL)),
            Err(e) => fs_err("cd", path, e),
        };
    }
    let mut hi = HandleInfo::default();
    let (from, _) = resolve(path);
    handle_info(from, &mut hi);
    let rw = hi.rights & proto::fs::R_WRITE != 0;
    match open(path, rw, 0) {
        Ok((h, st)) if st.kind == abi::fs::KIND_DIR => {
            // The new path: absolute, or the current one plus this.
            let mut buf = [0u8; 128];
            let mut w = Buf { b: &mut buf, n: 0 };
            let rel = path.trim_matches('/');
            let _ = if path.starts_with('/') {
                core::fmt::Write::write_fmt(&mut w, format_args!("/{}", rel))
            } else {
                core::fmt::Write::write_fmt(&mut w, format_args!("{}/{}", cwd_path(), rel))
            };
            let n = w.n;
            set_cwd(h, true, &buf[..n]);
        }
        Ok((h, _)) => {
            handle_close(h);
            fs_err("cd", path, proto::Error::new(E_INVAL));
        }
        Err(e) => fs_err("cd", path, e),
    }
}

pub(crate) fn pwd() {
    let p = cwd_path();
    println!("{} (handle {})", if p.is_empty() { "/" } else { p }, cwd());
}

/// A byte buffer to format into.
pub(crate) struct Buf<'a> {
    b: &'a mut [u8],
    n: usize,
}

impl core::fmt::Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let k = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        Ok(())
    }
}

pub(crate) fn fs_cmd(mut parts: core::str::SplitWhitespace) {
    let mut sub = parts.next();
    let (root, name) = if sub == Some("disk") {
        sub = parts.next();
        (handle("diskfs"), "fs disk")
    } else {
        (handle("fs"), "fs")
    };
    match sub {
        None => {
            for i in 0.. {
                match proto::fs::info(root, i) {
                    Ok(line) => println!("{}", line),
                    Err(e) if e.code == E_NOENT => break,
                    Err(e) => {
                        println!("{}: {}", name, e.name());
                        break;
                    }
                }
            }
        }
        Some("compact") => match proto::fs::compact(root) {
            Ok(c) => println!("{} compact: cleaned {} segments; {} of {} free", name, c.cleaned, c.free, c.total),
            Err(e) => println!("{} compact: {}", name, e.name()),
        },
        Some("crash") => println!("{} crash: {}", name, proto::outcome(&proto::fs::crash(root))),
        Some("churn") => {
            let (Some(path), Some(n)) = (parts.next(), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} churn <file> <times>", name);
                return;
            };
            let (h, _) = match open(path, true, proto::fs::CREATE) {
                Ok(x) => x,
                Err(e) => return fs_err("fs churn", path, e),
            };
            // Each pass writes a full message at offset 0: a chunk of two
            // blocks a time, the last one's dead, so checkpoints free the
            // segments the log leaves behind.
            let t0 = now_ns();
            let mut line = [b'.'; MSG_DATA];
            for i in 0..n {
                let mut w = Buf { b: &mut line, n: 0 };
                let _ = core::fmt::Write::write_fmt(&mut w, format_args!("pass {:>8} of {:>8}", i + 1, n));
                if let Err(e) = proto::fs::write(h, 0, &line) {
                    println!("fs churn: pass {}: {}", i + 1, e.name());
                    break;
                }
            }
            handle_close(h);
            println!("fs churn: {} writes in {} ms", n, ms_since(t0));
        }
        Some("fill") => {
            let (Some(path), Some(kib)) = (parts.next(), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} fill <file> <KiB>", name);
                return;
            };
            fill(path, kib * 1024);
        }
        Some(other) => println!("{}: unknown subcommand '{}' (compact, crash, churn, fill)", name, other),
    }
}

/// The byte at `at` of what `fs fill` writes: different in every block.
pub(crate) fn fill_byte(at: u64) -> u8 {
    (at ^ at >> 12 ^ at >> 20) as u8 | 1
}

/// Pages in the buffer big reads and writes go through.
pub(crate) const BULK_PAGES: u64 = 64;
pub(crate) const BULK: u64 = BULK_PAGES * 4096;

/// The buffer for READ_MEM and WRITE_MEM: a memory object, mapped, for
/// one command (so the shared-memory quota stays mine to show).
pub(crate) struct Bulk {
    h: u64,
    va: u64,
}

impl Bulk {
    fn new() -> Result<Bulk, u64> {
        let h = mem_create(BULK_PAGES);
        if is_err(h) {
            return Err(h);
        }
        let va = mem_map(h);
        if is_err(va) {
            handle_close(h);
            return Err(va);
        }
        Ok(Bulk { h, va })
    }

    fn buf(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.va as *mut u8, BULK as usize) }
    }
}

impl Drop for Bulk {
    fn drop(&mut self) {
        mem_unmap(self.va);
        handle_close(self.h);
    }
}

/// `fs fill <file> <KiB>`: write a file of that size from scratch, 256
/// KiB a call, then read it all back and check it.
pub(crate) fn fill(path: &str, size: u64) {
    let mut bulk = match Bulk::new() {
        Ok(b) => b,
        Err(e) => return println!("fs fill: no buffer: {}", err_name(e)),
    };
    let (h, _) = match open(path, true, proto::fs::CREATE | proto::fs::TRUNC) {
        Ok(x) => x,
        Err(e) => return fs_err("fs fill", path, e),
    };
    let t0 = now_ns();
    let mut at = 0;
    let mut failed = false;
    while at < size && !failed {
        let n = (size - at).min(BULK);
        for (i, b) in bulk.buf()[..n as usize].iter_mut().enumerate() {
            *b = fill_byte(at + i as u64);
        }
        if let Err(e) = proto::fs::write_mem(h, at, n, bulk.h, 0) {
            println!("fs fill: {} at byte {}: {}", path, at, e.name());
            failed = true;
        }
        at += n;
    }
    let (wrote, t1) = (ms_since(t0), now_ns());
    let mut at = 0;
    while at < size && !failed {
        match proto::fs::read_mem(h, at, BULK, bulk.h, 0) {
            Err(e) => println!("fs fill: reading {} at byte {}: {}", path, at, e.name()),
            Ok(0) => println!("fs fill: {} ends at byte {}", path, at),
            Ok(n) => match bulk.buf()[..n as usize].iter().enumerate().position(|(i, &b)| b != fill_byte(at + i as u64)) {
                Some(i) => println!("fs fill: {} KiB written, but reading back differs at byte {}", size / 1024, at + i as u64),
                None => {
                    at += n;
                    continue;
                }
            },
        }
        failed = true;
    }
    if !failed {
        println!("fs fill: {} KiB written in {} ms, read back in {} ms: ok", size / 1024, wrote, ms_since(t1));
    }
    handle_close(h);
}
