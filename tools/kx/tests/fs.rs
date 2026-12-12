//! abi::fs: the log-structured volume, on an in-memory disk that can "crash"
//! (stop taking writes) after any number of pieces, and be corrupted.

use abi::fs::*;
use abi::{E_EXIST, E_FULL, E_INVAL, E_NOENT, E_NOTEMPTY};
use std::alloc::{Layout, alloc_zeroed};

/// A device of `PIECE`-sized pieces. After `budget` more writes it refuses
/// all writes (as if the power went), keeping what it took.
#[derive(Clone)]
struct MemDisk {
    p: Vec<[u8; PIECE]>,
    budget: Option<u64>,
    writes: u64,
}

const CRASHED: u64 = 0xDEAD;

impl MemDisk {
    fn new(pieces: usize) -> Self {
        MemDisk { p: vec![[0; PIECE]; pieces], budget: None, writes: 0 }
    }
}

impl Disk for MemDisk {
    fn pieces(&mut self) -> u64 {
        self.p.len() as u64
    }
    fn read(&mut self, piece: u64, buf: &mut [u8; PIECE]) -> Result<(), u64> {
        *buf = self.p[piece as usize];
        Ok(())
    }
    fn write(&mut self, piece: u64, buf: &[u8; PIECE]) -> Result<(), u64> {
        if let Some(b) = &mut self.budget {
            if *b == 0 {
                return Err(CRASHED);
            }
            *b -= 1;
        }
        self.writes += 1;
        self.p[piece as usize] = *buf;
        Ok(())
    }
}

/// A Volume in zeroed memory, as the fs server gets it from `mem_alloc`.
fn volume() -> Box<Volume> {
    let layout = Layout::new::<Volume>();
    unsafe { Box::from_raw(alloc_zeroed(layout) as *mut Volume) }
}

fn mounted(d: &mut MemDisk) -> Box<Volume> {
    let mut v = volume();
    v.mount(d).expect("mount");
    v
}

