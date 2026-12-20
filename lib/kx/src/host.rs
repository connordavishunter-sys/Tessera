//! Host side of KX, the kiln executable format: writing images, converting
//! static position-independent ELF executables to KX (`elf2kx`), and
//! describing images (`kxinfo`). The format itself, and the validation the
//! kernel runs, are in `format`; everything written here is checked by it.

use crate::format::{self as kx, Error as KxError};
use crate::format::*;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

// ---------------------------------------------------------------------------
// Writing images
// ---------------------------------------------------------------------------

/// A segment to write: where it goes, its permission and its file bytes.
#[derive(Clone, Debug)]
pub struct SegmentData {
    pub addr: u32,
    pub mem_size: u32,
    pub perm: u8,
    pub data: Vec<u8>,
}

/// Everything in an image, before layout. Manifest tables are kept encoded,
/// with string references into `strings`.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub segments: Vec<SegmentData>,
    pub relocs: Vec<u32>,
    pub entry: u32,
    pub image_size: u32,
    pub stack_pages: u16,
    pub manifest: Manifest,
}

/// The manifest tables, encoded as in a KX file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub imports: Vec<u8>,
    pub exports: Vec<u8>,
    pub resources: Vec<u8>,
    /// Permission requests (KX 1.1).
    pub requests: Vec<u8>,
    /// Protocol records, back to back, and how many there are.
    pub protocols: Vec<u8>,
    pub nprotocols: u32,
    pub strings: Vec<u8>,
}

