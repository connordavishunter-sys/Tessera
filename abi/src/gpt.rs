//! GUID partition tables: the header (LBA 1) and its partition entries,
//! with both checksums checked, and the free space between partitions.
//! Plain arithmetic over sectors, so the host tests check it against
//! tables made by sfdisk.

use crate::fs::crc32;

pub const SIGNATURE: &[u8; 8] = b"EFI PART";
pub const ENTRY_MIN: u32 = 128;
/// Most entries the parser looks at (the usual table has 128).
pub const MAX_ENTRIES: u32 = 256;

/// Why a table isn't usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No "EFI PART" signature: not a GPT disk.
    NoSignature,
    HeaderCrc,
    /// Sizes or positions that make no sense.
    Header,
    EntriesCrc,
}

impl Error {
    pub fn text(&self) -> &'static str {
        match self {
            Error::NoSignature => "no GPT (no EFI PART signature at LBA 1)",
            Error::HeaderCrc => "GPT header checksum is wrong",
            Error::Header => "GPT header is malformed",
            Error::EntriesCrc => "GPT partition entries checksum is wrong",
        }
    }
}

pub type Guid = [u8; 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub my_lba: u64,
    pub first_usable: u64,
    pub last_usable: u64,
    pub disk_guid: Guid,
    pub entries_lba: u64,
    pub entries: u32,
    pub entry_size: u32,
    pub entries_crc: u32,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32
}

impl Header {
    /// Parse the header in `sector` (LBA 1 of a disk with `blocks` sectors).
    pub fn parse(sector: &[u8], blocks: u64) -> Result<Header, Error> {
        if sector.len() < 92 || &sector[0..8] != SIGNATURE {
            return Err(Error::NoSignature);
        }
        let size = u32_at(sector, 12) as usize;
        if !(92..=sector.len().min(512)).contains(&size) {
            return Err(Error::Header);
        }
        // The checksum covers the header with its own field zeroed.
        let mut copy = [0u8; 512];
        copy[..size].copy_from_slice(&sector[..size]);
        copy[16..20].fill(0);
        if crc32(&copy[..size]) != u32_at(sector, 16) {
            return Err(Error::HeaderCrc);
        }
        let mut disk_guid = [0; 16];
        disk_guid.copy_from_slice(&sector[56..72]);
        let h = Header {
            my_lba: u64_at(sector, 24),
            first_usable: u64_at(sector, 40),
            last_usable: u64_at(sector, 48),
            disk_guid,
            entries_lba: u64_at(sector, 72),
            entries: u32_at(sector, 80),
            entry_size: u32_at(sector, 84),
            entries_crc: u32_at(sector, 88),
        };
        let sane = h.my_lba == 1
            && h.first_usable <= h.last_usable
            && h.last_usable < blocks
            && h.entries_lba >= 2
            && h.entries_lba < h.first_usable
            && (1..=MAX_ENTRIES).contains(&h.entries)
            && h.entry_size >= ENTRY_MIN
            && h.entry_size % 8 == 0
            && h.entry_size <= 512;
        if sane { Ok(h) } else { Err(Error::Header) }
    }

    /// Bytes the partition entries take.
    pub fn entries_bytes(&self) -> usize {
        self.entries as usize * self.entry_size as usize
    }