/// Everything visible: (path, kind, contents), depth first.
fn dump(v: &Volume) -> Vec<(String, u8, Vec<u8>)> {
    fn walk(v: &Volume, dir: u32, prefix: &str, out: &mut Vec<(String, u8, Vec<u8>)>) {
        for i in 0.. {
            let Ok((name, st)) = v.entry(dir, i) else { break };
            let path = format!("{prefix}/{}", String::from_utf8_lossy(name));
            let mut data = Vec::new();
            if st.kind == KIND_FILE {
                data = vec![0; st.size as usize];
                assert_eq!(v.read(st.ino, 0, &mut data), Ok(st.size as usize));
            }
            out.push((path.clone(), st.kind, data));
            if st.kind == KIND_DIR {
                walk(v, st.ino, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(v, ROOT, "", &mut out);
    out
}

fn file(v: &mut Volume, d: &mut MemDisk, path: &str) -> u32 {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let parent = v.walk(ROOT, dir.as_bytes()).unwrap();
    v.create(d, parent, name.as_bytes(), KIND_FILE).unwrap()
}

fn contents(v: &Volume, ino: u32) -> Vec<u8> {
    let mut b = vec![0; v.stat(ino).unwrap().size as usize];
    v.read(ino, 0, &mut b).unwrap();
    b
}

#[test]
fn crc32_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn record_and_superblock_encoding() {
    let mut buf = [0u8; RECORD_MAX];
    let rec = Record { kind: REC_WRITE, ino: 7, a: 0, b: 300, data: b"hello" };
    assert_eq!(encode(&rec, 3, &mut buf), PIECE);
    assert_eq!(&buf[0..4], b"KREC");
    assert_eq!(&buf[HEADER..HEADER + 5], b"hello");
    assert_eq!(record_pieces(0), 1);
    assert_eq!(record_pieces(PIECE - HEADER), 1);
    assert_eq!(record_pieces(PIECE - HEADER + 1), 2);
    assert_eq!(record_pieces(RECORD_DATA), 5);
    assert_eq!(RECORD_MAX, 5 * PIECE);

    let sb = Super { seq: 9, region: 1, next_ino: 40, pieces: 1000 };
    let mut p = sb.encode();
    assert_eq!(Super::decode(&p), Some(sb));
    assert_eq!(sb.slot(), 1);
    p[20] ^= 1;
    assert_eq!(Super::decode(&p), None, "a flipped bit fails the checksum");
}

#[test]
fn names() {
    assert!(valid_name(b"a"));
    assert!(valid_name(b"hello world.txt"));
    assert!(valid_name(&[b'x'; NAME_MAX]));
    for bad in [&b""[..], b".", b"..", b"a/b", b"tab\t", b"nul\0", &[b'x'; NAME_MAX + 1], &[0xC3, 0xA9]] {
        assert!(!valid_name(bad), "{bad:?}");
    }
}

#[test]
fn files_and_directories() {
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    assert!(v.info().formatted);
    let docs = v.create(&mut d, ROOT, b"docs", KIND_DIR).unwrap();
    let a = v.create(&mut d, docs, b"a.txt", KIND_FILE).unwrap();
    assert!(a > docs && docs > ROOT, "numbers go up");
    v.write(&mut d, a, 0, b"hello").unwrap();
    v.append(&mut d, a, b", world").unwrap();
    assert_eq!(contents(&v, a), b"hello, world");
    let mut part = [0u8; 5];
    assert_eq!(v.read(a, 7, &mut part), Ok(5));
    assert_eq!(&part, b"world");
    assert_eq!(v.read(a, 12, &mut part), Ok(0), "at the end");
    assert_eq!(v.read(a, 99, &mut part), Ok(0), "past the end");

    assert_eq!(v.walk(ROOT, b"docs/a.txt"), Ok(a));
    assert_eq!(v.walk(docs, b"a.txt"), Ok(a));
    assert_eq!(v.walk(docs, b""), Ok(docs));
    assert_eq!(v.walk(ROOT, b"docs/missing"), Err(E_NOENT));
    assert_eq!(v.walk(ROOT, b"docs/a.txt/x"), Err(E_NOENT), "a file has no entries");
    // A directory handle reaches only what is below it.
    for bad in [&b".."[..], b"docs/..", b"docs/../docs", b".", b"docs//a.txt", b"/docs", b"docs/"] {
        assert_eq!(v.walk(docs, bad).or(v.walk(ROOT, bad)), Err(E_INVAL), "{}", String::from_utf8_lossy(bad));
    }

    assert_eq!(v.stat(docs), Ok(Stat { ino: docs, kind: KIND_DIR, size: 1 }));
    assert_eq!(v.stat(a), Ok(Stat { ino: a, kind: KIND_FILE, size: 12 }));
    let (name, st) = v.entry(docs, 0).unwrap();
    assert_eq!((name, st.ino), (&b"a.txt"[..], a));
    assert_eq!(v.entry(docs, 1), Err(E_NOENT));
    assert_eq!(v.entry(a, 0), Err(E_INVAL), "a file isn't a directory");

    assert_eq!(v.create(&mut d, docs, b"a.txt", KIND_FILE), Err(E_EXIST));
    assert_eq!(v.create(&mut d, docs, b"a.txt", KIND_DIR), Err(E_EXIST));
    assert_eq!(v.create(&mut d, a, b"x", KIND_FILE), Err(E_INVAL), "not in a file");
    assert_eq!(v.create(&mut d, 999, b"x", KIND_FILE), Err(E_NOENT));
    assert_eq!(v.create(&mut d, docs, b"..", KIND_DIR), Err(E_INVAL));
    assert_eq!(v.create(&mut d, docs, b"x", 7), Err(E_INVAL));
    assert_eq!(v.write(&mut d, docs, 0, b"x"), Err(E_INVAL), "not a file");
    assert_eq!(v.read(docs, 0, &mut part), Err(E_INVAL));
    assert_eq!(v.write(&mut d, a, FILE_MAX - 1, b"xy"), Err(E_INVAL), "past the largest file");
    assert_eq!(v.write(&mut d, a, u64::MAX, b"x"), Err(E_INVAL));
    assert_eq!(v.truncate(&mut d, a, FILE_MAX + 1), Err(E_INVAL));

    assert_eq!(v.unlink(&mut d, docs), Err(E_NOTEMPTY));
    assert_eq!(v.unlink(&mut d, ROOT), Err(E_INVAL));
    v.unlink(&mut d, a).unwrap();
    assert_eq!(v.stat(a), Err(E_NOENT));
    assert_eq!(v.write(&mut d, a, 0, b"x"), Err(E_NOENT), "a removed file stays gone");
    v.unlink(&mut d, docs).unwrap();
    assert_eq!(dump(&v), vec![]);
    let info = v.info();
    assert_eq!((info.files, info.dirs, info.blocks_used), (0, 0, 0));

    // Failed operations wrote nothing.
    let writes = d.writes;
    assert_eq!(v.create(&mut d, ROOT, b"..", KIND_FILE), Err(E_INVAL));
    assert_eq!(v.unlink(&mut d, ROOT), Err(E_INVAL));
    assert_eq!(d.writes, writes);
}

#[test]
fn survives_remount() {
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    let dir = v.create(&mut d, ROOT, b"d", KIND_DIR).unwrap();
    let big = v.create(&mut d, dir, b"big", KIND_FILE).unwrap();
    let data: Vec<u8> = (0..20_000u32).map(|i| (i * 7 + i / 300) as u8).collect();
    v.write(&mut d, big, 0, &data).unwrap();
    let small = file(&mut v, &mut d, "small");
    v.write(&mut d, small, 0, b"abc").unwrap();
    let before = dump(&v);
    let info = v.info();

    let v2 = mounted(&mut d);
    assert_eq!(dump(&v2), before);
    let info2 = v2.info();
    assert!(!info2.formatted);
    assert_eq!(info2.replayed, info.records);
    assert_eq!((info2.stop, info2.head, info2.next_ino), (STOP_END, info.head, info.next_ino));
    assert_eq!(contents(&v2, big), data);
}

#[test]
fn holes_and_truncation() {
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 1500, b"end").unwrap();
    let mut want = vec![0u8; 1503];
    want[1500..].copy_from_slice(b"end");
    assert_eq!(contents(&v, f), want);
    assert_eq!(v.info().blocks_used, 1, "blocks 0 and 1 are holes");

    v.write(&mut d, f, 0, &[0xAA; 1500]).unwrap();
    v.truncate(&mut d, f, 700).unwrap();
    assert_eq!(v.info().blocks_used, 2);
    v.truncate(&mut d, f, 1200).unwrap();
    let mut want = vec![0xAA; 700];
    want.resize(1200, 0);
    assert_eq!(contents(&v, f), want, "growing again reads zeroes, not the old bytes");
    v.truncate(&mut d, f, 0).unwrap();
    assert_eq!(v.info().blocks_used, 0);
    v.truncate(&mut d, f, 3000).unwrap();
    assert_eq!(contents(&v, f), vec![0; 3000]);

    let before = dump(&v);
    let mut v2 = mounted(&mut d);
    assert_eq!(dump(&v2), before);
    v2.compact(&mut d).unwrap();
    assert_eq!(dump(&mounted(&mut d)), before, "a file that is all hole survives compaction");
}

#[test]
fn compaction() {
    // A small device: regions of 100 pieces.
    let mut d = MemDisk::new(202);
    let mut v = mounted(&mut d);
    assert_eq!(v.info().region_pieces, 100);
    let keep = file(&mut v, &mut d, "keep");
    v.write(&mut d, keep, 0, &[7; 600]).unwrap();
    let gone = file(&mut v, &mut d, "gone");
    let gone_ino = gone;
    v.unlink(&mut d, gone).unwrap();
    let churn = file(&mut v, &mut d, "churn");
    for i in 0..500u32 {
        v.write(&mut d, churn, 0, &i.to_le_bytes().repeat(40)).unwrap();
    }
    let info = v.info();
    assert!(info.compactions >= 10, "{info:?}");
    assert!(info.seq > 10);
    assert!(info.head < 100);
    assert_eq!(contents(&v, churn), 499u32.to_le_bytes().repeat(40));
    let before = dump(&v);

    let mut v2 = mounted(&mut d);
    assert_eq!(dump(&v2), before);
    assert_eq!(v2.info().seq, info.seq);
    let next = file(&mut v2, &mut d, "next");
    assert!(next > gone_ino && next >= info.next_ino);

    // Numbers are never handed out twice, even when the newest node is
    // removed and compaction and a remount drop every trace of it: the
    // superblock carries the next number.
    let newest = file(&mut v2, &mut d, "newest");
    v2.unlink(&mut d, newest).unwrap();
    v2.compact(&mut d).unwrap();
    let mut v3 = mounted(&mut d);
    assert!(file(&mut v3, &mut d, "after") > newest, "inode {newest} handed out again");
}

#[test]
fn full() {
    // The ramdisk's size: regions of 2 MiB hold the whole pool.
    let mut d = MemDisk::new(32768);
    let mut v = mounted(&mut d);
    // The data pool: 2048 blocks of 512 bytes, at most 128 per file.
    let mut files = Vec::new();
    for i in 0..16 {
        let f = file(&mut v, &mut d, &format!("f{i}"));
        v.write(&mut d, f, 0, &vec![i as u8; FILE_MAX as usize]).unwrap();
        files.push(f);
    }
    assert_eq!(v.info().blocks_used, DATA_BLOCKS as u64);
    let last = file(&mut v, &mut d, "last");
    let writes = d.writes;
    assert_eq!(v.write(&mut d, last, 0, b"x"), Err(E_FULL));
    assert_eq!(d.writes, writes, "nothing logged");
    assert_eq!(v.stat(last).unwrap().size, 0);
    // Overwriting allocated bytes needs no new blocks.
    v.write(&mut d, files[0], 0, b"still fine").unwrap();
    v.truncate(&mut d, files[1], 0).unwrap();
    v.write(&mut d, last, 0, b"x").unwrap();
    let before = dump(&v);
    assert_eq!(dump(&mounted(&mut d)), before);

    // Inodes: the root and 255 more.
    let mut d = MemDisk::new(8192);
    let mut v = mounted(&mut d);
    for i in 1..MAX_INODES {
        file(&mut v, &mut d, &format!("n{i}"));
    }
    assert_eq!(v.create(&mut d, ROOT, b"one-too-many", KIND_FILE), Err(E_FULL));

    // A region too small for what the volume holds: E_FULL, and the volume
    // is as it was.
    let mut d = MemDisk::new(MIN_PIECES as usize);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, &[1; 100]).unwrap();
    let mut r = Ok(());
    for i in 0..10 {
        r = v.write(&mut d, f, 100 + i * 200, &[2; 200]);
        if r.is_err() {
            break;
        }
    }
    assert_eq!(r, Err(E_FULL));
    let before = dump(&v);
    assert_eq!(dump(&mounted(&mut d)), before);
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Mk(&'static str, u8),
    Write(&'static str, u64, usize, u8),
    Trunc(&'static str, u64),
    Unlink(&'static str),
    Compact,
}

fn run_op(v: &mut Volume, d: &mut MemDisk, op: Op) -> Result<(), u64> {
    let split = |p: &'static str| p.rsplit_once('/').unwrap_or(("", p));
    match op {
        Op::Mk(path, kind) => {
            let (dir, name) = split(path);
            let parent = v.walk(ROOT, dir.as_bytes())?;
            v.create(d, parent, name.as_bytes(), kind).map(drop)
        }
        Op::Write(path, off, len, byte) => {
            let f = v.walk(ROOT, path.as_bytes())?;
            v.write(d, f, off, &vec![byte; len])
        }
        Op::Trunc(path, size) => {
            let f = v.walk(ROOT, path.as_bytes())?;
            v.truncate(d, f, size)
        }
        Op::Unlink(path) => {
            let f = v.walk(ROOT, path.as_bytes())?;
            v.unlink(d, f)
        }
        Op::Compact => v.compact(d),
    }
}

/// Single-record operations (so each is atomic) on a device small enough
/// to compact several times on its own.
fn workload() -> Vec<Op> {
    use Op::*;
    let mut ops = vec![Mk("dir", KIND_DIR), Mk("dir/a", KIND_FILE), Mk("b", KIND_FILE)];
    for i in 0..12u8 {
        ops.push(Write("dir/a", 0, 300, b'a' + i));
        ops.push(Write("b", i as u64 * 37, 200, b'A' + i));
        ops.push(Trunc("b", 100 + i as u64 * 50));
        if i % 4 == 1 {
            ops.push(Mk("dir/t", KIND_FILE));
            ops.push(Write("dir/t", 1000, 3, b'0' + i));
        }
        if i % 4 == 3 {
            ops.push(Unlink("dir/t"));
        }
        if i == 6 {
            ops.push(Compact);
        }
    }
    ops.push(Unlink("dir/a"));
    ops.push(Unlink("dir"));
    ops
}

const CRASH_PIECES: usize = 2 + 2 * 24;

/// Run the workload on a fresh volume, its writes cut off after `budget`
/// pieces (None: no crash), stopping at the first failure. Returns the disk,
/// the volume and how many operations succeeded.
fn crash_run(budget: Option<u64>, limit: usize) -> (MemDisk, Box<Volume>, usize) {
    let mut d = MemDisk::new(CRASH_PIECES);
    let mut v = mounted(&mut d);
    d.budget = budget;
    let mut ok = 0;
    for op in workload().into_iter().take(limit) {
        match run_op(&mut v, &mut d, op) {
            Ok(()) => ok += 1,
            Err(e) => {
                assert_eq!(e, CRASHED, "{op:?}: only the crash fails");
                break;
            }
        }
    }
    (d, v, ok)
}

#[test]
fn crash_at_every_write() {
    let ops = workload().len();
    // The state after each prefix of the workload.
    let states: Vec<_> = (0..=ops).map(|n| dump(&crash_run(None, n).1)).collect();
    let (full, v, ok) = crash_run(None, ops);
    assert_eq!(ok, ops);
    assert!(v.info().compactions >= 4, "the workload compacts on its own: {:?}", v.info());
    let formatted = MemDisk::new(CRASH_PIECES).writes + 2; // superblock and erased first piece
    let total = full.writes - formatted;

    let mut mid = 0;
    for budget in 0..=total {
        let (mut d, _, ok) = crash_run(Some(budget), ops);
        d.budget = None;
        if ok < ops {
            mid += 1;
        }
        // Power back on: remount from what reached the disk. Exactly the
        // operations that succeeded survived: an operation returns once its
        // last piece is written, and one cut short left no trace (a torn
        // record, or a compaction whose superblock never got written).
        let mut r = mounted(&mut d);
        assert!(dump(&r) == states[ok], "budget {budget}: not the state after {ok} operations");
        // It goes on working, and the next remount agrees.
        let f = r.create(&mut d, ROOT, b"after-crash", KIND_FILE).unwrap();
        r.write(&mut d, f, 0, b"ok").unwrap();
        let again = dump(&r);
        assert_eq!(dump(&mounted(&mut d)), again, "budget {budget}");
    }
    assert!(mid > 200, "{mid} crash points");
}

#[test]
fn torn_tail_is_erased() {
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"kept").unwrap();
    let head = v.info().head;
    // A five-piece record, cut off after two pieces.
    d.budget = Some(2);
    assert_eq!(v.write(&mut d, f, 4, &[b'x'; 500]), Err(CRASHED));
    d.budget = None;
    let mut v = mounted(&mut d);
    let info = v.info();
    assert_eq!((info.stop, info.stop_at, info.head), (STOP_TORN, head, head));
    assert_eq!(contents(&v, f), b"kept");
    // A short record now lands where the torn one started; its leftovers
    // were erased, so nothing after it is mistaken for a record.
    v.append(&mut d, f, b"!").unwrap();
    let v = mounted(&mut d);
    assert_eq!(v.info().stop, STOP_END);
    assert_eq!(contents(&v, f), b"kept!");
}

#[test]
fn corruption_stops_the_replay() {
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"one").unwrap();
    let at = v.info().head;
    v.append(&mut d, f, b"two").unwrap();
    v.append(&mut d, f, b"three").unwrap();
    // Flip a data bit in the second write.
    d.p[(REGION_START + at) as usize][HEADER] ^= 0x20;
    let v = mounted(&mut d);
    assert_eq!((v.info().stop, v.info().stop_at), (STOP_TORN, at));
    assert_eq!(contents(&v, f), b"one", "everything before it is kept");

    // A record with a good checksum that doesn't apply (written by a buggy
    // or hostile writer): the replay stops there too.
    let mut d = MemDisk::new(4096);
    let mut v = mounted(&mut d);
    file(&mut v, &mut d, "f");
    let at = v.info().head;
    let mut buf = [0u8; RECORD_MAX];
    let bad = Record { kind: REC_MKNOD, ino: 50, a: ROOT, b: KIND_FILE as u64, data: b".." };
    encode(&bad, v.info().seq as u32, &mut buf);
    d.p[(REGION_START + at) as usize].copy_from_slice(&buf[..PIECE]);
    let v = mounted(&mut d);
    assert_eq!((v.info().stop, v.info().replayed), (STOP_BAD, 1));
    assert_eq!(d.p[(REGION_START + at) as usize], [0; PIECE], "erased");
}

#[test]
fn superblocks() {
    let mut d = MemDisk::new(1000);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"before").unwrap();
    let old = dump(&v);
    v.compact(&mut d).unwrap();
    assert_eq!(v.info().seq, 2);
    v.write(&mut d, f, 0, b"AFTER!").unwrap();
    assert_eq!(dump(&mounted(&mut d)), dump(&v));

    // Lose the newer superblock: the older one still names the old log,
    // which compaction never touched.
    let mut lost = d.clone();
    lost.p[0][9] ^= 1; // seq 2 lives in slot 0
    let v2 = mounted(&mut lost);
    assert_eq!(v2.info().seq, 1);
    assert_eq!(dump(&v2), old);

    // A superblock in the wrong slot, or for a device of another size,
    // doesn't count.
    let mut moved = d.clone();
    moved.p.swap(0, 1);
    assert_eq!(mounted(&mut moved).info().seq, 1, "only seq 1, in its own slot, is valid");
    let mut bigger = d.clone();
    bigger.p.resize(2000, [0; PIECE]);
    assert!(mounted(&mut bigger).info().formatted);
    assert_eq!(volume().mount(&mut MemDisk::new(MIN_PIECES as usize - 1)), Err(E_INVAL));
}