fn align_up(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

impl Image {
    /// Lay the image out and hash it. The result is not validated: tests
    /// write invalid images on purpose. [`Image::build`] validates.
    pub fn write(&self) -> Vec<u8> {
        let m = &self.manifest;
        // Segment entries are placeholders: `layout` fills them in once it
        // has placed the segment data.
        let segs = vec![0u8; self.segments.len() * kx::SEGMENT_SIZE];
        let relocs: Vec<u8> = self.relocs.iter().flat_map(|r| r.to_le_bytes()).collect();
        self.layout([
            (segs, self.segments.len() as u32),
            (relocs, self.relocs.len() as u32),
            (m.imports.clone(), (m.imports.len() / kx::IMPORT_SIZE) as u32),
            (m.exports.clone(), (m.exports.len() / kx::EXPORT_SIZE) as u32),
            (m.protocols.clone(), m.nprotocols),
            (m.resources.clone(), (m.resources.len() / kx::RESOURCE_SIZE) as u32),
            (m.strings.clone(), m.strings.len() as u32),
            (m.requests.clone(), (m.requests.len() / kx::REQUEST_SIZE) as u32),
        ])
    }

    fn layout(&self, tables: [(Vec<u8>, u32); 8]) -> Vec<u8> {
        let mut out = vec![0u8; kx::HEADER_SIZE];
        let mut locs = [(0u32, 0u32); 8];
        let order = kx::TABLES.iter().chain([&Table::Requests]);
        for (t, (bytes, count)) in order.zip(&tables) {
            if *count == 0 {
                continue;
            }
            let at = align_up(out.len(), t.align());
            out.resize(at, 0);
            out.extend_from_slice(bytes);
            locs[*t as usize] = (at as u32, *count);
        }
        // Segment data, each on its own page in the file.
        let seg_table = locs[Table::Segments as usize].0 as usize;
        for (i, s) in self.segments.iter().enumerate() {
            let file_offset = if s.data.is_empty() {
                0
            } else {
                let at = align_up(out.len(), kx::PAGE as usize);
                out.resize(at, 0);
                out.extend_from_slice(&s.data);
                at as u32
            };
            let e = seg_table + i * kx::SEGMENT_SIZE;
            out[e..e + 4].copy_from_slice(&s.addr.to_le_bytes());
            out[e + 4..e + 8].copy_from_slice(&s.mem_size.to_le_bytes());
            out[e + 8..e + 12].copy_from_slice(&file_offset.to_le_bytes());
            let w = (s.data.len() as u32 & 0x00FF_FFFF) | (s.perm as u32) << 24;
            out[e + 12..e + 16].copy_from_slice(&w.to_le_bytes());
        }
        let len = out.len() as u32;
        let h = &mut out[..kx::HEADER_SIZE];
        h[kx::hdr::MAGIC..8].copy_from_slice(&kx::MAGIC);
        h[kx::hdr::MAJOR..][..2].copy_from_slice(&kx::MAJOR.to_le_bytes());
        h[kx::hdr::MINOR..][..2].copy_from_slice(&kx::MINOR.to_le_bytes());
        h[kx::hdr::ARCH..][..2].copy_from_slice(&kx::ARCH_X86_64.to_le_bytes());
        h[kx::hdr::HEADER_SIZE..][..2].copy_from_slice(&(kx::HEADER_SIZE as u16).to_le_bytes());
        h[kx::hdr::FILE_SIZE..][..4].copy_from_slice(&len.to_le_bytes());
        h[kx::hdr::IMAGE_SIZE..][..4].copy_from_slice(&self.image_size.to_le_bytes());
        h[kx::hdr::ENTRY..][..4].copy_from_slice(&self.entry.to_le_bytes());
        for (i, (off, count)) in locs[..7].iter().enumerate() {
            h[kx::hdr::TABLES + i * 8..][..4].copy_from_slice(&off.to_le_bytes());
            h[kx::hdr::TABLES + i * 8 + 4..][..4].copy_from_slice(&count.to_le_bytes());
        }
        let (off, count) = locs[Table::Requests as usize];
        h[kx::hdr::REQUESTS..][..4].copy_from_slice(&off.to_le_bytes());
        h[kx::hdr::REQUESTS_COUNT..][..2].copy_from_slice(&(count as u16).to_le_bytes());
        h[kx::hdr::STACK_PAGES..][..2].copy_from_slice(&self.stack_pages.to_le_bytes());
        rehash(&mut out);
        out
    }

    /// Lay the image out, hash it and validate it.
    pub fn build(&self) -> Result<Vec<u8>, String> {
        let out = self.write();
        kx::validate(&out).map_err(|e| format!("the image fails validation (check {}): {}", e.check(), e.message()))?;
        Ok(out)
    }
}

/// Recompute an image's hash after changing it.
pub fn rehash(b: &mut [u8]) {
    if b.len() >= kx::HEADER_SIZE {
        let h = kx::hash_image(b);
        b[kx::hdr::HASH..kx::hdr::HASH + 32].copy_from_slice(&h);
    }
}

// ---------------------------------------------------------------------------
// Building manifests
// ---------------------------------------------------------------------------

/// One protocol, as a server defines it.
#[derive(Clone, Debug)]
pub struct ProtocolDef {
    pub name: String,
    pub states: Vec<String>,
    pub labels: Vec<(String, u16)>,
    /// (from, label, ops, right, to), with `kx::RULE_*` for any / same / none.
    pub rules: Vec<(u8, u16, u8, u8, u8)>,
}

impl Manifest {
    fn str(&mut self, s: &str) -> Str {
        // Reuse a string already in the table.
        if let Some(at) = self.strings.windows(s.len().max(1)).position(|w| w == s.as_bytes()) {
            if !s.is_empty() {
                return Str { off: at as u16, len: s.len() as u16 };
            }
        }
        let off = self.strings.len() as u16;
        self.strings.extend_from_slice(s.as_bytes());
        Str { off, len: s.len() as u16 }
    }

    fn put_str(buf: &mut Vec<u8>, s: Str) {
        buf.extend_from_slice(&s.off.to_le_bytes());
        buf.extend_from_slice(&s.len.to_le_bytes());
    }

    pub fn import(&mut self, slot: u8, name: &str, protocol: &str, rights: u16, optional: bool, hash: [u8; 4]) {
        let (n, p) = (self.str(name), self.str(protocol));
        let b = &mut self.imports;
        b.extend_from_slice(&[slot, optional as u8]);
        b.extend_from_slice(&rights.to_le_bytes());
        Self::put_str(b, n);
        Self::put_str(b, p);
        b.extend_from_slice(&hash);
    }

    pub fn export(&mut self, slot: u8, name: &str, protocol: &str) {
        let (n, p) = (self.str(name), self.str(protocol));
        let b = &mut self.exports;
        b.extend_from_slice(&[slot, 0, 0, 0]);
        Self::put_str(b, n);
        Self::put_str(b, p);
    }

    pub fn resource(&mut self, slot: u8, kind: u8, a: u16, b: u16) {
        let r = &mut self.resources;
        r.extend_from_slice(&[kind, slot, 0, 0]);
        r.extend_from_slice(&a.to_le_bytes());
        r.extend_from_slice(&b.to_le_bytes());
    }

    /// Ask for permission `id` (see `kx::PERMISSIONS`), saying why.
    /// Requests must be added in their numbers' order.
    pub fn request(&mut self, id: u16, reason: &str) {
        let s = if reason.is_empty() { Str { off: 0, len: 0 } } else { self.str(reason) };
        let b = &mut self.requests;
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&[0, 0]);
        Self::put_str(b, s);
    }

    /// Ask for the permissions named, each with its reason: sorted, and
    /// checked against `kx::PERMISSIONS`.
    pub fn request_all(&mut self, wanted: &[(&str, &str)]) -> Result<(), String> {
        let mut ids = Vec::new();
        for (name, reason) in wanted {
            let id = kx::permission_id(name).ok_or_else(|| {
                let known: Vec<&str> = kx::PERMISSIONS.iter().map(|p| p.name).collect();
                format!("no permission '{name}' (there are: {})", known.join(", "))
            })?;
            if ids.iter().any(|&(i, _)| i == id) {
                return Err(format!("permission '{name}' is asked for twice"));
            }
            let p = kx::permission(id).unwrap();
            if p.asked && reason.trim().is_empty() {
                return Err(format!("permission '{name}' needs a reason (the shell shows it when it asks)"));
            }
            if reason.len() > kx::MAX_REASON {
                return Err(format!("permission '{name}': its reason is longer than {} bytes", kx::MAX_REASON));
            }
            ids.push((id, reason.trim()));
        }
        ids.sort();
        for (id, reason) in ids {
            self.request(id, reason);
        }
        Ok(())
    }

    pub fn protocol(&mut self, p: &ProtocolDef) {
        let name = self.str(&p.name);
        let states = self.str(&p.states.join(","));
        let labels: Vec<(Str, u16)> = p.labels.iter().map(|(n, v)| (self.str(n), *v)).collect();
        let b = &mut self.protocols;
        Self::put_str(b, name);
        Self::put_str(b, states);
        b.extend_from_slice(&(labels.len() as u16).to_le_bytes());
        b.extend_from_slice(&(p.rules.len() as u16).to_le_bytes());
        for (n, v) in labels {
            Self::put_str(b, n);
            b.extend_from_slice(&v.to_le_bytes());
            b.extend_from_slice(&[0, 0]);
        }
        for &(from, label, ops, right, to) in &p.rules {
            b.push(from);
            b.extend_from_slice(&label.to_le_bytes());
            b.extend_from_slice(&[ops, right, to, 0, 0]);
        }
        self.nprotocols += 1;
    }

    pub fn is_empty(&self) -> bool {
        *self == Manifest::default()
    }

    /// The manifest as a `.kx.manifest` blob: "KXM2", then the counts of
    /// imports, exports, protocols, resources and permission requests (u16
    /// each), the protocol and string byte lengths (u32 each), then the
    /// tables (imports, exports, resources, requests, protocols) and the
    /// strings. String references point into the blob's strings, so
    /// `elf2kx` copies the tables as they are. ("KXM1" is the same without
    /// requests.)
    pub fn to_blob(&self) -> Vec<u8> {
        let mut b = b"KXM2".to_vec();
        for n in [
            self.imports.len() / kx::IMPORT_SIZE,
            self.exports.len() / kx::EXPORT_SIZE,
            self.nprotocols as usize,
            self.resources.len() / kx::RESOURCE_SIZE,
            self.requests.len() / kx::REQUEST_SIZE,
        ] {
            b.extend_from_slice(&(n as u16).to_le_bytes());
        }
        b.extend_from_slice(&(self.protocols.len() as u32).to_le_bytes());
        b.extend_from_slice(&(self.strings.len() as u32).to_le_bytes());
        for t in [&self.imports, &self.exports, &self.resources, &self.requests, &self.protocols, &self.strings] {
            b.extend_from_slice(t);
        }
        b
    }

    pub fn from_blob(b: &[u8]) -> Result<Manifest, String> {
        let bad = || "malformed .kx.manifest".to_string();
        let v2 = match b.get(..4) {
            Some(b"KXM1") => false,
            Some(b"KXM2") => true,
            _ => return Err(".kx.manifest does not start with KXM1 or KXM2".into()),
        };
        let u16_ = |at| kx::u16_at(b, at).map(|v| v as usize).ok_or_else(bad);
        let u32_ = |at| kx::u32_at(b, at).map(|v| v as usize).ok_or_else(bad);
        let (ni, ne, np, nr) = (u16_(4)?, u16_(6)?, u16_(8)?, u16_(10)?);
        let (nq, at) = if v2 { (u16_(12)?, 14) } else { (0, 12) };
        let (plen, slen) = (u32_(at)?, u32_(at + 4)?);
        let mut at = at + 8;
        let mut take = |n: usize| {
            let s = b.get(at..at + n).ok_or_else(bad)?.to_vec();
            at += n;
            Ok::<_, String>(s)
        };
        let m = Manifest {
            imports: take(ni * kx::IMPORT_SIZE)?,
            exports: take(ne * kx::EXPORT_SIZE)?,
            resources: take(nr * kx::RESOURCE_SIZE)?,
            requests: take(nq * kx::REQUEST_SIZE)?,
            protocols: take(plen)?,
            nprotocols: np as u32,
            strings: take(slen)?,
        };
        if at != b.len() {
            return Err("trailing bytes in .kx.manifest".into());
        }
        Ok(m)
    }
}

