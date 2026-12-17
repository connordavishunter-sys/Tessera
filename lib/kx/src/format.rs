//! KX, the kiln executable format: the definition shared by the kernel's
//! loader, `elf2kx` and `kxinfo`.
//!
//! A KX file is a 128-byte header, eight tables located by the header
//! (segments, relocations, imports, exports, protocols, resources, strings,
//! and since 1.1 the permissions the program asks for), and page-aligned
//! segment data. All integers are little-endian. The spec is
//! the "KX: the kiln executable format" document; this module is its
//! executable form.
//!
//! [`validate`] runs the spec's checks 1 to 8, the ones that depend only on
//! the file. It never panics and never allocates, whatever the input: every
//! read is bounds-checked and all arithmetic is checked for overflow.

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

pub const MAGIC: [u8; 8] = *b"\x7fKX\r\n\x1a\n\0";
pub const MAJOR: u16 = 1;
pub const MINOR: u16 = 1;
pub const ARCH_X86_64: u16 = 1;
pub const HEADER_SIZE: usize = 128;
pub const PAGE: u32 = 4096;
/// Largest file: offsets are 32-bit, and a segment's `file_size` is 24-bit.
pub const MAX_FILE: usize = 16 << 20;
/// Most address space an image may span: the user window (from 4 MiB to
/// 2 GiB) less the 1 MiB at its top kept for the stack and its guard.
pub const MAX_IMAGE: u32 = 0x8000_0000 - 0x40_0000 - 0x10_0000;
pub const MAX_STACK_PAGES: u16 = 256;
pub const MAX_SEGMENTS: usize = 8;
/// Handle slots a manifest may name: 1 to 31 (slot 0 is never a handle).
pub const MAX_SLOT: u8 = 31;

/// Header offsets.
pub mod hdr {
    pub const MAGIC: usize = 0;
    pub const MAJOR: usize = 8;
    pub const MINOR: usize = 10;
    pub const ARCH: usize = 12;
    pub const HEADER_SIZE: usize = 14;
    pub const FLAGS: usize = 16;
    pub const FILE_SIZE: usize = 20;
    pub const IMAGE_SIZE: usize = 24;
    pub const ENTRY: usize = 28;
    /// Seven (offset u32, count u32) pairs, in [`super::Table`] order.
    pub const TABLES: usize = 32;
    pub const STACK_PAGES: usize = 88;
    /// Since 1.1 (reserved and zero in 1.0, so an empty table there): the
    /// permission requests table's count (u16) and offset (u32).
    pub const REQUESTS_COUNT: usize = 90;
    pub const REQUESTS: usize = 92;
    pub const HASH: usize = 96;
}

/// The tables, in the order the header locates them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    Segments = 0,
    Relocs = 1,
    Imports = 2,
    Exports = 3,
    /// Its count is the number of protocol records, which vary in size.
    Protocols = 4,
    Resources = 5,
    /// Its count is in bytes.
    Strings = 6,
    /// Located by `hdr::REQUESTS_COUNT` and `hdr::REQUESTS`, not the pairs.
    Requests = 7,
}

/// The tables the header's seven (offset, count) pairs locate.
pub const TABLES: [Table; 7] =
    [Table::Segments, Table::Relocs, Table::Imports, Table::Exports, Table::Protocols, Table::Resources, Table::Strings];

impl Table {
    /// Bytes per entry (protocol records vary: see [`PROTO_HEAD`]).
    pub const fn entry_size(self) -> usize {
        match self {
            Table::Segments => SEGMENT_SIZE,
            Table::Relocs => 4,
            Table::Imports => IMPORT_SIZE,
            Table::Exports => EXPORT_SIZE,
            Table::Protocols => 0,
            Table::Resources => RESOURCE_SIZE,
            Table::Strings => 1,
            Table::Requests => REQUEST_SIZE,
        }
    }
    pub const fn align(self) -> usize {
        match self {
            Table::Segments => 8,
            Table::Strings => 1,
            _ => 4,
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Table::Segments => "segment",
            Table::Relocs => "relocation",
            Table::Imports => "import",
            Table::Exports => "export",
            Table::Protocols => "protocol",
            Table::Resources => "resource",
            Table::Strings => "string",
            Table::Requests => "permission request",
        }
    }
}

