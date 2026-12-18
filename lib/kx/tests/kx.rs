//! Tests for KX: the validator in `kx` (one case per check, and a fuzz
//! test), and `elf2kx` on kiln's real programs (built by `make kx`).

use kx::{Error, Image, Manifest, ProtocolDef, SegmentData, Table};

// ---------------------------------------------------------------------------
// A valid image to start from
// ---------------------------------------------------------------------------

fn pipe_protocol() -> ProtocolDef {
    ProtocolDef {
        name: "pipe".into(),
        states: vec!["idle".into(), "streaming".into()],
        labels: vec![("DATA".into(), 1), ("OPEN".into(), 2), ("END".into(), 3), ("CONNECT".into(), 4)],
        rules: vec![
            (0, 4, kx::OPS_CALL, 8, kx::RULE_SAME),
            (0, 2, kx::OPS_CALL, kx::RULE_NO_RIGHT, 1),
            (1, 1, kx::OPS_CALL, kx::RULE_NO_RIGHT, kx::RULE_SAME),
            (kx::RULE_ANY, 3, kx::OPS_CALL | kx::OPS_REPLAY, kx::RULE_NO_RIGHT, 0),
        ],
    }
}

fn manifest() -> Manifest {
    let mut m = Manifest::default();
    m.protocol(&pipe_protocol());
    m.import(1, "console", "console", 0b10010, false, [1, 2, 3, 4]);
    m.import(5, "wc", "pipe", 0b10010 | 1 << 8, true, [5, 6, 7, 8]);
    m.export(2, "upper", "pipe");
    m.resource(3, kx::RES_IRQ, 4, 0);
    m.resource(4, kx::RES_IOPORTS, 0x3F8, 0x3FF);
    m.request_all(&[("clock", ""), ("network", "to fetch pages")]).unwrap();
    m
}

/// Code, read-only data with two pointers, and data with one pointer and bss.
fn sample() -> Image {
    let mut ro = vec![0u8; 5000];
    ro[0..8].copy_from_slice(&0x10u64.to_le_bytes());
    ro[8..16].copy_from_slice(&0x3000u64.to_le_bytes());
    Image {
        segments: vec![
            SegmentData { addr: 0, mem_size: 0x1000, perm: kx::PERM_RX, data: vec![0x90; 100] },
            SegmentData { addr: 0x1000, mem_size: 0x2000, perm: kx::PERM_R, data: ro },
            SegmentData { addr: 0x3000, mem_size: 0x2000, perm: kx::PERM_RW, data: vec![7; 16] },
        ],
        relocs: vec![0x1000, 0x1008, 0x3000],
        entry: 0x10,
        image_size: 0x5000,
        stack_pages: 16,
        manifest: manifest(),
    }
}

fn check(img: &Image) -> Result<(), Error> {
    kx::validate(&img.write()).map(|_| ())
}

/// Change the written bytes, then fix the hash (so the change itself is what
/// the validator sees).
fn check_bytes(f: impl FnOnce(&mut Vec<u8>)) -> Result<(), Error> {
    let mut b = sample().write();
    f(&mut b);
    kx::rehash(&mut b);
    kx::validate(&b).map(|_| ())
}