// ---------------------------------------------------------------------------
// ELF to KX
// ---------------------------------------------------------------------------

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_RELSZ: u64 = 18;
const DT_TEXTREL: u64 = 22;
const DT_RELRSZ: u64 = 35;
const R_X86_64_RELATIVE: u64 = 8;

#[derive(Clone, Copy, Debug)]
struct Phdr {
    kind: u32,
    flags: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
}

pub struct Options {
    pub stack_pages: u16,
    /// Convert a program without a `.kx.manifest` section (an empty manifest).
    pub allow_no_manifest: bool,
    /// Use this manifest instead of the program's own section.
    pub manifest: Option<Manifest>,
}

impl Default for Options {
    fn default() -> Self {
        Options { stack_pages: 16, allow_no_manifest: false, manifest: None }
    }
}

fn rd<const N: usize>(b: &[u8], at: u64) -> Result<[u8; N], String> {
    let at = usize::try_from(at).map_err(|_| "offset out of range".to_string())?;
    b.get(at..at.checked_add(N).ok_or("offset out of range")?)
        .map(|s| s.try_into().unwrap())
        .ok_or_else(|| format!("the ELF file is truncated (reading {N} bytes at {at:#x})"))
}
fn r16(b: &[u8], at: u64) -> Result<u16, String> {
    rd::<2>(b, at).map(u16::from_le_bytes)
}
fn r32(b: &[u8], at: u64) -> Result<u32, String> {
    rd::<4>(b, at).map(u32::from_le_bytes)
}
fn r64(b: &[u8], at: u64) -> Result<u64, String> {
    rd::<8>(b, at).map(u64::from_le_bytes)
}

