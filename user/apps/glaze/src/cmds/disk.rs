//! The disk drivers: `nvme` and `vblk`.

use crate::*;

/// `nvme` and `vblk`: a disk driver (`proto::disk::PROTOCOL`), called `name`, through
/// handle `h`.
pub(crate) fn disk<'a>(name: &str, h: u64, mut parts: impl Iterator<Item = &'a str>) {
    use proto::disk;
    match parts.next() {
        None => {
            report(name, |n| disk::list(h, n));
        }
        Some("crash") => println!("{} crash: {}", name, proto::outcome(&disk::crash(h))),
        Some("read") => {
            let Some(lba) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
                println!("usage: {} read <lba>", name);
                return;
            };
            // Ask for nothing first: the reply says the block size.
            let bs = match disk::read(h, 0, &mut []) {
                Ok((_, bs)) => bs,
                Err(e) => return println!("{} read {}: {}", name, lba, e.name()),
            };
            // The block in message-sized pieces; at most 512 bytes shown.
            let size = bs.min(512) as usize;
            if bs > 512 {
                println!("{} read {}: blocks are {} bytes; the first 512:", name, lba, bs);
            }
            let mut block = [0u8; 512];
            let mut got = 0;
            while got < size {
                let at = lba.saturating_mul(bs) + got as u64;
                match disk::read(h, at, &mut block[got..size]) {
                    Ok((n, _)) if n > 0 => got += n,
                    r => return println!("{} read {}: {}", name, lba, proto::outcome(&r)),
                }
            }
            for row in 0..got.div_ceil(16) {
                let line = &block[row * 16..(row * 16 + 16).min(got)];
                let mut hex = [b' '; 48];
                let mut text = [b' '; 16];
                for (i, &c) in line.iter().enumerate() {
                    const H: &[u8; 16] = b"0123456789abcdef";
                    hex[i * 3] = H[(c >> 4) as usize];
                    hex[i * 3 + 1] = H[(c & 15) as usize];
                    text[i] = if (0x20..0x7F).contains(&c) { c } else { b'.' };
                }
                println!(
                    "{:04x}  {}  {}",
                    row * 16,
                    core::str::from_utf8(&hex).unwrap_or(""),
                    core::str::from_utf8(&text[..line.len()]).unwrap_or("")
                );
            }
        }
        Some("sum") => {
            let (Some(lba), Some(n)) = (parts.next().and_then(|s| s.parse::<u64>().ok()), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} sum <lba> <blocks>", name);
                return;
            };
            // FNV-1a over the blocks' bytes, read in message-sized pieces.
            let bs = match disk::read(h, 0, &mut []) {
                Ok((_, bs)) => bs,
                Err(e) => return println!("{} sum: {}", name, e.name()),
            };
            let (mut at, end) = (lba.saturating_mul(bs), lba.saturating_add(n).saturating_mul(bs));
            let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
            let t0 = now_ns();
            let mut buf = [0u8; MSG_DATA];
            while at < end {
                let want = ((end - at) as usize).min(MSG_DATA);
                let n = match disk::read(h, at, &mut buf[..want]) {
                    Ok((n, _)) if n > 0 => n,
                    r => return println!("{} sum: block {}: {}", name, at / bs, proto::outcome(&r)),
                };
                for &b in &buf[..n] {
                    sum = (sum ^ b as u64).wrapping_mul(0x100_0000_01b3);
                }
                at += n as u64;
            }
            println!("{} sum: {} blocks from {}: fnv1a {:016x} in {} ms", name, n, lba, sum, ms_since(t0));
        }
        Some(_) => println!("usage: {} [read <lba> | sum <lba> <blocks> | crash]", name),
    }
}
