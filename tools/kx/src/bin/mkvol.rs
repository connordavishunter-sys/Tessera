//! mkvol: build a kiln file system volume (storage::fs) from host files, as
//! the initial ramdisk the loader hands the kernel.
//!
//!   mkvol -o initrd.img [--size BYTES] <host-file>=</path/in/volume>...
//!
//! The volume is made for a device of `--size` bytes (the ramdisk's 4 MiB
//! by default): its checkpoint records that size, so it mounts only on a
//! device of that size. It ends with a checkpoint, so mounting it rolls
//! nothing forward. The image is written without its trailing zero blocks
//! (the free segments); the ramdisk starts zeroed, so it holds the same
//! volume. Each file gets its host file's modification time, and each
//! directory the time of the last file put in it.

use storage::fs::{BLOCK, Block, Disk, KIND_DIR, KIND_FILE, ROOT, Volume};
use std::alloc::{Layout, alloc_zeroed};

struct MemDisk(Vec<Block>);

impl Disk for MemDisk {
    fn blocks(&mut self) -> u64 {
        self.0.len() as u64
    }
    fn read(&mut self, block: u64, out: &mut Block) -> Result<(), u64> {
        *out = self.0[block as usize];
        Ok(())
    }
    fn write(&mut self, first: u64, data: &[Block]) -> Result<(), u64> {
        self.0[first as usize..first as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
}

fn fail(msg: String) -> ! {
    eprintln!("mkvol: {msg}");
    std::process::exit(1);
}

fn main() {
    let mut out = None;
    let mut size: u64 = 4 << 20;
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-o" => out = args.next(),
            "--size" => size = args.next().and_then(|s| s.parse().ok()).unwrap_or_else(|| fail("bad --size".into())),
            _ => match a.split_once('=') {
                Some((src, dst)) if dst.starts_with('/') => files.push((src.to_string(), dst.to_string())),
                _ => fail(format!("'{a}': expected <host-file>=</path/in/volume>")),
            },
        }
    }
    let Some(out) = out else { fail("usage: mkvol -o <image> [--size BYTES] <host-file>=</path>...".into()) };

    let mut disk = MemDisk(vec![[0; BLOCK]; (size / BLOCK as u64) as usize]);
    // A Volume is large and all zeroes when empty, as the fs server gets it.
    let vol = unsafe { &mut *(alloc_zeroed(Layout::new::<Volume>()) as *mut Volume) };
    vol.mount(&mut disk).unwrap_or_else(|e| fail(format!("can't make a volume: {}", abi::err_name(e))));
    for (src, dst) in &files {
        let data = std::fs::read(src).unwrap_or_else(|e| fail(format!("{src}: {e}")));
        let mtime = std::fs::metadata(src).and_then(|m| m.modified()).ok();
        let since = mtime.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        vol.set_time(since.map_or(0, |d| d.as_nanos() as u64));
        let parts: Vec<&str> = dst.split('/').filter(|p| !p.is_empty()).collect();
        let Some((name, dirs)) = parts.split_last() else { fail(format!("{dst}: no file name")) };
        let mut dir = ROOT;
        for d in dirs {
            dir = match vol.walk(dir, d.as_bytes()) {
                Ok(ino) => ino,
                Err(_) => vol
                    .create(&mut disk, dir, d.as_bytes(), KIND_DIR)
                    .unwrap_or_else(|e| fail(format!("{dst}: mkdir {d}: {}", abi::err_name(e)))),
            };
        }
        let ino = vol
            .create(&mut disk, dir, name.as_bytes(), KIND_FILE)
            .unwrap_or_else(|e| fail(format!("{dst}: {}", abi::err_name(e))));
        vol.write(&mut disk, ino, 0, &data)
            .unwrap_or_else(|e| fail(format!("{dst} ({} bytes): {}", data.len(), abi::err_name(e))));
    }
    vol.checkpoint(&mut disk).unwrap_or_else(|e| fail(format!("checkpoint: {}", abi::err_name(e))));
    let used = disk.0.iter().rposition(|p| p.iter().any(|&b| b != 0)).map_or(0, |i| i + 1);
    let bytes: Vec<u8> = disk.0[..used].iter().flatten().copied().collect();
    std::fs::write(&out, &bytes).unwrap_or_else(|e| fail(format!("{out}: {e}")));
    let i = vol.info();
    println!("mkvol: {out}: {} files, {} directories, {} bytes, {} blocks live ({} KiB image)", i.files, i.dirs, i.bytes, i.live, bytes.len() / 1024);
}