pub const SEGMENT_SIZE: usize = 16;
pub const IMPORT_SIZE: usize = 16;
pub const EXPORT_SIZE: usize = 12;
pub const RESOURCE_SIZE: usize = 8;
pub const REQUEST_SIZE: usize = 8;
pub const PROTO_HEAD: usize = 12;
pub const PROTO_LABEL: usize = 8;
pub const PROTO_RULE: usize = 8;

/// Segment permissions. Writable and executable together has no value.
pub const PERM_R: u8 = 1;
pub const PERM_RX: u8 = 2;
pub const PERM_RW: u8 = 3;

/// Import flags.
pub const IMPORT_OPTIONAL: u8 = 1;

/// Resource kinds. `a` and `b` are an IRQ number and 0, the first and last
/// port of a range, or both 0 for the framebuffer.
pub const RES_IRQ: u8 = 1;
pub const RES_IOPORTS: u8 = 2;
pub const RES_FRAMEBUFFER: u8 = 3;
pub const MAX_IRQ: u16 = 15;

/// The permissions a program may ask for (`docs/apps.md`): a fixed list,
/// the OS's, numbered from 1 in this order. `asked`: the shell asks the
/// user before granting it (and the request must give a reason); the
/// others are granted and only listed.
pub struct Permission {
    pub name: &'static str,
    pub asked: bool,
}

pub const PERMISSIONS: [Permission; 7] = [
    Permission { name: "network", asked: true },
    Permission { name: "documents", asked: true },
    Permission { name: "disk", asked: true },
    Permission { name: "start-programs", asked: true },
    Permission { name: "power", asked: true },
    Permission { name: "clock", asked: false },
    Permission { name: "random", asked: false },
];

/// Longest reason a request may give, in bytes.
pub const MAX_REASON: usize = 80;

/// Permission number `id` (1-based), if there is one.
pub fn permission(id: u16) -> Option<&'static Permission> {
    PERMISSIONS.get((id as usize).checked_sub(1)?)
}

/// The number of the permission called `name`.
pub fn permission_id(name: &str) -> Option<u16> {
    PERMISSIONS.iter().position(|p| p.name == name).map(|i| i as u16 + 1)
}

/// Rights a manifest may name: the generic ones in bits 0-5 and the
/// protocol's own in bits 8-15 (as in `abi::R_*`).
pub const RIGHTS_VALID: u16 = 0x003F | 0xFF00;

/// Protocol limits.
pub const MAX_STATES: usize = 8;
pub const MAX_LABELS: usize = 32;
pub const MAX_RULES: usize = 64;
/// Rule `from`: any state. Rule `to`: leave the state as it is. Rule
/// `right`: no protocol right needed. (As `ST_ANY`, `ST_SAME`.)
pub const RULE_ANY: u8 = 0xFF;
pub const RULE_SAME: u8 = 0xFF;
pub const RULE_NO_RIGHT: u8 = 0xFF;
/// Rule `ops` bits (as `OP_CALL`, `OP_SEND`, `OP_REPLAY`).
pub const OPS_CALL: u8 = 1;
pub const OPS_SEND: u8 = 2;
pub const OPS_REPLAY: u8 = 4;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why an image was refused. `check` is the spec's validation step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    // 1
    TooShort,
    TooLong,
    FileSize,
    // 2
    Magic,
    Version,
    Arch,
    HeaderSize,
    Flags,
    // 3
    Hash,
    // 4
    TableBounds(Table),
    TableAlign(Table),
    EmptyTableOffset(Table),
    Overlap,
    // 5
    SegmentCount,
    SegmentAlign,
    SegmentEmpty,
    SegmentOrder,
    SegmentPerm,
    SegmentFileSize,
    SegmentFileBounds,
    SegmentPastImage,
    ExecSegments,
    Entry,
    // 6
    ImageSize,
    StackPages,
    // 7
    RelocOrder,
    RelocTarget,
    // 8
    String,
    Slot,
    DuplicateSlot,
    ImportFlags,
    EntryReserved,
    Rights,
    ResourceKind,
    ResourceValue,
    ProtocolRecord,
    ProtocolStates,
    ProtocolLabels,
    ProtocolRule,
    DuplicateProtocol,
    UnknownProtocol,
    Permission,
    PermissionReason,
}