fn table_loc(b: &[u8], t: Table) -> (usize, usize) {
    if t == Table::Requests {
        return (kx::u32_at(b, kx::hdr::REQUESTS).unwrap() as usize, kx::u16_at(b, kx::hdr::REQUESTS_COUNT).unwrap() as usize);
    }
    let at = kx::hdr::TABLES + t as usize * 8;
    (kx::u32_at(b, at).unwrap() as usize, kx::u32_at(b, at + 4).unwrap() as usize)
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------
// SHA-256
// ---------------------------------------------------------------------------

#[test]
fn sha256_vectors() {
    let h = |s: &[u8]| kx::hex(&kx::sha256(s));
    assert_eq!(h(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(h(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(
        h(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(h(&vec![b'a'; 1_000_000]), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    // Fed in uneven pieces, the hash is the same.
    let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
    let mut s = kx::Sha256::new();
    for piece in data.chunks(13) {
        s.update(piece);
    }
    assert_eq!(s.finish(), kx::sha256(&data));
}

// ---------------------------------------------------------------------------
// Valid images
// ---------------------------------------------------------------------------

#[test]
fn sample_is_valid_and_reads_back() {
    let b = sample().build().expect("valid");
    let k = kx::validate(&b).unwrap();
    assert_eq!((k.image_size, k.entry, k.stack_pages), (0x5000, 0x10, 16));
    let segs = kx::segments(&k);
    assert_eq!(segs.len(), 3);
    assert!(segs.iter().all(|s| s.file_offset % kx::PAGE == 0));
    assert_eq!(k.relocs().collect::<Vec<_>>(), vec![0x1000, 0x1008, 0x3000]);
    let im: Vec<_> = k.imports().collect();
    assert_eq!((im[0].slot, k.str(im[0].name), k.str(im[0].protocol)), (1, "console", "console"));
    assert_eq!(im[1].flags, kx::IMPORT_OPTIONAL);
    let ex: Vec<_> = k.exports().collect();
    assert_eq!((ex[0].slot, k.str(ex[0].name)), (2, "upper"));
    let p = k.protocol("pipe").expect("pipe");
    assert_eq!((k.str(p.states), p.nlabels, p.nrules), ("idle,streaming", 4, 4));
    assert_eq!(p.rule(3), kx::Rule { from: kx::RULE_ANY, label: 3, ops: 5, right: 0xFF, to: 0 });
    let r: Vec<_> = k.resources().collect();
    assert_eq!((r[1].kind, r[1].a, r[1].b), (kx::RES_IOPORTS, 0x3F8, 0x3FF));
    // Loading relocates exactly the three pointers.
    let a = kx::load(&k, 0x40_0000);
    let b2 = kx::load(&k, 0x1234_5000);
    let differ: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b2[i]).collect();
    assert!(differ.iter().all(|&i| [0x1000, 0x1008, 0x3000].iter().any(|&r| i >= r && i < r + 8)));
    assert_eq!(u64::from_le_bytes(a[0x1008..0x1010].try_into().unwrap()), 0x40_3000);
    assert_eq!(k.minor, 1);
    let q: Vec<_> = k.requests().collect();
    assert_eq!(q.iter().map(|q| (q.permission().name, k.str(q.reason))).collect::<Vec<_>>(), [("network", "to fetch pages"), ("clock", "")]);
    let text = kx::describe(&k);
    for want in ["slot  1  console", "slot  2  upper", "irq 4", "ports 0x3f8-0x3ff", "protocol pipe", "needs p0",
                 "network         asked   \"to fetch pages\"", "clock           listed"] {
        assert!(text.contains(want), "kxinfo output lacks {want:?}:\n{text}");
    }
}

#[test]
fn protocol_hash_ignores_string_layout() {
    let k1 = sample().build().unwrap();
    // The same protocol with other strings stored first.
    let mut m = Manifest::default();
    m.import(1, "zzz unrelated", "console", 0, false, [0; 4]);
    m.protocol(&pipe_protocol());
    m.export(2, "upper", "pipe");
    let k2 = Image { manifest: m, ..sample() }.build().unwrap();
    let (a, b) = (kx::validate(&k1).unwrap(), kx::validate(&k2).unwrap());
    let (pa, pb) = (a.protocol("pipe").unwrap(), b.protocol("pipe").unwrap());
    assert_ne!(pa.bytes, pb.bytes, "string offsets should differ");
    assert_eq!(a.proto_hash(&pa), b.proto_hash(&pb));
    // A different rule is a different protocol.
    let mut changed = pipe_protocol();
    changed.rules[1].4 = 0;
    let mut m = Manifest::default();
    m.protocol(&changed);
    let k3 = Image { manifest: m, ..sample() }.build().unwrap();
    let c = kx::validate(&k3).unwrap();
    assert_ne!(c.proto_hash(&c.protocol("pipe").unwrap()), a.proto_hash(&pa));
}

#[test]
fn manifest_blob_round_trips() {
    let m = manifest();
    assert_eq!(Manifest::from_blob(&m.to_blob()).unwrap(), m);
    assert!(Manifest::from_blob(b"KXM0").is_err());
    let mut blob = m.to_blob();
    blob.push(0);
    assert!(Manifest::from_blob(&blob).is_err());
    blob.truncate(30);
    assert!(Manifest::from_blob(&blob).is_err());
    // A 1.0 blob ("KXM1": no requests count) still reads.
    let mut old = manifest();
    old.requests.clear();
    let mut v1 = old.to_blob();
    v1[..4].copy_from_slice(b"KXM1");
    v1.drain(12..14);
    assert_eq!(Manifest::from_blob(&v1).unwrap(), old);
}

#[test]
fn permission_requests() {
    assert_eq!(kx::permission_id("network"), Some(1));
    assert_eq!(kx::permission(7).map(|p| p.name), Some("random"));
    assert!(kx::permission(0).is_none() && kx::permission(8).is_none());
    let mut m = Manifest::default();
    let err = |m: &mut Manifest, w: &[(&str, &str)]| m.request_all(w).unwrap_err();
    assert!(err(&mut m, &[("internet", "x")]).contains("no permission 'internet' (there are: network, documents"));
    assert!(err(&mut m, &[("disk", "a"), ("disk", "b")]).contains("asked for twice"));
    assert!(err(&mut m, &[("documents", " ")]).contains("needs a reason"));
    assert!(err(&mut m, &[("power", &"x".repeat(81))]).contains("longer than 80 bytes"));
    assert!(m.requests.is_empty(), "a refused list adds nothing");
    // Any order in; ascending out.
    m.request_all(&[("random", ""), ("start-programs", "to run your commands"), ("disk", "to read the disk")]).unwrap();
    let mut img = sample();
    img.manifest.requests = m.requests;
    img.manifest.strings.extend_from_slice(&m.strings);
    let mut want = Manifest::default();
    want.request_all(&[("random", ""), ("start-programs", "to run your commands"), ("disk", "to read the disk")]).unwrap();
    let k_bytes = Image { manifest: want, ..sample() }.build().unwrap();
    let k = kx::validate(&k_bytes).unwrap();
    assert_eq!(k.requests().map(|q| q.id).collect::<Vec<_>>(), [3, 4, 7]);
    // No requests: an empty table, as a 1.0 image has.
    let none = Image { manifest: Manifest::default(), ..sample() }.build().unwrap();
    assert_eq!(kx::validate(&none).unwrap().requests().count(), 0);
    assert_eq!(&none[kx::hdr::REQUESTS_COUNT..kx::hdr::REQUESTS + 4], &[0; 6]);
}

// ---------------------------------------------------------------------------
// One refusal per check
// ---------------------------------------------------------------------------

#[test]
fn check1_size() {
    let b = sample().write();
    assert!(matches!(kx::validate(&b[..100]), Err(Error::TooShort)));
    assert_eq!(check_bytes(|b| b.push(0)), Err(Error::FileSize));
    assert_eq!(check_bytes(|b| b.truncate(b.len() - 1)), Err(Error::FileSize));
    let big = vec![0u8; kx::MAX_FILE + 1];
    assert!(matches!(kx::validate(&big), Err(Error::TooLong)));
}

#[test]
fn check2_header() {
    assert_eq!(check_bytes(|b| b[1] = b'Y'), Err(Error::Magic));
    assert_eq!(check_bytes(|b| b[kx::hdr::MAJOR] = 2), Err(Error::Version));
    assert_eq!(check_bytes(|b| b[kx::hdr::MINOR] = 9), Ok(()), "a newer minor version is accepted");
    assert_eq!(check_bytes(|b| b[kx::hdr::ARCH] = 2), Err(Error::Arch));
    assert_eq!(check_bytes(|b| b[kx::hdr::HEADER_SIZE] = 64), Err(Error::HeaderSize));
    assert_eq!(check_bytes(|b| b[kx::hdr::FLAGS] = 1), Err(Error::Flags));
    // 1.0's reserved bytes are 1.1's permission table: an empty one, with an offset.
    let mut b = Image { manifest: Manifest::default(), ..sample() }.write();
    b[kx::hdr::REQUESTS + 3] = 1;
    kx::rehash(&mut b);
    assert_eq!(kx::validate(&b).map(|_| ()), Err(Error::EmptyTableOffset(Table::Requests)));
}

#[test]
fn check3_hash() {
    let mut b = sample().write();
    let last = b.len() - 1;
    b[last] ^= 1;
    assert!(matches!(kx::validate(&b), Err(Error::Hash)));
    let mut b = sample().write();
    b[kx::hdr::HASH] ^= 1;
    assert!(matches!(kx::validate(&b), Err(Error::Hash)));
}

#[test]
fn check4_tables() {
    let relocs = kx::hdr::TABLES + Table::Relocs as usize * 8;
    assert_eq!(check_bytes(|b| put32(b, relocs + 4, 1 << 30)), Err(Error::TableBounds(Table::Relocs)));
    assert_eq!(
        check_bytes(|b| {
            let off = kx::u32_at(b, relocs).unwrap();
            put32(b, relocs, off + 1)
        }),
        Err(Error::TableAlign(Table::Relocs))
    );
    let res = kx::hdr::TABLES + Table::Resources as usize * 8;
    assert_eq!(check_bytes(|b| put32(b, res + 4, 0)), Err(Error::EmptyTableOffset(Table::Resources)));
    // The strings moved into the header, and the imports onto the exports.
    let strings = kx::hdr::TABLES + Table::Strings as usize * 8;
    assert_eq!(check_bytes(|b| put32(b, strings, 64)), Err(Error::Overlap));
    assert_eq!(
        check_bytes(|b| {
            let (ex, _) = table_loc(b, Table::Exports);
            put32(b, kx::hdr::TABLES + Table::Imports as usize * 8, ex as u32)
        }),
        Err(Error::Overlap)
    );
    // A table inside segment data.
    assert_eq!(
        check_bytes(|b| {
            let len = b.len() as u32;
            put32(b, relocs, (len - 4096) & !3)
        }),
        Err(Error::Overlap)
    );
}

#[test]
fn check5_segments() {
    let mut i = sample();
    i.segments.clear();
    assert_eq!(check(&i), Err(Error::SegmentCount));
    let mut i = sample();
    i.segments = (0..9).map(|n| SegmentData { addr: n * 0x1000, mem_size: 0x1000, perm: kx::PERM_R, data: vec![] }).collect();
    i.image_size = 0x9000;
    assert_eq!(check(&i), Err(Error::SegmentCount));
    let mut i = sample();
    i.segments[1].addr = 0x1001;
    assert_eq!(check(&i), Err(Error::SegmentAlign));
    let mut i = sample();
    i.segments[2].mem_size = 0x1800;
    assert_eq!(check(&i), Err(Error::SegmentAlign));
    let mut i = sample();
    i.segments[2].mem_size = 0;
    i.segments[2].data.clear();
    i.relocs.pop();
    assert_eq!(check(&i), Err(Error::SegmentEmpty));
    let mut i = sample();
    i.segments.swap(1, 2);
    assert_eq!(check(&i), Err(Error::SegmentOrder));
    let mut i = sample();
    i.segments[1].mem_size = 0x3000; // runs into the data segment
    assert_eq!(check(&i), Err(Error::SegmentOrder));
    for perm in [0, 4, 7] {
        let mut i = sample();
        i.segments[2].perm = perm;
        assert_eq!(check(&i), Err(Error::SegmentPerm), "perm {perm}");
    }
    let mut i = sample();
    i.segments[2].data = vec![0; 0x2001];
    assert_eq!(check(&i), Err(Error::SegmentFileSize));
    // A file_size that runs past the end of the file.
    assert_eq!(
        check_bytes(|b| {
            let (segs, _) = table_loc(b, Table::Segments);
            let at = segs + 2 * kx::SEGMENT_SIZE + 12;
            let w = kx::u32_at(b, at).unwrap() & 0xFF00_0000 | 0x1F00;
            put32(b, at, w)
        }),
        Err(Error::SegmentFileBounds)
    );
    // A file_offset not on a page.
    assert_eq!(
        check_bytes(|b| {
            let (segs, _) = table_loc(b, Table::Segments);
            let at = segs + 8;
            let v = kx::u32_at(b, at).unwrap();
            put32(b, at, v + 8)
        }),
        Err(Error::SegmentAlign)
    );
    let mut i = sample();
    i.image_size = 0x4000;
    assert_eq!(check(&i), Err(Error::SegmentPastImage));
    let mut i = sample();
    i.segments[1].perm = kx::PERM_RX;
    i.relocs.retain(|&r| r >= 0x3000);
    assert_eq!(check(&i), Err(Error::ExecSegments));
    let mut i = sample();
    i.segments[0].perm = kx::PERM_R;
    assert_eq!(check(&i), Err(Error::ExecSegments));
    let mut i = sample();
    i.entry = 0x1000;
    assert_eq!(check(&i), Err(Error::Entry));
}

#[test]
fn check6_sizes() {
    for size in [0, 0x5001, kx::MAX_IMAGE + kx::PAGE] {
        let mut i = sample();
        i.image_size = size;
        assert_eq!(check(&i), Err(Error::ImageSize), "image_size {size:#x}");
    }
    for pages in [0, 257] {
        let mut i = sample();
        i.stack_pages = pages;
        assert_eq!(check(&i), Err(Error::StackPages), "stack_pages {pages}");
    }
    let mut i = sample();
    i.stack_pages = 256;
    assert_eq!(check(&i), Ok(()));
}

#[test]
fn check7_relocations() {
    let mut i = sample();
    i.relocs = vec![0x1008, 0x1000, 0x3000];
    assert_eq!(check(&i), Err(Error::RelocOrder));
    let mut i = sample();
    i.relocs = vec![0x1000, 0x1000];
    assert_eq!(check(&i), Err(Error::RelocOrder));
    for at in [0x8, 0x3009, 0x4000, 0x2390, 0x5000, u32::MAX - 4] {
        let mut i = sample();
        i.relocs = vec![at];
        assert_eq!(check(&i), Err(Error::RelocTarget), "relocation at {at:#x}");
    }
}

/// Change byte `k` of the first entry of table `t`.
fn poke(t: Table, entry: usize, k: usize, v: u8) -> Result<(), Error> {
    check_bytes(|b| {
        let (off, _) = table_loc(b, t);
        b[off + entry * t.entry_size() + k] = v;
    })
}

#[test]
fn check8_requests() {
    // sample(): network (1, "to fetch pages"), then clock (6, no reason).
    assert_eq!(poke(Table::Requests, 0, 2, 1), Err(Error::EntryReserved));
    assert_eq!(poke(Table::Requests, 0, 0, 0), Err(Error::Permission), "no permission 0");
    assert_eq!(poke(Table::Requests, 1, 0, 8), Err(Error::Permission), "no permission 8");
    assert_eq!(poke(Table::Requests, 0, 0, 6), Err(Error::Permission), "a repeat");
    assert_eq!(poke(Table::Requests, 0, 0, 7), Err(Error::Permission), "out of order");
    assert_eq!(poke(Table::Requests, 0, 0, 5), Ok(()), "power, with the same reason");
    assert_eq!(poke(Table::Requests, 0, 6, 0), Err(Error::PermissionReason), "an asked one without a reason");
    assert_eq!(poke(Table::Requests, 0, 6, 81), Err(Error::PermissionReason), "a reason too long");
    assert_eq!(poke(Table::Requests, 1, 6, 3), Ok(()), "a listed one may give a reason");
    assert_eq!(check_bytes(|b| b[kx::hdr::REQUESTS_COUNT + 1] = 0xFF), Err(Error::TableBounds(Table::Requests)));
    assert_eq!(check_bytes(|b| { let v = kx::u32_at(b, kx::hdr::REQUESTS).unwrap() + 2; put32(b, kx::hdr::REQUESTS, v) }),
               Err(Error::TableAlign(Table::Requests)));
}

#[test]
fn check8_manifest() {
    assert_eq!(poke(Table::Imports, 0, 0, 0), Err(Error::Slot));
    assert_eq!(poke(Table::Imports, 0, 0, 32), Err(Error::Slot));
    assert_eq!(poke(Table::Exports, 0, 0, 1), Err(Error::DuplicateSlot));
    assert_eq!(poke(Table::Resources, 1, 1, 3), Err(Error::DuplicateSlot));
    assert_eq!(poke(Table::Imports, 0, 1, 2), Err(Error::ImportFlags));
    assert_eq!(poke(Table::Imports, 0, 2, 0x40), Err(Error::Rights));
    assert_eq!(poke(Table::Imports, 0, 5, 0xFF), Err(Error::String)); // name offset past the table
    assert_eq!(poke(Table::Imports, 0, 6, 0), Err(Error::String)); // empty name
    assert_eq!(poke(Table::Exports, 0, 2, 1), Err(Error::EntryReserved));
    assert_eq!(poke(Table::Resources, 0, 3, 1), Err(Error::EntryReserved));
    assert_eq!(poke(Table::Resources, 0, 0, 9), Err(Error::ResourceKind));
    assert_eq!(poke(Table::Resources, 0, 4, 16), Err(Error::ResourceValue)); // irq 16
    assert_eq!(poke(Table::Resources, 1, 5, 0xFF), Err(Error::ResourceValue)); // first port 0xFFF8 > last
    // Invalid UTF-8 in the strings.
    assert_eq!(
        check_bytes(|b| {
            let (off, _) = table_loc(b, Table::Strings);
            b[off] = 0xFF
        }),
        Err(Error::String)
    );

    let proto = |f: &dyn Fn(&mut ProtocolDef)| {
        let mut p = pipe_protocol();
        f(&mut p);
        let mut m = Manifest::default();
        m.protocol(&p);
        m.export(2, "upper", "pipe");
        check(&Image { manifest: m, ..sample() })
    };
    assert_eq!(proto(&|_| {}), Ok(()));
    assert_eq!(proto(&|p| p.states = vec!["a".into(), "a".into()]), Err(Error::ProtocolStates));
    assert_eq!(proto(&|p| p.states = vec!["a".into(), "".into()]), Err(Error::ProtocolStates));
    assert_eq!(proto(&|p| p.states = (0..9).map(|i| format!("s{i}")).collect()), Err(Error::ProtocolStates));
    assert_eq!(proto(&|p| p.labels[1].1 = 1), Err(Error::ProtocolLabels));
    assert_eq!(proto(&|p| p.labels[1].0 = "DATA".into()), Err(Error::ProtocolLabels));
    assert_eq!(
        proto(&|p| p.labels = (0..33).map(|i| (format!("L{i}"), i)).collect()),
        Err(Error::ProtocolLabels)
    );
    assert_eq!(proto(&|p| p.rules[0].1 = 9), Err(Error::ProtocolRule)); // undefined label
    assert_eq!(proto(&|p| p.rules[0].0 = 2), Err(Error::ProtocolRule)); // undefined from-state
    assert_eq!(proto(&|p| p.rules[0].4 = 5), Err(Error::ProtocolRule)); // undefined to-state
    assert_eq!(proto(&|p| p.rules[0].2 = 0), Err(Error::ProtocolRule)); // neither call nor send
    assert_eq!(proto(&|p| p.rules[0].2 = kx::OPS_SEND | kx::OPS_REPLAY), Err(Error::ProtocolRule));
    assert_eq!(proto(&|p| p.rules[0].2 = 8 | kx::OPS_CALL), Err(Error::ProtocolRule));
    assert_eq!(proto(&|p| p.rules[0].3 = 3), Err(Error::ProtocolRule)); // not a protocol right
    assert_eq!(proto(&|p| p.rules = vec![(0, 1, 1, 0xFF, 0xFF); 65]), Err(Error::ProtocolRule));

    let mut m = Manifest::default();
    m.protocol(&pipe_protocol());
    m.protocol(&pipe_protocol());
    assert_eq!(check(&Image { manifest: m, ..sample() }), Err(Error::DuplicateProtocol));
    let mut m = Manifest::default();
    m.export(2, "upper", "pipe");
    assert_eq!(check(&Image { manifest: m, ..sample() }), Err(Error::UnknownProtocol));
    // A protocol record whose label count runs it past its table.
    assert!(check_bytes(|b| {
        let (off, _) = table_loc(b, Table::Protocols);
        b[off + 8] = 0xFF;
        b[off + 9] = 0x7F;
    })
    .is_err());
}

// ---------------------------------------------------------------------------
// Fuzzing: the validator never panics, and what it accepts is safe to load
// ---------------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Use everything a loader would read from an accepted image. The accessors
/// index without further checks, so a hole in validation panics here.
fn exercise(b: &[u8]) -> bool {
    match kx::validate(b) {
        Ok(k) => {
            let _ = kx::load(&k, 0x40_0000);
            let _ = kx::describe(&k);
            for p in k.protocols() {
                let _ = k.proto_hash(&p);
            }
            true
        }
        Err(_) => false,
    }
}

fn fuzz(seed: &[u8], rng: &mut Rng, rounds: usize) -> usize {
    let mut accepted = 0;
    // Header and table bytes matter most: aim three quarters of the
    // mutations there.
    let hot = {
        let k = kx::validate(seed).unwrap();
        let first_data = k.segments().filter(|s| s.file_size > 0).map(|s| s.file_offset as usize).min().unwrap();
        first_data.min(seed.len())
    };
    for _ in 0..rounds {
        let mut b = seed.to_vec();
        for _ in 0..1 + rng.below(4) {
            let at = if rng.below(4) > 0 { rng.below(hot) } else { rng.below(b.len()) };
            match rng.below(4) {
                0 => b[at] ^= 1 << rng.below(8),
                1 => b[at] = rng.next() as u8,
                2 => b[at] = [0, 0xFF, 1, 0x7F, 0x80][rng.below(5)],
                _ => {
                    let at = at & !3;
                    if at + 4 <= b.len() {
                        let v = [0u32, 1, 4096, u32::MAX, 0x8000_0000, b.len() as u32][rng.below(6)];
                        put32(&mut b, at, v);
                    }
                }
            }
        }
        match rng.below(10) {
            0 => b.truncate(rng.below(b.len() + 1)),
            1 => b.extend((0..rng.below(64)).map(|_| rng.next() as u8)),
            _ => {}
        }
        if rng.below(8) > 0 {
            kx::rehash(&mut b); // most of the time, get past the hash check
        }
        accepted += exercise(&b) as usize;
    }
    accepted
}

#[test]
fn fuzz_validator() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let seed = sample().build().unwrap();
    let accepted = fuzz(&seed, &mut rng, 200_000);
    // Some mutations are harmless (a minor version, a byte of code), so a
    // validator that refused everything would also be wrong.
    assert!(accepted > 1000, "only {accepted} mutated images were accepted");
    // Random garbage, with a valid hash.
    for _ in 0..20_000 {
        let n = rng.below(512);
        let mut b: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        if n >= 8 && rng.below(2) == 0 {
            b[..8].copy_from_slice(&kx::MAGIC);
        }
        kx::rehash(&mut b);
        exercise(&b);
    }
}

// ---------------------------------------------------------------------------
// kiln's programs
// ---------------------------------------------------------------------------

const PROGRAMS: [&str; 5] = ["console", "ping", "glaze", "filter", "wasm"];

fn pie_dir() -> std::path::PathBuf {
    let dir = std::env::var("KX_PIE_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release")
    });
    assert!(dir.join("glaze").exists(), "{} has no user programs: run `make user` first", dir.display());
    dir
}

fn no_manifest() -> kx::Options {
    kx::Options { allow_no_manifest: true, ..kx::Options::default() }
}

#[test]
fn programs_convert_and_load_like_the_elf() {
    for name in PROGRAMS {
        let elf = std::fs::read(pie_dir().join(name)).unwrap();
        let img = kx::elf2kx(&elf, &no_manifest()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let k = kx::validate(&img).unwrap();
        assert!(k.count(Table::Relocs) > 0, "{name} has no relocations: is it really position-independent?");
        let execs = k.segments().filter(|s| s.perm == kx::PERM_RX).count();
        assert_eq!(execs, 1, "{name}");
        // Loaded at two different bases, the KX image and the ELF file (with
        // its relocations applied the ELF way) give the same memory.
        for base in [0x40_0000u64, 0x2A5_7000] {
            let want = kx::load_elf(&elf, base).unwrap();
            assert!(kx::load(&k, base) == want, "{name} at {base:#x}: KX and ELF loads differ");
        }
        // Fuzz a real image a little, too.
        let mut rng = Rng(name.len() as u64 * 0x1234_5678_9ABC_DEF1 + 1);
        fuzz(&img, &mut rng, 5_000);
    }
}

#[test]
fn programs_take_a_manifest() {
    let elf = std::fs::read(pie_dir().join("filter")).unwrap();
    let opts = kx::Options { manifest: Some(manifest()), stack_pages: 32, ..kx::Options::default() };
    let k_bytes = kx::elf2kx(&elf, &opts).unwrap();
    let k = kx::validate(&k_bytes).unwrap();
    assert_eq!(k.stack_pages, 32);
    assert_eq!(k.imports().count(), 2);
    assert_eq!(k.str(k.exports().next().unwrap().protocol), "pipe");
}

#[test]
fn programs_carry_their_permissions() {
    // fetch's Cargo.toml asks for network and random: build-support put
    // them in its ELF file's .kx.manifest section.
    let elf = std::fs::read(pie_dir().join("fetch")).unwrap();
    let k_bytes = kx::elf2kx(&elf, &kx::Options::default()).expect("fetch has a manifest");
    let k = kx::validate(&k_bytes).unwrap();
    let q: Vec<_> = k.requests().map(|q| (q.permission().name, k.str(q.reason))).collect();
    assert_eq!(q, [("network", "to get the pages you ask for"), ("random", "")]);
    // A program without the table has no section.
    let ping = std::fs::read(pie_dir().join("ping")).unwrap();
    assert!(kx::elf2kx(&ping, &kx::Options::default()).unwrap_err().contains("no .kx.manifest"));
}

#[test]
fn elf2kx_refusals() {
    let elf = std::fs::read(pie_dir().join("ping")).unwrap();
    let err = |b: &[u8], opts: &kx::Options| kx::elf2kx(b, opts).unwrap_err();
    assert!(err(&elf, &kx::Options::default()).contains("no .kx.manifest"));
    // A fixed-address executable (e_type ET_EXEC).
    let mut fixed = elf.clone();
    fixed[0x10] = 2;
    assert!(err(&fixed, &no_manifest()).contains("ET_EXEC"));
    // Make the code segment writable as well as executable.
    let phoff = kx::u64_at(&elf, 0x20).unwrap() as usize;
    let (phentsize, phnum) = (kx::u16_at(&elf, 0x36).unwrap() as usize, kx::u16_at(&elf, 0x38).unwrap() as usize);
    let text = (0..phnum)
        .map(|i| phoff + i * phentsize)
        .find(|&p| kx::u32_at(&elf, p) == Some(1) && kx::u32_at(&elf, p + 4).unwrap() & 1 != 0)
        .unwrap();
    let mut wx = elf.clone();
    put32(&mut wx, text + 4, 7);
    assert!(err(&wx, &no_manifest()).contains("writable and executable"));
    // Move the second segment off its page.
    let second = (0..phnum).map(|i| phoff + i * phentsize).filter(|&p| kx::u32_at(&elf, p) == Some(1)).nth(1).unwrap();
    let mut shared = elf.clone();
    let v = kx::u64_at(&shared, second + 16).unwrap() + 0x10;
    shared[second + 16..second + 24].copy_from_slice(&v.to_le_bytes());
    assert!(err(&shared, &no_manifest()).contains("doesn't start on a page"));
    // Not an ELF file at all.
    assert!(err(b"hello", &no_manifest()).contains("not a 64-bit"));
}
