//! Tests for tpk: packages written and read back, each of the reader's
//! checks, versions, the index, install records, and planning installs.

use kx::{Image, SegmentData};
use tpk::*;

fn program(fill: u8) -> Vec<u8> {
    Image {
        segments: vec![SegmentData { addr: 0, mem_size: 0x1000, perm: kx::PERM_RX, data: vec![fill; 64] }],
        relocs: vec![],
        entry: 0,
        image_size: 0x1000,
        stack_pages: 4,
        manifest: Default::default(),
    }
    .write()
}

fn meta(text: &str) -> Meta {
    Meta::parse(text).unwrap()
}

fn hello_meta() -> Meta {
    meta("name: hello\nversion: 1.2.0\ndescription: Says hello\ndepends: greet (>= 1.0), fonts\napp: Hello | hello | 200 80\n")
}

fn hello_files() -> Vec<NewFile> {
    vec![
        NewFile { path: "share/hello/greeting.txt".into(), kind: KIND_DATA, data: b"hi\n".to_vec() },
        NewFile { path: "bin/hello.kx".into(), kind: KIND_PROGRAM, data: program(0x90) },
    ]
}

fn hello() -> Vec<u8> {
    write(&hello_meta(), hello_files()).unwrap()
}

/// `b` changed by `f`, with the header's hash made right again, so a
/// check after the hash is what fails.
fn rehash(mut b: Vec<u8>, f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    f(&mut b);
    let h = sha256(&b[HEADER_SIZE..]);
    b[hdr::HASH..hdr::HASH + 32].copy_from_slice(&h);
    b
}

fn fails(b: &[u8], msg: &str) {
    match read(b) {
        Ok(_) => panic!("accepted; expected '{}'", msg),
        Err(e) => assert!(e.0.contains(msg), "'{}' doesn't say '{}'", e, msg),
    }
}

fn put32(b: &mut [u8], at: usize, v: usize) {
    b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}

#[test]
fn writes_and_reads_back() {
    let b = hello();
    let p = read(&b).unwrap();
    assert_eq!(p.meta, hello_meta());
    assert_eq!(p.files.len(), 2);
    // Sorted by path.
    assert_eq!(p.files[0].path, "bin/hello.kx");
    assert_eq!(p.files[0].kind, KIND_PROGRAM);
    assert_eq!(p.files[1].path, "share/hello/greeting.txt");
    assert_eq!(p.files[1].data, b"hi\n");
    assert_eq!(p.sha256, sha256(&b));
    assert_eq!(p.meta.file_name(), "hello-1.2.0.tpk");
    // An empty package is fine too.
    let m = meta("name: empty\nversion: 1\ndescription: Nothing\n");
    assert!(read(&write(&m, vec![]).unwrap()).unwrap().files.is_empty());
}

#[test]
fn check1_2_header_and_size() {
    let b = hello();
    fails(&b[..40], "shorter than");
    fails(&[b"notatpkg".as_slice(), &b[8..]].concat(), "bad magic");
    let mut x = b.clone();
    x[hdr::MAJOR] = 2;
    fails(&x, "format version 2");
    let mut x = b.clone();
    put32(&mut x, hdr::HEADER_SIZE, 128);
    fails(&x, "header_size");
    fails(&b[..b.len() - 1], "file_size says");
    let mut x = b.clone();
    x.push(0);
    fails(&x, "file_size says");
    // A higher minor is accepted.
    let mut x = b.clone();
    x[hdr::MINOR] = 9;
    read(&x).unwrap();
}

#[test]
fn check3_sections() {
    for field in [hdr::META_OFF, hdr::META_LEN, hdr::FILES_OFF, hdr::NAMES_OFF, hdr::NAMES_LEN, hdr::DATA_OFF] {
        let x = rehash(hello(), |b| {
            let v = u32::from_le_bytes(b[field..field + 4].try_into().unwrap()) as usize;
            put32(b, field, v + 1);
        });
        fails(&x, "out of place");
    }
    let x = rehash(hello(), |b| put32(b, hdr::FILE_COUNT, 3));
    fails(&x, "out of place");
    let x = rehash(hello(), |b| put32(b, hdr::DATA_OFF, 0xFFFF_FFFF));
    fails(&x, "out of place");
}

#[test]
fn check4_hash() {
    let mut b = hello();
    let n = b.len();
    b[n - 1] ^= 1;
    fails(&b, "SHA-256 mismatch (damaged");
}