impl Error {
    /// The validation step that failed (1-8).
    pub const fn check(self) -> u8 {
        use Error::*;
        match self {
            TooShort | TooLong | FileSize => 1,
            Magic | Version | Arch | HeaderSize | Flags => 2,
            Hash => 3,
            TableBounds(_) | TableAlign(_) | EmptyTableOffset(_) | Overlap => 4,
            SegmentCount | SegmentAlign | SegmentEmpty | SegmentOrder | SegmentPerm | SegmentFileSize
            | SegmentFileBounds | SegmentPastImage | ExecSegments | Entry => 5,
            ImageSize | StackPages => 6,
            RelocOrder | RelocTarget => 7,
            _ => 8,
        }
    }

    pub const fn message(self) -> &'static str {
        use Error::*;
        match self {
            TooShort => "shorter than the 128-byte header",
            TooLong => "larger than 16 MiB",
            FileSize => "file_size is not the file's length",
            Magic => "not a KX file (bad magic)",
            Version => "unsupported major version",
            Arch => "not an x86_64 image",
            HeaderSize => "header_size is not 128",
            Flags => "unknown flags",
            Permission => "a permission request names no permission, or repeats one (ids ascending)",
            PermissionReason => "a permission request's reason is missing (for an asked one), too long or not UTF-8",
            Hash => "SHA-256 mismatch (corrupt or modified)",
            TableBounds(_) => "a table runs past the end of the file",
            TableAlign(_) => "a table is misaligned",
            EmptyTableOffset(_) => "an empty table has a nonzero offset",
            Overlap => "tables or segment data overlap",
            SegmentCount => "needs 1 to 8 segments",
            SegmentAlign => "a segment's address, size or file offset is not page-aligned",
            SegmentEmpty => "a segment has no memory",
            SegmentOrder => "segments are not sorted or overlap",
            SegmentPerm => "a segment's permission is invalid",
            SegmentFileSize => "a segment's file_size is larger than its mem_size",
            SegmentFileBounds => "a segment's bytes run past the end of the file",
            SegmentPastImage => "a segment lies past image_size",
            ExecSegments => "needs exactly one read+execute segment",
            Entry => "the entry point is not in the execute segment",
            ImageSize => "image_size is zero, unaligned or larger than the user window",
            StackPages => "stack_pages is not 1 to 256",
            RelocOrder => "relocations are not sorted or repeat",
            RelocTarget => "a relocation is not inside a read-only or read-write segment's file bytes",
            String => "a string reference is out of range, empty or not UTF-8",
            Slot => "a handle slot is not 1 to 31",
            DuplicateSlot => "two manifest entries use one slot",
            ImportFlags => "unknown import flags",
            EntryReserved => "reserved bytes in an export, resource or permission request are not zero",
            Rights => "undefined rights bits",
            ResourceKind => "unknown resource kind",
            ResourceValue => "a resource's values are invalid",
            ProtocolRecord => "a protocol record runs past its table",
            ProtocolStates => "a protocol's states are invalid (1 to 8, unique, nonempty)",
            ProtocolLabels => "a protocol's labels are invalid (at most 32, unique names and values)",
            ProtocolRule => "a protocol rule is invalid (at most 64; states, label, ops and right defined)",
            DuplicateProtocol => "two protocols share a name",
            UnknownProtocol => "an export names a protocol the file doesn't define",
        }
    }
}

// ---------------------------------------------------------------------------
// Little-endian reads that never panic
// ---------------------------------------------------------------------------

fn get(b: &[u8], at: usize, n: usize) -> Option<&[u8]> {
    b.get(at..at.checked_add(n)?)
}
pub fn u8_at(b: &[u8], at: usize) -> Option<u8> {
    b.get(at).copied()
}
pub fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(get(b, at, 2)?.try_into().ok()?))
}
pub fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(get(b, at, 4)?.try_into().ok()?))
}
pub fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(get(b, at, 8)?.try_into().ok()?))
}

// ---------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------

/// A string: `len` bytes at `off` in the string table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Str {
    pub off: u16,
    pub len: u16,
}