/// The contents of the section called `name`, if the file has one.
fn section<'a>(elf: &'a [u8], name: &str) -> Result<Option<&'a [u8]>, String> {
    let shoff = r64(elf, 0x28)?;
    let (shentsize, shnum, shstrndx) = (r16(elf, 0x3A)? as u64, r16(elf, 0x3C)? as u64, r16(elf, 0x3E)? as u64);
    if shoff == 0 || shnum == 0 {
        return Ok(None);
    }
    let sh = |i: u64| shoff + i * shentsize;
    let strtab = r64(elf, sh(shstrndx) + 0x18)?;
    for i in 0..shnum {
        let name_off = r32(elf, sh(i))? as u64;
        let at = (strtab + name_off) as usize;
        let n = elf.get(at..).and_then(|s| s.split(|&c| c == 0).next()).unwrap_or(&[]);
        if n == name.as_bytes() {
            let (off, size) = (r64(elf, sh(i) + 0x18)?, r64(elf, sh(i) + 0x20)?);
            let s = elf.get(off as usize..(off + size) as usize).ok_or("a section runs past the end of the file")?;
            return Ok(Some(s));
        }
    }
    Ok(None)
}

/// Convert a static position-independent ELF executable to a KX image.
pub fn elf2kx(elf: &[u8], opts: &Options) -> Result<Vec<u8>, String> {
    if elf.get(..4) != Some(b"\x7fELF") || elf.get(4) != Some(&2) || elf.get(5) != Some(&1) {
        return Err("not a 64-bit little-endian ELF file".into());
    }
    if r16(elf, 0x12)? != 0x3E {
        return Err("not an x86_64 ELF file".into());
    }
    match r16(elf, 0x10)? {
        3 => {}
        2 => return Err("a fixed-address executable (ET_EXEC): build it position-independent".into()),
        t => return Err(format!("not an executable (ELF type {t})")),
    }
    let e_entry = r64(elf, 0x18)?;
    let (phoff, phentsize, phnum) = (r64(elf, 0x20)?, r16(elf, 0x36)? as u64, r16(elf, 0x38)? as u64);
    let mut phdrs = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        phdrs.push(Phdr {
            kind: r32(elf, p)?,
            flags: r32(elf, p + 4)?,
            offset: r64(elf, p + 8)?,
            vaddr: r64(elf, p + 16)?,
            filesz: r64(elf, p + 32)?,
            memsz: r64(elf, p + 40)?,
        });
    }
    if phdrs.iter().any(|p| p.kind == PT_INTERP) {
        return Err("the program asks for a dynamic linker (PT_INTERP); link with --no-dynamic-linker".into());
    }
    let mut loads: Vec<Phdr> = phdrs.iter().copied().filter(|p| p.kind == PT_LOAD && p.memsz > 0).collect();
    loads.sort_by_key(|p| p.vaddr);
    // Thread-local storage needs nothing from the image: the template
    // (.tdata) is in a loaded segment like any data, .tbss takes no space,
    // and the program makes each thread's block itself and points the
    // thread pointer at it (`set_tls`; user/pie.ld says where the template
    // is). So a PT_TLS header is accepted, as long as its template is in
    // what gets loaded.
    for t in phdrs.iter().filter(|p| p.kind == PT_TLS && p.filesz > 0) {
        if !loads.iter().any(|l| t.vaddr >= l.vaddr && t.vaddr + t.filesz <= l.vaddr + l.filesz) {
            return Err("the thread-local template (.tdata) isn't in a loaded segment".into());
        }
    }
    let first = loads.first().ok_or("no loadable segments")?;
    let base = first.vaddr & !(kx::PAGE as u64 - 1);
    let page = kx::PAGE as u64;

    let mut segments = Vec::new();
    let mut prev_end = 0u64;
    for p in &loads {
        if p.vaddr % page != 0 {
            return Err(format!(
                "the segment at {:#x} doesn't start on a page: give every segment its own pages (see user/pie.ld)",
                p.vaddr
            ));
        }
        if p.vaddr < prev_end {
            return Err(format!("the segment at {:#x} overlaps the one before it", p.vaddr));
        }
        let mem = p.memsz.div_ceil(page) * page;
        prev_end = p.vaddr + mem;
        let perm = match (p.flags & PF_W != 0, p.flags & PF_X != 0) {
            (true, true) => return Err(format!("the segment at {:#x} is writable and executable", p.vaddr)),
            (false, true) => kx::PERM_RX,
            (true, false) => kx::PERM_RW,
            (false, false) => kx::PERM_R,
        };
        if p.filesz > p.memsz || p.filesz > 0x00FF_FFFF {
            return Err(format!("the segment at {:#x} has a bad or too large file size", p.vaddr));
        }
        let data =
            elf.get(p.offset as usize..(p.offset + p.filesz) as usize).ok_or("a segment runs past the end of the file")?;
        let addr = u32::try_from(p.vaddr - base).map_err(|_| "the image is larger than 4 GiB")?;
        let mem_size = u32::try_from(mem).map_err(|_| "a segment is larger than 4 GiB")?;
        segments.push(SegmentData { addr, mem_size, perm, data: data.to_vec() });
    }
    let image_size = u32::try_from(prev_end - base).map_err(|_| "the image is larger than 4 GiB")?;

    // Relocations, from the dynamic section.
    let mut relocs = Vec::new();
    if let Some(dynamic) = phdrs.iter().find(|p| p.kind == PT_DYNAMIC) {
        let (mut rela, mut relasz, mut relaent) = (0u64, 0u64, 24u64);
        let mut at = dynamic.offset;
        while at < dynamic.offset + dynamic.filesz {
            let (tag, val) = (r64(elf, at)?, r64(elf, at + 8)?);
            match tag {
                DT_NULL => break,
                DT_NEEDED => return Err("the program needs a shared library (DT_NEEDED)".into()),
                DT_RELA => rela = val,
                DT_RELASZ => relasz = val,
                DT_RELAENT => relaent = val,
                DT_RELSZ | DT_PLTRELSZ | DT_RELRSZ if val > 0 => {
                    return Err("only RELA relocations are supported (not REL, RELR or PLT)".into());
                }
                DT_TEXTREL => return Err("the code needs relocating (DT_TEXTREL): build it position-independent".into()),
                _ => {}
            }
            at += 16;
        }
        if relasz > 0 {
            let file_at = loads
                .iter()
                .find(|p| rela >= p.vaddr && rela < p.vaddr + p.filesz)
                .map(|p| rela - p.vaddr + p.offset)
                .ok_or("the relocation table isn't in a loaded segment")?;
            for i in 0..relasz / relaent {
                let e = file_at + i * relaent;
                let (offset, info, addend) = (r64(elf, e)?, r64(elf, e + 8)?, r64(elf, e + 16)?);
                if info & 0xFFFF_FFFF != R_X86_64_RELATIVE || info >> 32 != 0 {
                    return Err(format!(
                        "relocation type {} at {offset:#x}: only R_X86_64_RELATIVE is supported",
                        info & 0xFFFF_FFFF
                    ));
                }
                if addend < base || addend > base + image_size as u64 {
                    return Err(format!("the relocation at {offset:#x} points outside the image"));
                }
                let off = u32::try_from(offset.wrapping_sub(base)).map_err(|_| "a relocation is outside the image")?;
                let seg = segments
                    .iter_mut()
                    .find(|s| off >= s.addr && off as u64 + 8 <= s.addr as u64 + s.data.len() as u64)
                    .ok_or_else(|| format!("the relocation at {offset:#x} is not in a segment's file bytes"))?;
                if seg.perm == kx::PERM_RX {
                    return Err(format!("the relocation at {offset:#x} is in code: build it position-independent"));
                }
                let at = (off - seg.addr) as usize;
                seg.data[at..at + 8].copy_from_slice(&(addend - base).to_le_bytes());
                relocs.push(off);
            }
        }
    }
    relocs.sort_unstable();
    if relocs.windows(2).any(|w| w[0] == w[1]) {
        return Err("two relocations patch the same place".into());
    }

    let manifest = match &opts.manifest {
        Some(m) => m.clone(),
        None => match section(elf, ".kx.manifest")? {
            Some(blob) => Manifest::from_blob(blob)?,
            None if opts.allow_no_manifest => Manifest::default(),
            None => return Err("no .kx.manifest section (ask for permissions under [package.metadata.kiln] in Cargo.toml, or give --no-manifest)".into()),
        },
    };
    let entry = u32::try_from(e_entry.wrapping_sub(base)).map_err(|_| "the entry point is outside the image")?;
    Image { segments, relocs, entry, image_size, stack_pages: opts.stack_pages, manifest }.build()
}