#[test]
fn check5_metadata() {
    for (text, msg) in [
        ("version: 1\ndescription: x\n", "no name"),
        ("name: a\ndescription: x\n", "no version"),
        ("name: a\nversion: 1\n", "no description"),
        ("name: Hello\nversion: 1\ndescription: x\n", "bad package name"),
        ("name: 9a\nversion: 1\ndescription: x\n", "bad package name"),
        ("name: a\nversion: 1.x\ndescription: x\n", "bad version"),
        ("name: a\nversion: 1.2.3.4.5\ndescription: x\n", "bad version"),
        ("name: a\nversion: 70000\ndescription: x\n", "past 65535"),
        ("name: a\nversion: 1\ndescription: x\ndepends: b (> 1)\n", "only (>= version)"),
        ("name: a\nversion: 1\ndescription: x\ndepends: a\n", "depends on itself"),
        ("name: a\nversion: 1\ndescription: x\napp: Only\n", "bad app"),
    ] {
        match Meta::parse(text) {
            Ok(_) => panic!("accepted {:?}", text),
            Err(e) => assert!(e.0.contains(msg), "{:?}: '{}' doesn't say '{}'", text, e, msg),
        }
    }
    let long = format!("name: a\nversion: 1\ndescription: {}\n", "x".repeat(81));
    assert!(Meta::parse(&long).is_err());
    // Unknown keys are kept out of the way.
    let m = meta("name: a\nversion: 1\nlicense: MIT\ndescription: x\n");
    assert_eq!(m.text(), "name: a\nversion: 1\ndescription: x\n");
}

#[test]
fn check6_paths_and_entries() {
    for (path, kind) in [
        ("bin/hello", KIND_PROGRAM),
        ("bin/sub/hello.kx", KIND_PROGRAM),
        ("etc/hello.kx", KIND_PROGRAM),
        ("bin/.kx", KIND_PROGRAM),
        ("share/other/x", KIND_DATA),
        ("share/hello", KIND_DATA),
        ("share/hello/../x", KIND_DATA),
        ("share/hello//x", KIND_DATA),
        ("/share/hello/x", KIND_DATA),
        ("share/hello/a b", KIND_DATA),
        ("bin/hello.kx", KIND_DATA),
        ("bin/hello.kx", 3),
    ] {
        assert!(check_path(path, kind, "hello").is_err(), "{} accepted", path);
    }
    check_path("share/hello/a/b.c_d-e", KIND_DATA, "hello").unwrap();
    // A package's writer refuses what its reader would.
    let bad = vec![NewFile { path: "etc/init".into(), kind: KIND_DATA, data: vec![] }];
    assert!(write(&meta("name: hello\nversion: 1\ndescription: x\n"), bad).is_err());
    // Two files with one path.
    let twice = vec![
        NewFile { path: "share/hello/a".into(), kind: KIND_DATA, data: vec![1] },
        NewFile { path: "share/hello/a".into(), kind: KIND_DATA, data: vec![2] },
    ];
    assert!(write(&meta("name: hello\nversion: 1\ndescription: x\n"), twice).unwrap_err().0.contains("the same"));
    // Data offsets that don't chain: point the second entry's data back at 0.
    let b = hello();
    let files_off = u32::from_le_bytes(b[hdr::FILES_OFF..hdr::FILES_OFF + 4].try_into().unwrap()) as usize;
    let x = rehash(b.clone(), |b| put32(b, files_off + ENTRY_SIZE + 8, 0));
    fails(&x, "isn't right after");
    // A path running past the names.
    let x = rehash(b.clone(), |b| b[files_off + 4] = 200);
    fails(&x, "past the names");
    // A reserved byte.
    let x = rehash(b, |b| b[files_off + 7] = 1);
    fails(&x, "reserved");
}

#[test]
fn check7_file_hashes_and_programs() {
    let b = hello();
    // The last byte is the greeting's: change it and fix the header's
    // hash, so the file's own hash catches it.
    let x = rehash(b.clone(), |b| {
        let n = b.len();
        b[n - 2] ^= 1;
    });
    fails(&x, "share/hello/greeting.txt': SHA-256 mismatch");
    // A program that isn't a KX image.
    let m = meta("name: hello\nversion: 1\ndescription: x\n");
    let e = write(&m, vec![NewFile { path: "bin/hello.kx".into(), kind: KIND_PROGRAM, data: b"#!/bin/sh\n".to_vec() }]).unwrap_err();
    assert!(e.0.contains("not a valid program"), "{}", e);
}