impl Str {
    fn read(b: &[u8], at: usize) -> Option<Str> {
        Some(Str { off: u16_at(b, at)?, len: u16_at(b, at + 2)? })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub addr: u32,
    pub mem_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub perm: u8,
}

impl Segment {
    fn read(b: &[u8], at: usize) -> Option<Segment> {
        let w = u32_at(b, at + 12)?;
        Some(Segment {
            addr: u32_at(b, at)?,
            mem_size: u32_at(b, at + 4)?,
            file_offset: u32_at(b, at + 8)?,
            file_size: w & 0x00FF_FFFF,
            perm: (w >> 24) as u8,
        })
    }
    pub fn end(&self) -> u64 {
        self.addr as u64 + self.mem_size as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Import {
    pub slot: u8,
    pub flags: u8,
    pub rights: u16,
    pub name: Str,
    pub protocol: Str,
    pub proto_hash: [u8; 4],
}

impl Import {
    fn read(b: &[u8], at: usize) -> Option<Import> {
        Some(Import {
            slot: u8_at(b, at)?,
            flags: u8_at(b, at + 1)?,
            rights: u16_at(b, at + 2)?,
            name: Str::read(b, at + 4)?,
            protocol: Str::read(b, at + 8)?,
            proto_hash: get(b, at + 12, 4)?.try_into().ok()?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Export {
    pub slot: u8,
    pub name: Str,
    pub protocol: Str,
}

impl Export {
    fn read(b: &[u8], at: usize) -> Option<Export> {
        Some(Export { slot: u8_at(b, at)?, name: Str::read(b, at + 4)?, protocol: Str::read(b, at + 8)? })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resource {
    pub kind: u8,
    pub slot: u8,
    pub a: u16,
    pub b: u16,
}

impl Resource {
    fn read(b: &[u8], at: usize) -> Option<Resource> {
        Some(Resource { kind: u8_at(b, at)?, slot: u8_at(b, at + 1)?, a: u16_at(b, at + 4)?, b: u16_at(b, at + 6)? })
    }
}

/// A permission the program asks for: its number in [`PERMISSIONS`] and
/// the reason the shell shows. (u16 id, u16 reserved, reason.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: u16,
    pub reason: Str,
}

impl Request {
    fn read(b: &[u8], at: usize) -> Option<Request> {
        Some(Request { id: u16_at(b, at)?, reason: Str::read(b, at + 4)? })
    }
    /// Its entry in [`PERMISSIONS`] (validated: there is one).
    pub fn permission(&self) -> &'static Permission {
        permission(self.id).expect("validated")
    }
}

/// A protocol record: its head, then `nlabels` labels and `nrules` rules.
#[derive(Clone, Copy, Debug)]
pub struct Proto<'a> {
    pub name: Str,
    pub states: Str,
    pub nlabels: u16,
    pub nrules: u16,
    /// The whole record.
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    pub name: Str,
    pub value: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub from: u8,
    pub label: u16,
    pub ops: u8,
    pub right: u8,
    pub to: u8,
}

impl<'a> Proto<'a> {
    /// The record at `at` in `b`, if its head and entries fit.
    fn read(b: &'a [u8], at: usize) -> Option<Proto<'a>> {
        let nlabels = u16_at(b, at + 8)?;
        let nrules = u16_at(b, at + 10)?;
        let len = PROTO_HEAD + nlabels as usize * PROTO_LABEL + nrules as usize * PROTO_RULE;
        Some(Proto { name: Str::read(b, at)?, states: Str::read(b, at + 4)?, nlabels, nrules, bytes: get(b, at, len)? })
    }
    pub fn label(&self, i: usize) -> Label {
        let at = PROTO_HEAD + i * PROTO_LABEL;
        Label {
            name: Str::read(self.bytes, at).unwrap_or_default(),
            value: u16_at(self.bytes, at + 4).unwrap_or(0),
        }
    }
    pub fn rule(&self, i: usize) -> Rule {
        let at = PROTO_HEAD + self.nlabels as usize * PROTO_LABEL + i * PROTO_RULE;
        let r = |k| u8_at(self.bytes, at + k).unwrap_or(0);
        Rule { from: r(0), label: u16::from(r(1)) | u16::from(r(2)) << 8, ops: r(3), right: r(4), to: r(5) }
    }
}

// ---------------------------------------------------------------------------
// A validated image
// ---------------------------------------------------------------------------

/// A file that passed [`validate`]: its parts, read on demand.
#[derive(Clone, Copy)]
pub struct Kx<'a> {
    pub bytes: &'a [u8],
    pub minor: u16,
    pub image_size: u32,
    pub entry: u32,
    pub stack_pages: u16,
    tables: [(u32, u32); 8],
}

impl<'a> Kx<'a> {
    pub fn count(&self, t: Table) -> usize {
        self.tables[t as usize].1 as usize
    }
    fn at(&self, t: Table, i: usize) -> usize {
        self.tables[t as usize].0 as usize + i * t.entry_size()
    }
    pub fn segment(&self, i: usize) -> Segment {
        Segment::read(self.bytes, self.at(Table::Segments, i)).expect("validated")
    }
    pub fn segments(&self) -> impl Iterator<Item = Segment> + '_ {
        (0..self.count(Table::Segments)).map(|i| self.segment(i))
    }
    /// The file bytes of segment `s`.
    pub fn segment_data(&self, s: &Segment) -> &'a [u8] {
        &self.bytes[s.file_offset as usize..s.file_offset as usize + s.file_size as usize]
    }
    pub fn relocs(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.count(Table::Relocs)).map(|i| u32_at(self.bytes, self.at(Table::Relocs, i)).expect("validated"))
    }
    pub fn imports(&self) -> impl Iterator<Item = Import> + '_ {
        (0..self.count(Table::Imports)).map(|i| Import::read(self.bytes, self.at(Table::Imports, i)).expect("validated"))
    }
    pub fn exports(&self) -> impl Iterator<Item = Export> + '_ {
        (0..self.count(Table::Exports)).map(|i| Export::read(self.bytes, self.at(Table::Exports, i)).expect("validated"))
    }
    pub fn resources(&self) -> impl Iterator<Item = Resource> + '_ {
        (0..self.count(Table::Resources))
            .map(|i| Resource::read(self.bytes, self.at(Table::Resources, i)).expect("validated"))
    }
    /// The permissions it asks for, in their numbers' order.
    pub fn requests(&self) -> impl Iterator<Item = Request> + '_ {
        (0..self.count(Table::Requests)).map(|i| Request::read(self.bytes, self.at(Table::Requests, i)).expect("validated"))
    }
    pub fn protocols(&self) -> Protocols<'a> {
        let (off, n) = self.tables[Table::Protocols as usize];
        Protocols { bytes: self.bytes, at: off as usize, left: n as usize }
    }
    /// The protocol named `name`.
    pub fn protocol(&self, name: &str) -> Option<Proto<'a>> {
        self.protocols().find(|p| self.str(p.name) == name)
    }
    pub fn strings(&self) -> &'a [u8] {
        let (off, n) = self.tables[Table::Strings as usize];
        &self.bytes[off as usize..(off + n) as usize]
    }
    /// A string from the string table (validated as UTF-8).
    pub fn str(&self, s: Str) -> &'a str {
        str_in(self.strings(), s).unwrap_or("")
    }
    pub fn hash(&self) -> [u8; 32] {
        self.bytes[hdr::HASH..hdr::HASH + 32].try_into().expect("validated")
    }
    /// The SHA-256 of protocol `p`, as importers name it.
    pub fn proto_hash(&self, p: &Proto) -> [u8; 32] {
        proto_hash(self.strings(), p)
    }
}