// ---------------------------------------------------------------------------
// Describing images
// ---------------------------------------------------------------------------

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

const RIGHT_NAMES: [&str; 6] = ["send", "call", "recv", "mint", "grant", "trace"];

pub fn rights_text(r: u16) -> String {
    let mut v: Vec<String> =
        RIGHT_NAMES.iter().enumerate().filter(|(i, _)| r & 1 << i != 0).map(|(_, n)| n.to_string()).collect();
    for bit in 8..16 {
        if r & 1 << bit != 0 {
            v.push(format!("p{}", bit - 8));
        }
    }
    if v.is_empty() { "-".into() } else { v.join(" ") }
}

fn perm_text(p: u8) -> &'static str {
    match p {
        kx::PERM_R => "r--",
        kx::PERM_RX => "r-x",
        kx::PERM_RW => "rw-",
        _ => "???",
    }
}

/// `kxinfo`'s report on a validated image.
pub fn describe(k: &Kx) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "KX {}.{}  x86_64  {} bytes  sha256 {}", kx::MAJOR, k.minor, k.bytes.len(), hex(&k.hash()));
    let _ = writeln!(
        o,
        "image {} KiB  entry +{:#x}  stack {} pages  {} relocations",
        k.image_size / 1024,
        k.entry,
        k.stack_pages,
        k.count(Table::Relocs)
    );
    let _ = writeln!(o, "\nsegments:");
    for s in k.segments() {
        let _ = writeln!(
            o,
            "  +{:#08x}  {:>6} KiB  {}  {:>6} bytes from file",
            s.addr,
            s.mem_size / 1024,
            perm_text(s.perm),
            s.file_size
        );
    }
    let _ = writeln!(o, "\nimports (handles the program asks for):");
    if k.count(Table::Imports) == 0 {
        let _ = writeln!(o, "  none");
    }
    for im in k.imports() {
        let opt = if im.flags & kx::IMPORT_OPTIONAL != 0 { "  (optional)" } else { "" };
        let _ = writeln!(
            o,
            "  slot {:>2}  {:<10} as {:<8} #{}  rights {}{}",
            im.slot,
            k.str(im.name),
            k.str(im.protocol),
            hex(&im.proto_hash),
            rights_text(im.rights),
            opt
        );
    }
    let _ = writeln!(o, "\nexports (endpoints the program serves):");
    if k.count(Table::Exports) == 0 {
        let _ = writeln!(o, "  none");
    }
    for ex in k.exports() {
        let p = k.protocol(k.str(ex.protocol));
        let h = p.map(|p| hex(&k.proto_hash(&p)[..4])).unwrap_or_default();
        let _ = writeln!(o, "  slot {:>2}  {:<10} as {:<8} #{}", ex.slot, k.str(ex.name), k.str(ex.protocol), h);
    }
    let _ = writeln!(o, "\npermissions (what the shell grants, asking first where marked):");
    if k.count(Table::Requests) == 0 {
        let _ = writeln!(o, "  none");
    }
    for q in k.requests() {
        let p = q.permission();
        let reason = k.str(q.reason);
        let _ = writeln!(o, "  {:<15} {}{}", p.name, if p.asked { "asked " } else { "listed" }, if reason.is_empty() { String::new() } else { format!("  \"{reason}\"") });
    }
    if k.count(Table::Resources) > 0 {
        let _ = writeln!(o, "\ndevices:");
        for r in k.resources() {
            let what = match r.kind {
                kx::RES_IRQ => format!("irq {}", r.a),
                kx::RES_IOPORTS => format!("ports {:#x}-{:#x}", r.a, r.b),
                _ => "framebuffer".into(),
            };
            let _ = writeln!(o, "  slot {:>2}  {what}", r.slot);
        }
    }
    for p in k.protocols() {
        let states: Vec<&str> = k.str(p.states).split(',').collect();
        let _ = writeln!(o, "\nprotocol {} #{}  states {}", k.str(p.name), hex(&k.proto_hash(&p)[..4]), states.join(" "));
        let label = |v: u16| {
            (0..p.nlabels as usize).map(|i| p.label(i)).find(|l| l.value == v).map(|l| k.str(l.name)).unwrap_or("?")
        };
        for i in 0..p.nrules as usize {
            let r = p.rule(i);
            let st = |s: u8, special: u8, word: &'static str| {
                if s == special { word } else { states.get(s as usize).copied().unwrap_or("?") }
            };
            let ops = match r.ops & 3 {
                kx::OPS_CALL => "call",
                kx::OPS_SEND => "send",
                _ => "call/send",
            };
            let replay = if r.ops & kx::OPS_REPLAY != 0 { " replay" } else { "" };
            let right = if r.right == kx::RULE_NO_RIGHT { String::new() } else { format!(" needs p{}", r.right - 8) };
            let _ = writeln!(
                o,
                "  {:<9} {:<10} {}{}{} -> {}",
                st(r.from, kx::RULE_ANY, "any"),
                label(r.label),
                ops,
                replay,
                right,
                st(r.to, kx::RULE_SAME, "same")
            );
        }
    }
    o
}