#[test]
fn check8_apps() {
    let m = meta("name: hello\nversion: 1\ndescription: x\napp: Hi | other\n");
    let e = write(&m, vec![NewFile { path: "bin/hello.kx".into(), kind: KIND_PROGRAM, data: program(1) }]).unwrap_err();
    assert!(e.0.contains("bin/other.kx"), "{}", e);
    let a = App::parse("Hi | hello | 1 2").unwrap();
    assert_eq!((a.title.as_str(), a.program.as_str(), a.args.as_str()), ("Hi", "hello", "1 2"));
    assert!(App::parse("Two words | hello").is_err());
}

#[test]
fn reader_never_panics() {
    // Every truncation, and every single-byte change of a small package.
    let b = hello();
    for n in 0..b.len() {
        let _ = read(&b[..n]);
    }
    for i in 0..b.len() {
        for v in [0u8, 1, 0x7f, 0xff] {
            let mut x = b.clone();
            x[i] = v;
            let _ = read(&x);
            let _ = read(&rehash(x, |_| {}));
        }
    }
}

#[test]
fn versions() {
    let v = |s| Version::parse(s).unwrap();
    assert!(v("1.2") == v("1.2.0"));
    assert!(v("1.2") < v("1.10"));
    assert!(v("2") > v("1.65535.65535.65535"));
    assert_eq!(v("1.02").to_string(), "1.2");
    assert_eq!(v("0.9.3").to_string(), "0.9.3");
    for bad in ["", "1.", ".1", "1..2", "-1", "1.2.3.4.5", "a"] {
        assert!(Version::parse(bad).is_err(), "{:?}", bad);
    }
    let d = Dep::parse("greet (>= 1.0)").unwrap();
    assert!(d.allows(v("1")) && d.allows(v("1.5")) && !d.allows(v("0.9")));
    assert_eq!(d.to_string(), "greet (>= 1.0)");
    assert!(Dep::parse("greet").unwrap().allows(v("0")));
}

fn offer(text: &str) -> Offer {
    let meta = meta(text);
    Offer { file: format!("packages/{}", meta.file_name()), meta, size: 10, sha256: [7; 32], asks: vec![] }
}

#[test]
fn index_carries_what_programs_ask_for() {
    let mut o = offer("name: a\nversion: 1\ndescription: A\n");
    o.asks = vec![Ask { program: "a".into(), permissions: vec!["network".into(), "documents".into()] }];
    let text = write_index(&[o.clone()]);
    assert!(text.contains("asks: a: network, documents\n"));
    assert_eq!(read_index(&text).unwrap(), vec![o]);
    assert!(read_index(&text.replace("documents", "teleport")).is_err());
    assert!(read_index(&text.replace("asks: a:", "asks: ")).is_err());
}

#[test]
fn index_round_trips() {
    let offers = vec![offer("name: a\nversion: 1\ndescription: A\ndepends: b\n"), offer("name: b\nversion: 2.1\ndescription: B\napp: B | b\n")];
    let text = write_index(&offers);
    assert!(text.starts_with("tpkg-index 1\n\nname: a\n"));
    assert_eq!(read_index(&text).unwrap(), offers);
    assert!(read_index("name: a\n").is_err());
    assert_eq!(read_index("tpkg-index 1\n").unwrap(), vec![]);
    let twice = write_index(&[offers[0].clone(), offers[0].clone()]);
    assert!(read_index(&twice).unwrap_err().0.contains("twice"));
    let bad = text.replace("packages/a-1.tpk", "../a-1.tpk");
    assert!(read_index(&bad).is_err());
}

#[test]
fn records_round_trip() {
    let r = Record {
        meta: hello_meta(),
        explicit: false,
        package_sha256: [3; 32],
        files: vec![("bin/hello.kx".into(), [1; 32]), ("share/hello/greeting.txt".into(), [2; 32])],
        removing: vec!["share/hello/old.txt".into()],
    };
    assert!(r.text().ends_with("removing: share/hello/old.txt\n"));
    assert_eq!(Record::parse(&r.text()).unwrap(), r);
    assert!(Record::parse(&r.text().replace("bin/hello.kx", "../etc/init")).is_err());
    assert!(Record::parse(&r.text().replace("share/hello/old.txt", "share/other/old.txt")).is_err());
}

fn record(text: &str) -> Record {
    Record { meta: meta(text), explicit: true, package_sha256: [0; 32], files: vec![], removing: vec![] }
}

fn names(p: &[&Offer]) -> Vec<String> {
    p.iter().map(|o| format!("{}-{}", o.meta.name, o.meta.version)).collect()
}