    /// Check the entries' checksum over `bytes` (at least `entries_bytes`).
    pub fn check_entries(&self, bytes: &[u8]) -> Result<(), Error> {
        let n = self.entries_bytes();
        if bytes.len() < n || crc32(&bytes[..n]) != self.entries_crc {
            return Err(Error::EntriesCrc);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// Its number (1 for the first entry).
    pub number: u32,
    pub kind: Guid,
    pub guid: Guid,
    pub first: u64,
    pub last: u64,
    pub attributes: u64,
    /// The name, from UTF-16LE: ASCII kept, anything else as '?'.
    pub name: [u8; 36],
    pub name_len: u8,
}

impl Partition {
    /// Entry `index` (from 0) of `bytes`; None if it is unused.
    pub fn parse(h: &Header, bytes: &[u8], index: u32) -> Option<Partition> {
        let at = index as usize * h.entry_size as usize;
        let e = &bytes[at..at + ENTRY_MIN as usize];
        let mut kind = [0; 16];
        kind.copy_from_slice(&e[0..16]);
        if kind == [0; 16] {
            return None;
        }
        let mut guid = [0; 16];
        guid.copy_from_slice(&e[16..32]);
        let mut name = [0u8; 36];
        let mut len = 0;
        for i in 0..36 {
            let c = u16::from_le_bytes([e[56 + 2 * i], e[57 + 2 * i]]);
            if c == 0 {
                break;
            }
            name[i] = if (0x20..0x7F).contains(&c) { c as u8 } else { b'?' };
            len += 1;
        }
        Some(Partition {
            number: index + 1,
            kind,
            guid,
            first: u64_at(e, 32),
            last: u64_at(e, 40),
            attributes: u64_at(e, 48),
            name,
            name_len: len,
        })
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }

    pub fn blocks(&self) -> u64 {
        self.last.saturating_sub(self.first) + 1
    }
}

/// A GUID from its text form's fields, as GPT stores it (the first three
/// little-endian).
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let a = a.to_le_bytes();
    let b = b.to_le_bytes();
    let c = c.to_le_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

pub const EFI_SYSTEM: Guid = guid(0xC12A7328, 0xF81F, 0x11D2, [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]);
pub const LINUX_FS: Guid = guid(0x0FC63DAF, 0x8483, 0x4772, [0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4]);
pub const LINUX_ROOT_X86_64: Guid = guid(0x4F68BCE3, 0xE8CD, 0x4DB1, [0x96, 0xE7, 0xFB, 0xCA, 0xF9, 0x84, 0xB7, 0x09]);
pub const LINUX_SWAP: Guid = guid(0x0657FD6D, 0xA4AB, 0x43C4, [0x84, 0xE5, 0x09, 0x33, 0xC8, 0x4B, 0x4F, 0x4F]);
pub const MS_BASIC_DATA: Guid = guid(0xEBD0A0A2, 0xB9E5, 0x4433, [0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]);
pub const MS_RESERVED: Guid = guid(0xE3C9E316, 0x0B5C, 0x4DB8, [0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE]);
pub const BIOS_BOOT: Guid = guid(0x21686148, 0x6449, 0x6E6F, [0x74, 0x4E, 0x65, 0x65, 0x64, 0x45, 0x46, 0x49]);
/// kiln's own: a partition of this type holds a kiln volume, and it is the
/// only place on a disk the NVMe driver will write. (A random GUID, made
/// for kiln.)
pub const KILN_DATA: Guid = guid(0xC4105330, 0xE0F2, 0x495C, [0xB9, 0x8B, 0xC2, 0xEB, 0x66, 0x60, 0xA1, 0x05]);

pub fn kind_name(kind: &Guid) -> &'static str {
    match *kind {
        EFI_SYSTEM => "EFI system",
        LINUX_FS => "Linux filesystem",
        LINUX_ROOT_X86_64 => "Linux root (x86-64)",
        LINUX_SWAP => "Linux swap",
        MS_BASIC_DATA => "Microsoft basic data",
        MS_RESERVED => "Microsoft reserved",
        BIOS_BOOT => "BIOS boot",
        KILN_DATA => "kiln data",
        _ => "other",
    }
}

/// Write `g` in its usual text form (36 characters) into `out`.
pub fn guid_text(g: &Guid, out: &mut [u8; 36]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut o = 0;
    for (i, &b) in order.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out[o] = b'-';
            o += 1;
        }
        out[o] = HEX[(g[b] >> 4) as usize];
        out[o + 1] = HEX[(g[b] & 0xF) as usize];
        o += 2;
    }
}

/// The free runs of the usable area, given the partitions (in any order):
/// calls `f(first, last)` for each gap of at least `min` blocks, in order.
pub fn free_space(h: &Header, parts: &[Partition], min: u64, mut f: impl FnMut(u64, u64)) {
    let mut at = h.first_usable;
    loop {
        // The partition starting soonest at or after `at`, or overlapping it.
        let next = parts.iter().filter(|p| p.last >= at).min_by_key(|p| p.first);
        let end = match next {
            Some(p) if p.first <= at => {
                at = p.last + 1;
                continue;
            }
            Some(p) => p.first - 1,
            None => h.last_usable,
        };
        if end >= at && end - at + 1 >= min {
            f(at, end);
        }
        match next {
            Some(p) => at = p.last + 1,
            None => break,
        }
        if at > h.last_usable {
            break;
        }
    }
}
