//! The kernel ELF: checked, then its PT_LOAD segments copied into fresh
//! pages. Nothing here trusts the file: a bad kernel is an `Err`, not a
//! crash, so the loader can report it (and, later, fall back).

use crate::paging::{PAGE, alloc_pages};

pub const MAX_SEGMENTS: usize = 8;
/// The kernel lives in the top 2 GiB of the address space.
const KERNEL_LOW: u64 = 0xFFFF_FFFF_8000_0000;
/// Most address space the kernel image may span.
const MAX_SPAN: u64 = 1 << 30;

#[derive(Clone, Copy, Default)]
pub struct Segment {
    pub va: u64,
    pub memsz: u64,
    pub write: bool,
    pub exec: bool,
}

pub struct Kernel {
    /// Page-aligned virtual range [lo, hi) and where it sits physically.
    pub lo: u64,
    pub hi: u64,
    pub phys: u64,
    pub pages: usize,
    pub entry: u64,
    pub segs: [Segment; MAX_SEGMENTS],
    pub nsegs: usize,
}

fn rd<const N: usize>(b: &[u8], off: u64) -> Result<[u8; N], &'static str> {
    let off = usize::try_from(off).map_err(|_| "truncated")?;
    let end = off.checked_add(N).ok_or("truncated")?;
    b.get(off..end).map(|s| s.try_into().unwrap()).ok_or("truncated")
}
fn u16_at(b: &[u8], off: u64) -> Result<u16, &'static str> {
    rd::<2>(b, off).map(u16::from_le_bytes)
}
fn u32_at(b: &[u8], off: u64) -> Result<u32, &'static str> {
    rd::<4>(b, off).map(u32::from_le_bytes)
}
fn u64_at(b: &[u8], off: u64) -> Result<u64, &'static str> {
    rd::<8>(b, off).map(u64::from_le_bytes)
}

/// Check `k` and load its segments.
pub fn load(k: &[u8]) -> Result<Kernel, &'static str> {
    if rd::<4>(k, 0)? != *b"\x7fELF" {
        return Err("not an ELF file");
    }
    if rd::<1>(k, 4)?[0] != 2 || rd::<1>(k, 5)?[0] != 1 || u16_at(k, 18)? != 0x3E {
        return Err("not a little-endian x86-64 ELF");
    }
    let etype = u16_at(k, 16)?;
    if etype != 2 && etype != 3 {
        return Err("not an executable");
    }
    let entry = u64_at(k, 24)?;
    let phoff = u64_at(k, 32)?;
    let phentsize = u16_at(k, 54)? as u64;
    let phnum = u16_at(k, 56)? as u64;
    if phentsize < 56 {
        return Err("bad program header size");
    }

    // Pass 1: check every PT_LOAD and find the span.
    let mut segs = [Segment::default(); MAX_SEGMENTS];
    let mut nsegs = 0;
    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for i in 0..phnum {
        let ph = phoff.checked_add(i * phentsize).ok_or("truncated")?;
        if u32_at(k, ph)? != 1 {
            continue;
        }
        let flags = u32_at(k, ph + 4)?;
        let off = u64_at(k, ph + 8)?;
        let va = u64_at(k, ph + 16)?;
        let filesz = u64_at(k, ph + 32)?;
        let memsz = u64_at(k, ph + 40)?;
        if filesz > memsz || off.checked_add(filesz).is_none_or(|e| e > k.len() as u64) {
            return Err("segment outside the file");
        }
        let end = va.checked_add(memsz).ok_or("segment wraps")?;
        if va < KERNEL_LOW {
            return Err("segment below the kernel's address range");
        }
        if nsegs == MAX_SEGMENTS {
            return Err("too many segments");
        }
        segs[nsegs] = Segment { va, memsz, write: flags & 2 != 0, exec: flags & 1 != 0 };
        nsegs += 1;
        lo = lo.min(va & !(PAGE - 1));
        hi = hi.max(end.checked_add(PAGE - 1).ok_or("segment wraps")? & !(PAGE - 1));
    }
    if nsegs == 0 {
        return Err("no loadable segments");
    }
    if hi - lo > MAX_SPAN {
        return Err("image too large");
    }
    if !segs[..nsegs].iter().any(|s| s.exec && entry >= s.va && entry < s.va + s.memsz) {
        return Err("entry point not in executable code");
    }

    // Pass 2: copy.
    let pages = ((hi - lo) / PAGE) as usize;
    let phys = alloc_pages(pages);
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(k, ph)? != 1 {
            continue;
        }
        let off = u64_at(k, ph + 8)? as usize;
        let va = u64_at(k, ph + 16)?;
        let filesz = u64_at(k, ph + 32)? as usize;
        let src = &k[off..off + filesz];
        let dst = (phys + (va - lo)) as *mut u8;
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, filesz) };
    }
    Ok(Kernel { lo, hi, phys, pages, entry, segs, nsegs })
}