pub struct Protocols<'a> {
    bytes: &'a [u8],
    at: usize,
    left: usize,
}

impl<'a> Iterator for Protocols<'a> {
    type Item = Proto<'a>;
    fn next(&mut self) -> Option<Proto<'a>> {
        if self.left == 0 {
            return None;
        }
        let p = Proto::read(self.bytes, self.at)?;
        self.at += p.bytes.len();
        self.left -= 1;
        Some(p)
    }
}

pub fn str_in(strings: &[u8], s: Str) -> Option<&str> {
    core::str::from_utf8(get(strings, s.off as usize, s.len as usize)?).ok()
}

/// The canonical SHA-256 of a protocol: its record with each string replaced
/// by its length (u16) and bytes, and reserved bytes left out, so the hash
/// doesn't depend on where a file keeps its strings.
pub fn proto_hash(strings: &[u8], p: &Proto) -> [u8; 32] {
    let mut h = Sha256::new();
    let put_str = |h: &mut Sha256, s: Str| {
        let b = get(strings, s.off as usize, s.len as usize).unwrap_or(&[]);
        h.update(&(b.len() as u16).to_le_bytes());
        h.update(b);
    };
    put_str(&mut h, p.name);
    put_str(&mut h, p.states);
    h.update(&p.nlabels.to_le_bytes());
    h.update(&p.nrules.to_le_bytes());
    for i in 0..p.nlabels as usize {
        let l = p.label(i);
        put_str(&mut h, l.name);
        h.update(&l.value.to_le_bytes());
    }
    for i in 0..p.nrules as usize {
        let r = p.rule(i);
        h.update(&[r.from]);
        h.update(&r.label.to_le_bytes());
        h.update(&[r.ops, r.right, r.to]);
    }
    h.finish()
}