#[test]
fn planning() {
    let offers = vec![
        offer("name: app\nversion: 1\ndescription: x\ndepends: lib (>= 2), util\n"),
        offer("name: lib\nversion: 1\ndescription: x\n"),
        offer("name: lib\nversion: 2.1\ndescription: x\ndepends: util\n"),
        offer("name: lib\nversion: 2.0\ndescription: x\n"),
        offer("name: util\nversion: 3\ndescription: x\n"),
        offer("name: loop-a\nversion: 1\ndescription: x\ndepends: loop-b\n"),
        offer("name: loop-b\nversion: 1\ndescription: x\ndepends: loop-a\n"),
        offer("name: broken\nversion: 1\ndescription: x\ndepends: missing\n"),
        offer("name: picky\nversion: 1\ndescription: x\ndepends: util (>= 4)\n"),
    ];
    // Dependencies first, the highest versions, each once.
    assert_eq!(names(&plan(&offers, &[], "app").unwrap()), ["util-3", "lib-2.1", "app-1"]);
    // An installed dependency that is new enough stays.
    let have = [record("name: util\nversion: 3\ndescription: x\n")];
    assert_eq!(names(&plan(&offers, &have, "app").unwrap()), ["lib-2.1", "app-1"]);
    // One that is too old stops it.
    let old = [record("name: lib\nversion: 1\ndescription: x\n")];
    assert!(plan(&offers, &old, "app").unwrap_err().0.contains("lib 1 is installed"));
    assert!(plan(&offers, &have, "util").unwrap_err().0.contains("installed already"));
    assert!(plan(&offers, &[], "loop-a").unwrap_err().0.contains("cycle: loop-a -> loop-b -> loop-a"));
    assert!(plan(&offers, &[], "broken").unwrap_err().0.contains("broken needs missing"));
    assert!(plan(&offers, &[], "picky").unwrap_err().0.contains("util (>= 4)"));
    assert!(plan(&offers, &[], "nothing").unwrap_err().0.contains("no package 'nothing'"));
    // Removing.
    let inst = [record("name: app\nversion: 1\ndescription: x\ndepends: lib\n"), record("name: lib\nversion: 2\ndescription: x\n")];
    assert_eq!(needed_by(&inst, "lib"), ["app"]);
    assert!(needed_by(&inst, "app").is_empty());
}

#[test]
fn planning_upgrades() {
    let offers = vec![
        offer("name: app\nversion: 1\ndescription: x\ndepends: lib\n"),
        offer("name: app\nversion: 2\ndescription: x\ndepends: lib (>= 2), extra\n"),
        offer("name: lib\nversion: 1\ndescription: x\n"),
        offer("name: lib\nversion: 2\ndescription: x\n"),
        offer("name: lib\nversion: 3\ndescription: x\n"),
        offer("name: extra\nversion: 1\ndescription: x\n"),
        offer("name: same\nversion: 1\ndescription: x\n"),
        offer("name: gone-up\nversion: 2\ndescription: x\ndepends: nowhere\n"),
    ];
    let have = [
        record("name: app\nversion: 1\ndescription: x\ndepends: lib\n"),
        record("name: lib\nversion: 1\ndescription: x\n"),
        record("name: same\nversion: 1\ndescription: x\n"),
    ];
    // One package: what its new version needs comes first, an old
    // dependency upgraded to the newest, a new one installed.
    assert_eq!(names(&plan_upgrade(&offers, &have, Some("app")).unwrap()), ["lib-3", "extra-1", "app-2"]);
    // Everything: each once.
    assert_eq!(names(&plan_upgrade(&offers, &have, None).unwrap()), ["lib-3", "extra-1", "app-2"]);
    // Only the dependency, if asked: app 1 needs no newer one.
    assert_eq!(names(&plan_upgrade(&offers, &have, Some("lib")).unwrap()), ["lib-3"]);
    // Nothing newer.
    assert!(plan_upgrade(&offers, &have, Some("same")).unwrap().is_empty());
    assert!(plan_upgrade(&offers, &have, Some("extra")).unwrap_err().0.contains("extra isn't installed"));
    // A new version that needs what nobody offers.
    let up = [record("name: gone-up\nversion: 1\ndescription: x\n")];
    assert!(plan_upgrade(&offers, &up, None).unwrap_err().0.contains("gone-up needs nowhere"));
    // Installing, a too-old dependency says to upgrade it.
    let old = [record("name: lib\nversion: 1\ndescription: x\n")];
    assert!(plan(&offers, &old, "app").unwrap_err().0.contains("tpkg upgrade lib first"));
}