/// The message for a validation failure.
pub fn error_text(e: KxError) -> String {
    format!("invalid KX image (check {}): {}", e.check(), e.message())
}

// ---------------------------------------------------------------------------
// Loading, as the kernel will: for tests
// ---------------------------------------------------------------------------

/// The image's memory as the loader will build it at `base`: segments copied
/// and zero-filled, then each relocation's 8 bytes increased by `base`.
pub fn load(k: &Kx, base: u64) -> Vec<u8> {
    let mut mem = vec![0u8; k.image_size as usize];
    for s in k.segments() {
        let d = k.segment_data(&s);
        mem[s.addr as usize..s.addr as usize + d.len()].copy_from_slice(d);
    }
    for off in k.relocs() {
        let at = off as usize;
        let v = u64::from_le_bytes(mem[at..at + 8].try_into().unwrap());
        mem[at..at + 8].copy_from_slice(&v.wrapping_add(base).to_le_bytes());
    }
    mem
}

/// What the ELF file's own segments and relocations put in memory when the
/// image is loaded at `base` (the ELF way), for comparison with [`load`].
pub fn load_elf(elf: &[u8], base: u64) -> Result<Vec<u8>, String> {
    let k_elf = {
        let opts = Options { allow_no_manifest: true, ..Options::default() };
        elf2kx(elf, &opts)?
    };
    let k = kx::validate(&k_elf).map_err(error_text)?;
    let (phoff, phentsize, phnum) = (r64(elf, 0x20)?, r16(elf, 0x36)? as u64, r16(elf, 0x38)? as u64);
    let mut link_base = u64::MAX;
    let mut mem = vec![0u8; k.image_size as usize];
    let mut loads = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        if r32(elf, p)? == PT_LOAD && r64(elf, p + 40)? > 0 {
            loads.push((r64(elf, p + 8)?, r64(elf, p + 16)?, r64(elf, p + 32)?));
            link_base = link_base.min(r64(elf, p + 16)? & !0xFFF);
        }
    }
    for (off, vaddr, filesz) in loads {
        let at = (vaddr - link_base) as usize;
        mem[at..at + filesz as usize].copy_from_slice(&elf[off as usize..(off + filesz) as usize]);
    }
    // Apply the RELA entries as a dynamic linker would: *slot = base + (A - link_base).
    let dyn_ph = (0..phnum).map(|i| phoff + i * phentsize).find(|&p| r32(elf, p).ok() == Some(PT_DYNAMIC));
    if let Some(p) = dyn_ph {
        let (doff, dsz) = (r64(elf, p + 8)?, r64(elf, p + 32)?);
        let (mut rela, mut relasz) = (0, 0);
        let mut at = doff;
        while at < doff + dsz {
            match r64(elf, at)? {
                DT_NULL => break,
                DT_RELA => rela = r64(elf, at + 8)?,
                DT_RELASZ => relasz = r64(elf, at + 8)?,
                _ => {}
            }
            at += 16;
        }
        let rela_mem = (rela - link_base) as usize;
        for i in 0..relasz as usize / 24 {
            let e = rela_mem + i * 24;
            let offset = u64::from_le_bytes(mem[e..e + 8].try_into().unwrap());
            let addend = u64::from_le_bytes(mem[e + 16..e + 24].try_into().unwrap());
            let slot = (offset - link_base) as usize;
            mem[slot..slot + 8].copy_from_slice(&(base + addend - link_base).to_le_bytes());
        }
    }
    Ok(mem)
}

/// Segment metadata for tests.
pub fn segments(k: &Kx) -> Vec<Segment> {
    k.segments().collect()
}