// ---------------------------------------------------------------------------
// Validation (the spec's checks 1 to 8)
// ---------------------------------------------------------------------------

/// Check `b` against the format. On success, the image is safe to load:
/// every offset, size and reference in it has been checked.
pub fn validate(b: &[u8]) -> Result<Kx<'_>, Error> {
    use Error::*;
    let r16 = |at| u16_at(b, at).ok_or(TooShort);
    let r32 = |at| u32_at(b, at).ok_or(TooShort);

    // 1. Size.
    if b.len() < HEADER_SIZE {
        return Err(TooShort);
    }
    if b.len() > MAX_FILE {
        return Err(TooLong);
    }
    if r32(hdr::FILE_SIZE)? as usize != b.len() {
        return Err(FileSize);
    }

    // 2. Header fields.
    if b[..8] != MAGIC {
        return Err(Magic);
    }
    if r16(hdr::MAJOR)? != MAJOR {
        return Err(Version);
    }
    if r16(hdr::ARCH)? != ARCH_X86_64 {
        return Err(Arch);
    }
    if r16(hdr::HEADER_SIZE)? as usize != HEADER_SIZE {
        return Err(HeaderSize);
    }
    if r32(hdr::FLAGS)? != 0 {
        return Err(Flags);
    }

    // 3. Hash.
    if hash_image(b) != b[hdr::HASH..hdr::HASH + 32] {
        return Err(Hash);
    }

    // 4. Tables: in bounds, aligned, and (with segment data) disjoint.
    let mut tables = [(0u32, 0u32); 8];
    // Byte ranges claimed so far: the header, each table, each segment's data.
    let mut ranges = [(0u64, 0u64); 1 + 8 + MAX_SEGMENTS];
    let mut nranges = 0;
    ranges[0] = (0, HEADER_SIZE as u64);
    nranges += 1;
    for t in TABLES.into_iter().chain([Table::Requests]) {
        let (off, count) = if t == Table::Requests {
            (r32(hdr::REQUESTS)?, r16(hdr::REQUESTS_COUNT)? as u32)
        } else {
            (r32(hdr::TABLES + t as usize * 8)?, r32(hdr::TABLES + t as usize * 8 + 4)?)
        };
        tables[t as usize] = (off, count);
        if count == 0 {
            if off != 0 {
                return Err(EmptyTableOffset(t));
            }
            continue;
        }
        if off as usize % t.align() != 0 {
            return Err(TableAlign(t));
        }
        let len = if t == Table::Protocols {
            protocols_len(b, off as usize, count as usize).ok_or(ProtocolRecord)?
        } else {
            (count as u64).checked_mul(t.entry_size() as u64).ok_or(TableBounds(t))?
        };
        let end = off as u64 + len;
        if end > b.len() as u64 {
            return Err(TableBounds(t));
        }
        ranges[nranges] = (off as u64, end);
        nranges += 1;
    }
    let nseg = tables[Table::Segments as usize].1 as usize;
    if nseg == 0 || nseg > MAX_SEGMENTS {
        return Err(SegmentCount);
    }
    let kx = Kx {
        bytes: b,
        minor: r16(hdr::MINOR)?,
        image_size: r32(hdr::IMAGE_SIZE)?,
        entry: r32(hdr::ENTRY)?,
        stack_pages: r16(hdr::STACK_PAGES)?,
        tables,
    };
    for s in kx.segments() {
        if s.file_size > 0 {
            let end = s.file_offset as u64 + s.file_size as u64;
            if end > b.len() as u64 {
                return Err(SegmentFileBounds);
            }
            ranges[nranges] = (s.file_offset as u64, end);
            nranges += 1;
        }
    }
    let ranges = &mut ranges[..nranges];
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[1].0 < w[0].1) {
        return Err(Overlap);
    }

    // 5. Segments.
    let mut prev_end = 0u64;
    let mut exec = None;
    for s in kx.segments() {
        if s.addr % PAGE != 0 || s.mem_size % PAGE != 0 || s.file_offset % PAGE != 0 {
            return Err(SegmentAlign);
        }
        if s.mem_size == 0 {
            return Err(SegmentEmpty);
        }
        if s.file_size == 0 && s.file_offset != 0 {
            return Err(SegmentAlign);
        }
        if (s.addr as u64) < prev_end {
            return Err(SegmentOrder);
        }
        prev_end = s.end();
        if !matches!(s.perm, PERM_R | PERM_RX | PERM_RW) {
            return Err(SegmentPerm);
        }
        if s.file_size > s.mem_size {
            return Err(SegmentFileSize);
        }
        if s.perm == PERM_RX {
            if exec.is_some() {
                return Err(ExecSegments);
            }
            exec = Some(s);
        }
    }
    // 6 first, so that "past image_size" means a segment really is.
    if kx.image_size == 0 || kx.image_size % PAGE != 0 || kx.image_size > MAX_IMAGE {
        return Err(ImageSize);
    }
    if kx.stack_pages == 0 || kx.stack_pages > MAX_STACK_PAGES {
        return Err(StackPages);
    }
    if prev_end > kx.image_size as u64 {
        return Err(SegmentPastImage);
    }
    let exec = exec.ok_or(ExecSegments)?;
    if kx.entry < exec.addr || kx.entry as u64 >= exec.end() {
        return Err(Entry);
    }

    // 7. Relocations.
    let mut prev = None;
    for off in kx.relocs() {
        if prev.is_some_and(|p| off <= p) {
            return Err(RelocOrder);
        }
        prev = Some(off);
        let inside = kx.segments().any(|s| {
            s.perm != PERM_RX && off >= s.addr && off as u64 + 8 <= s.addr as u64 + s.file_size as u64
        });
        if !inside {
            return Err(RelocTarget);
        }
    }

    // 8. Manifest.
    let strings = {
        let (off, n) = tables[Table::Strings as usize];
        &b[off as usize..off as usize + n as usize]
    };
    let name_ok = |s: Str| str_in(strings, s).is_some_and(|x| !x.is_empty());
    let mut slots = 0u32;
    let mut take_slot = |slot: u8| {
        if slot == 0 || slot > MAX_SLOT {
            return Err(Slot);
        }
        if slots & 1 << slot != 0 {
            return Err(DuplicateSlot);
        }
        slots |= 1 << slot;
        Ok(())
    };
    for p in kx.protocols() {
        check_protocol(strings, &p)?;
    }
    for (i, p) in kx.protocols().enumerate() {
        let name = str_in(strings, p.name).unwrap_or("");
        if kx.protocols().skip(i + 1).any(|q| str_in(strings, q.name) == Some(name)) {
            return Err(DuplicateProtocol);
        }
    }
    for im in kx.imports() {
        take_slot(im.slot)?;
        if im.flags & !IMPORT_OPTIONAL != 0 {
            return Err(ImportFlags);
        }
        if im.rights & !RIGHTS_VALID != 0 {
            return Err(Rights);
        }
        if !name_ok(im.name) || !name_ok(im.protocol) {
            return Err(String);
        }
    }
    for (i, ex) in kx.exports().enumerate() {
        take_slot(ex.slot)?;
        if b[kx.at(Table::Exports, i) + 1..kx.at(Table::Exports, i) + 4] != [0; 3] {
            return Err(EntryReserved);
        }
        if !name_ok(ex.name) || !name_ok(ex.protocol) {
            return Err(String);
        }
        let want = str_in(strings, ex.protocol);
        if !kx.protocols().any(|p| str_in(strings, p.name) == want) {
            return Err(UnknownProtocol);
        }
    }
    for (i, r) in kx.resources().enumerate() {
        take_slot(r.slot)?;
        if b[kx.at(Table::Resources, i) + 2..kx.at(Table::Resources, i) + 4] != [0; 2] {
            return Err(EntryReserved);
        }
        let ok = match r.kind {
            RES_IRQ => r.a <= MAX_IRQ && r.b == 0,
            RES_IOPORTS => r.a <= r.b,
            RES_FRAMEBUFFER => r.a == 0 && r.b == 0,
            _ => return Err(ResourceKind),
        };
        if !ok {
            return Err(ResourceValue);
        }
    }
    let mut last = 0;
    for (i, q) in kx.requests().enumerate() {
        if b[kx.at(Table::Requests, i) + 2..kx.at(Table::Requests, i) + 4] != [0; 2] {
            return Err(EntryReserved);
        }
        let Some(p) = permission(q.id) else { return Err(Permission) };
        if q.id <= last {
            return Err(Permission);
        }
        last = q.id;
        let reason = str_in(strings, q.reason).ok_or(PermissionReason)?;
        if reason.len() > MAX_REASON || (p.asked && reason.is_empty()) {
            return Err(PermissionReason);
        }
    }
    Ok(kx)
}

/// Total bytes of `count` protocol records at `off`, if they fit in `b`.
fn protocols_len(b: &[u8], off: usize, count: usize) -> Option<u64> {
    let mut at = off;
    for _ in 0..count {
        at = at.checked_add(Proto::read(b, at)?.bytes.len())?;
    }
    Some((at - off) as u64)
}

fn check_protocol(strings: &[u8], p: &Proto) -> Result<(), Error> {
    use Error::*;
    let name = str_in(strings, p.name).ok_or(String)?;
    if name.is_empty() {
        return Err(String);
    }
    // States: 1 to 8 nonempty, unique names separated by commas.
    let states = str_in(strings, p.states).ok_or(String)?;
    let nstates = states.split(',').count();
    if states.is_empty() || nstates > MAX_STATES {
        return Err(ProtocolStates);
    }
    for (i, s) in states.split(',').enumerate() {
        if s.is_empty() || states.split(',').skip(i + 1).any(|t| t == s) {
            return Err(ProtocolStates);
        }
    }
    // Labels: unique names and values.
    let nl = p.nlabels as usize;
    if nl > MAX_LABELS {
        return Err(ProtocolLabels);
    }
    for i in 0..nl {
        let l = p.label(i);
        let ln = str_in(strings, l.name).ok_or(String)?;
        if ln.is_empty() || u16_at(p.bytes, PROTO_HEAD + i * PROTO_LABEL + 6) != Some(0) {
            return Err(ProtocolLabels);
        }
        for j in i + 1..nl {
            let m = p.label(j);
            if m.value == l.value || str_in(strings, m.name) == Some(ln) {
                return Err(ProtocolLabels);
            }
        }
    }
    // Rules.
    if p.nrules as usize > MAX_RULES {
        return Err(ProtocolRule);
    }
    for i in 0..p.nrules as usize {
        let r = p.rule(i);
        let at = PROTO_HEAD + nl * PROTO_LABEL + i * PROTO_RULE;
        let state_ok = |s: u8, special: u8| s == special || (s as usize) < nstates;
        let ops_ok = r.ops & !(OPS_CALL | OPS_SEND | OPS_REPLAY) == 0
            && r.ops & (OPS_CALL | OPS_SEND) != 0
            && (r.ops & OPS_REPLAY == 0 || r.ops & OPS_CALL != 0);
        let ok = state_ok(r.from, RULE_ANY)
            && state_ok(r.to, RULE_SAME)
            && (0..nl).any(|j| p.label(j).value == r.label)
            && ops_ok
            && (r.right == RULE_NO_RIGHT || (8..16).contains(&r.right))
            && u16_at(p.bytes, at + 6) == Some(0);
        if !ok {
            return Err(ProtocolRule);
        }
    }
    Ok(())
}

/// The SHA-256 of an image with its hash field taken as zero.
pub fn hash_image(b: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(&b[..hdr::HASH.min(b.len())]);
    if b.len() > hdr::HASH {
        h.update(&[0; 32]);
    }
    if b.len() > hdr::HASH + 32 {
        h.update(&b[hdr::HASH + 32..]);
    }
    h.finish()
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    nbuf: usize,
    total: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            nbuf: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.nbuf > 0 {
            let n = (64 - self.nbuf).min(data.len());
            self.buf[self.nbuf..self.nbuf + n].copy_from_slice(&data[..n]);
            self.nbuf += n;
            data = &data[n..];
            if self.nbuf < 64 {
                return;
            }
            let block = self.buf;
            self.block(&block);
            self.nbuf = 0;
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            self.block(block.try_into().expect("64 bytes"));
            data = rest;
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.nbuf = data.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.nbuf != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 32];
        for (o, s) in out.chunks_exact_mut(4).zip(self.state) {
            o.copy_from_slice(&s.to_be_bytes());
        }
        out
    }

    fn block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

/// SHA-256 of `data` in one call.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}
