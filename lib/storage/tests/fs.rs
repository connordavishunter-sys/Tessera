//! storage::fs: the log-structured volume, on an in-memory disk that can "crash"
//! (stop taking writes) after any number of blocks, and be corrupted.

use storage::fs::*;
use abi::{E_EXIST, E_FULL, E_INVAL, E_NOENT, E_NOTEMPTY};
use std::alloc::{Layout, alloc_zeroed};

/// A device of 4 KiB blocks. After `budget` more block writes it refuses
/// all writes (as if the power went), keeping what it took: a run of
/// blocks can stop part way.
#[derive(Clone)]
struct MemDisk {
    b: Vec<Block>,
    budget: Option<u64>,
    writes: u64,
}

const CRASHED: u64 = 0xDEAD;

impl MemDisk {
    fn new(blocks: usize) -> Self {
        MemDisk { b: vec![[0; BLOCK]; blocks], budget: None, writes: 0 }
    }
    /// A device of `segs` segments.
    fn segs(segs: u64) -> Self {
        Self::new((SEG_START + segs * SEG_BLOCKS) as usize)
    }
}

impl Disk for MemDisk {
    fn blocks(&mut self) -> u64 {
        self.b.len() as u64
    }
    fn read(&mut self, block: u64, out: &mut Block) -> Result<(), u64> {
        *out = self.b[block as usize];
        Ok(())
    }
    fn write(&mut self, first: u64, data: &[Block]) -> Result<(), u64> {
        for (i, blk) in data.iter().enumerate() {
            if let Some(b) = &mut self.budget {
                if *b == 0 {
                    return Err(CRASHED);
                }
                *b -= 1;
            }
            self.writes += 1;
            self.b[first as usize + i] = *blk;
        }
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
    assert_eq!(v.audit(d), Ok(()), "after mount: {:?}", v.info());
    v
}

type Dump = Vec<(String, u8, u64, Vec<u8>)>;

/// Everything visible: (path, kind, time, contents), depth first, after
/// the root's.
fn dump(v: &mut Volume, d: &mut MemDisk) -> Dump {
    fn walk(v: &mut Volume, d: &mut MemDisk, dir: u32, prefix: &str, out: &mut Dump) {
        for i in 0.. {
            let Ok((name, st)) = v.entry(dir, i) else { break };
            let path = format!("{prefix}/{}", String::from_utf8_lossy(name));
            let mut data = Vec::new();
            if st.kind == KIND_FILE {
                data = vec![0; st.size as usize];
                assert_eq!(v.read(d, st.ino, 0, &mut data), Ok(st.size as usize));
            }
            out.push((path.clone(), st.kind, st.mtime, data));
            if st.kind == KIND_DIR {
                walk(v, d, st.ino, &path, out);
            }
        }
    }
    let mut out = vec![(String::from("/"), KIND_DIR, v.stat(ROOT).unwrap().mtime, Vec::new())];
    walk(v, d, ROOT, "", &mut out);
    out
}

fn file(v: &mut Volume, d: &mut MemDisk, path: &str) -> u32 {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let parent = v.walk(ROOT, dir.as_bytes()).unwrap();
    v.create(d, parent, name.as_bytes(), KIND_FILE).unwrap()
}

fn contents(v: &mut Volume, d: &mut MemDisk, ino: u32) -> Vec<u8> {
    let mut b = vec![0; v.stat(ino).unwrap().size as usize];
    v.read(d, ino, 0, &mut b).unwrap();
    b
}

/// xorshift64*: a fixed sequence, so failures repeat.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn crc32_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn inode_encoding() {
    let mut n = Node { ino: 7, parent: 3, kind: KIND_FILE, name_len: 4, size: 123_456_789, ind: 99, dind: 1234, ..Node::EMPTY };
    n.name[..4].copy_from_slice(b"note");
    n.direct[0] = 5;
    n.direct[15] = 0xFFFF_FFFF;
    let mut b = [0u8; INODE];
    n.encode(&mut b);
    assert_eq!(Node::decode(&b), n);
    assert_eq!(Node::decode(&b).name(), b"note");
}

#[test]
fn names() {
    for good in [&b"a"[..], b"hello.kx", b"with space", &[b'x'; NAME_MAX]] {
        assert!(valid_name(good), "{good:?}");
    }
    for bad in [&b""[..], b".", b"..", b"a/b", b"tab\t", &[b'x'; NAME_MAX + 1], "é".as_bytes()] {
        assert!(!valid_name(bad), "{bad:?}");
    }
}

#[test]
fn files_and_directories() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    assert!(v.info().formatted);
    let docs = v.create(&mut d, ROOT, b"docs", KIND_DIR).unwrap();
    let f = v.create(&mut d, docs, b"readme", KIND_FILE).unwrap();
    assert!(f > docs && docs > ROOT, "numbers go up");
    assert_eq!(v.create(&mut d, docs, b"readme", KIND_FILE), Err(E_EXIST));
    assert_eq!(v.create(&mut d, f, b"x", KIND_FILE), Err(E_INVAL), "a file has no entries");
    assert_eq!(v.create(&mut d, ROOT, b"..", KIND_FILE), Err(E_INVAL));
    assert_eq!(v.create(&mut d, 999, b"x", KIND_FILE), Err(E_NOENT));
    v.write(&mut d, f, 0, b"hello").unwrap();
    v.append(&mut d, f, b", world").unwrap();
    assert_eq!(contents(&mut v, &mut d, f), b"hello, world");
    let mut part = [0u8; 5];
    assert_eq!(v.read(&mut d, f, 7, &mut part), Ok(5));
    assert_eq!(&part, b"world");
    assert_eq!(v.read(&mut d, f, 12, &mut part), Ok(0), "at the end");
    assert_eq!(v.read(&mut d, docs, 0, &mut part), Err(E_INVAL), "a directory");
    assert_eq!(v.walk(ROOT, b"docs/readme"), Ok(f));
    assert_eq!(v.walk(ROOT, b""), Ok(ROOT));
    assert_eq!(v.walk(ROOT, b"docs/../docs"), Err(E_INVAL));
    assert_eq!(v.walk(ROOT, b"docs/readme/x"), Err(E_NOENT));
    assert_eq!(v.walk(docs, b"readme"), Ok(f));
    assert_eq!(v.stat(docs).unwrap().size, 1);
    let (name, st) = v.entry(ROOT, 0).unwrap();
    assert_eq!((name, st.ino, st.kind), (&b"docs"[..], docs, KIND_DIR));
    assert_eq!(v.entry(ROOT, 1), Err(E_NOENT));
    assert_eq!(v.unlink(&mut d, docs), Err(E_NOTEMPTY));
    assert_eq!(v.unlink(&mut d, ROOT), Err(E_INVAL));
    v.unlink(&mut d, f).unwrap();
    v.unlink(&mut d, docs).unwrap();
    assert_eq!(v.stat(f), Err(E_NOENT));
    let again = v.create(&mut d, ROOT, b"docs", KIND_DIR).unwrap();
    assert!(again > f, "inode numbers are never reused");
    assert_eq!(v.audit(&mut d), Ok(()));
}

#[test]
fn survives_remount() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let dir = v.create(&mut d, ROOT, b"bin", KIND_DIR).unwrap();
    let f = v.create(&mut d, dir, b"prog", KIND_FILE).unwrap();
    let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
    v.write(&mut d, f, 0, &data).unwrap();
    let before = dump(&mut v, &mut d);
    let mut v2 = mounted(&mut d);
    assert_eq!(dump(&mut v2, &mut d), before);
    assert!(v2.info().replayed > 0, "rolled forward from the first checkpoint");
    assert_eq!(v2.info().replayed, v.info().since_checkpoint);
    assert_eq!(v2.info().since_checkpoint, v.info().since_checkpoint);
    assert_eq!(v2.info().next_ino, f + 1);
    // A checkpoint makes the roll-forward empty.
    v2.checkpoint(&mut d).unwrap();
    let mut v3 = mounted(&mut d);
    assert_eq!(v3.info().replayed, 0);
    assert_eq!(dump(&mut v3, &mut d), before);
}

/// A volume against a model, with random writes, truncations and
/// remounts, over files that reach the double indirect blocks.
#[test]
fn matches_a_model() {
    let mut d = MemDisk::segs(512); // 64 MiB
    let mut v = mounted(&mut d);
    let mut rng = Rng(0x5EED);
    let names = ["a", "b", "c"];
    let inos: Vec<u32> = names.iter().map(|n| file(&mut v, &mut d, n)).collect();
    let mut model: Vec<Vec<u8>> = vec![Vec::new(); 3];
    // Offsets near the edges of the regions.
    let edges = [0u64, DIRECT, DIRECT + PER_IND, DIRECT + PER_IND + PER_IND, DIRECT + PER_IND + 3 * PER_IND];
    for step in 0..300 {
        let f = rng.below(3) as usize;
        let edge = edges[rng.below(edges.len() as u64) as usize] * BLOCK as u64;
        let at = (edge + rng.below(3 * BLOCK as u64)).saturating_sub(BLOCK as u64 + rng.below(BLOCK as u64));
        match rng.below(10) {
            0..=5 => {
                let big = rng.below(4) == 0;
                let len = 1 + rng.below(if big { 70_000 } else { 300 }) as usize;
                let byte = rng.next() as u8 | 1;
                let data: Vec<u8> = (0..len).map(|i| byte.wrapping_add(i as u8)).collect();
                v.write(&mut d, inos[f], at, &data).unwrap();
                let m = &mut model[f];
                if m.len() < at as usize + len {
                    m.resize(at as usize + len, 0);
                }
                m[at as usize..at as usize + len].copy_from_slice(&data);
            }
            6..=7 => {
                v.truncate(&mut d, inos[f], at).unwrap();
                model[f].resize(at as usize, 0);
            }
            8 => {
                // The counts a mount rebuilds are the ones kept live.
                let old: Vec<u16> = (0..512).map(|s| v.seg_live(s)).collect();
                v = mounted(&mut d);
                let new: Vec<u16> = (0..512).map(|s| v.seg_live(s)).collect();
                assert!(old == new, "step {step}");
            }
            _ => {
                v.checkpoint(&mut d).unwrap();
            }
        }
        assert_eq!(v.audit(&mut d), Ok(()), "step {step}");
        // Spot checks around the change, and a full one now and then.
        for (i, m) in model.iter().enumerate() {
            assert_eq!(v.stat(inos[i]).unwrap().size, m.len() as u64, "step {step}");
            let from = (at as usize).min(m.len()).saturating_sub(5000);
            let to = (from + 15_000).min(m.len());
            let mut got = vec![0; to - from];
            v.read(&mut d, inos[i], from as u64, &mut got).unwrap();
            assert!(got == m[from..to], "step {step}: file {i} at {from}..{to}");
        }
        if step % 50 == 0 {
            for (i, m) in model.iter().enumerate() {
                assert!(contents(&mut v, &mut d, inos[i]) == *m, "step {step}: file {i}");
            }
        }
    }
    assert_eq!(v.audit(&mut d), Ok(()));
    let mut v = mounted(&mut d);
    for (i, m) in model.iter().enumerate() {
        assert!(contents(&mut v, &mut d, inos[i]) == *m, "after remount: file {i}");
    }
}

#[test]
fn a_big_file() {
    // 6 MiB: direct blocks, all of the single indirect block, and some of
    // the double indirect.
    let mut d = MemDisk::segs(256);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "big");
    let size = 6 << 20;
    let data: Vec<u8> = (0..size as u32).map(|i| (i % 253) as u8 ^ (i >> 16) as u8).collect();
    for (i, part) in data.chunks(100_000).enumerate() {
        v.write(&mut d, f, i as u64 * 100_000, part).unwrap();
    }
    assert!(contents(&mut v, &mut d, f) == data);
    let mut v = mounted(&mut d);
    assert!(contents(&mut v, &mut d, f) == data);
    // Cut it back into the single indirect blocks, then the direct ones.
    for cut in [5_000_000u64, 3_000_000, 50_000, 0] {
        v.truncate(&mut d, f, cut).unwrap();
        assert_eq!(v.audit(&mut d), Ok(()), "cut to {cut}");
        assert!(contents(&mut v, &mut d, f) == data[..cut as usize]);
    }
    assert_eq!(v.write(&mut d, f, FILE_MAX, b"x"), Err(E_INVAL));
    // Deleted, it leaves nothing live but the checkpoint.
    v.unlink(&mut d, f).unwrap();
    v.checkpoint(&mut d).unwrap();
    assert_eq!(v.audit(&mut d), Ok(()));
    assert!(v.info().live < 10, "{:?}", v.info());
}

#[test]
fn holes_read_as_zeroes() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "sparse");
    let far = (DIRECT + PER_IND + 5) * BLOCK as u64 + 17;
    v.write(&mut d, f, far, b"end").unwrap();
    assert_eq!(v.stat(f).unwrap().size, far + 3);
    let mut b = vec![1u8; 9000];
    v.read(&mut d, f, 100_000, &mut b).unwrap();
    assert!(b.iter().all(|&x| x == 0));
    // A cut inside a block zeroes its tail, so growing it again reads zeroes.
    v.write(&mut d, f, 0, &[7; 5000]).unwrap();
    v.truncate(&mut d, f, 4500).unwrap();
    v.truncate(&mut d, f, 6000).unwrap();
    let c = contents(&mut v, &mut d, f);
    assert!(c[..4500].iter().all(|&x| x == 7) && c[4500..].iter().all(|&x| x == 0));
    assert!(v.info().live <= 8, "only a few blocks: {:?}", v.info());
}

#[test]
fn the_cleaner_reclaims_space() {
    // 24 segments (3 MiB): a 1 MiB file, its blocks overwritten at random
    // until the device has been written many times over. Every segment
    // ends up partly live, so only the cleaner makes room.
    let mut d = MemDisk::segs(24);
    let mut v = mounted(&mut d);
    let keep = file(&mut v, &mut d, "keep");
    let kept: Vec<u8> = (0..100_000u32).map(|i| (i % 241) as u8).collect();
    v.write(&mut d, keep, 0, &kept).unwrap();
    let f = file(&mut v, &mut d, "data");
    let mut model = vec![0u8; 1 << 20];
    v.truncate(&mut d, f, model.len() as u64).unwrap();
    let mut rng = Rng(42);
    for i in 0..6000u32 {
        let at = rng.below(model.len() as u64 - 5000) as usize;
        let len = 1 + rng.below(5000) as usize;
        let byte = i as u8 | 1;
        model[at..at + len].fill(byte);
        v.write(&mut d, f, at as u64, &model[at..at + len]).unwrap_or_else(|e| panic!("round {i}: {e:x} {:?}", v.info()));
        if i % 1000 == 0 {
            assert_eq!(v.audit(&mut d), Ok(()), "round {i}");
        }
    }
    let i = v.info();
    assert!(i.checkpoints > 10 && i.cleaned > 10 && i.moved > 0, "{i:?}");
    assert!(d.writes > 10 * d.b.len() as u64, "the device was written many times over: {}", d.writes);
    assert_eq!(v.audit(&mut d), Ok(()));
    assert!(contents(&mut v, &mut d, keep) == kept, "the cleaner moved it intact");
    assert!(contents(&mut v, &mut d, f) == model);
    let mut v = mounted(&mut d);
    assert!(contents(&mut v, &mut d, keep) == kept);
    assert!(contents(&mut v, &mut d, f) == model);
    // compact cleans what is at most half live.
    v.compact(&mut d).unwrap();
    assert_eq!(v.audit(&mut d), Ok(()));
    assert!(contents(&mut v, &mut d, f) == model);
}

#[test]
fn full() {
    let mut d = MemDisk::segs(16);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    let mut n = 0u64;
    let r = loop {
        match v.write(&mut d, f, n * 50_000, &[n as u8 | 1; 50_000]) {
            Ok(()) => n += 1,
            Err(e) => break e,
        }
    };
    assert_eq!(r, E_FULL);
    assert!(n * 50_000 > 1 << 20, "most of 2 MiB holds data: {n}");
    assert_eq!(v.audit(&mut d), Ok(()));
    // Nothing logged was lost, and a remount agrees.
    let before = dump(&mut v, &mut d);
    assert_eq!(dump(&mut mounted(&mut d), &mut d), before);
    // Freeing space makes room again.
    v.truncate(&mut d, f, 100_000).unwrap();
    let g = file(&mut v, &mut d, "g");
    v.write(&mut d, g, 0, &[9; 500_000]).unwrap();
    assert_eq!(v.audit(&mut d), Ok(()));

    // The node table: the root and 4095 more.
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    for i in 1..MAX_NODES {
        file(&mut v, &mut d, &format!("n{i}"));
    }
    assert_eq!(v.create(&mut d, ROOT, b"one-too-many", KIND_FILE), Err(E_FULL));
    let mut v = mounted(&mut d);
    assert_eq!(v.info().nodes, MAX_NODES as u64);
    v.checkpoint(&mut d).unwrap();
    assert_eq!(mounted(&mut d).info().nodes, MAX_NODES as u64);
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Mk(&'static str, u8),
    Write(&'static str, u64, usize, u8),
    Trunc(&'static str, u64),
    Unlink(&'static str),
    Rename(&'static str, &'static str),
    Checkpoint,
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
        Op::Rename(from, to) => {
            let f = v.walk(ROOT, from.as_bytes())?;
            let (dir, name) = split(to);
            let parent = v.walk(ROOT, dir.as_bytes())?;
            v.rename(d, f, parent, name.as_bytes())
        }
        Op::Checkpoint => v.checkpoint(d),
    }
}

/// Operations of one chunk each (so each is atomic), on a device small
/// enough that they checkpoint and clean on their own.
fn workload() -> Vec<Op> {
    use Op::*;
    let mut ops = vec![Mk("dir", KIND_DIR), Mk("dir/a", KIND_FILE), Mk("b", KIND_FILE), Mk("big", KIND_FILE)];
    ops.push(Write("big", 0, 60_000, b'B'));
    for i in 0..40u8 {
        ops.push(Write("dir/a", (i as u64 % 5) * 4096, 9000, b'a' + i % 26));
        ops.push(Write("b", i as u64 * 37, 200, b'A' + i % 26));
        ops.push(Trunc("b", 100 + i as u64 * 50));
        ops.push(Write("big", 70_000 + i as u64 * 4096, 4096, i));
        if i % 4 == 1 {
            ops.push(Mk("dir/t", KIND_FILE));
            ops.push(Write("dir/t", 1000, 3, b'0' + i % 10));
        }
        if i % 8 == 2 {
            // Replaced by a file moved over it, then made again.
            ops.push(Rename("dir/t", "b"));
            ops.push(Mk("dir/t", KIND_FILE));
        }
        if i % 4 == 3 {
            ops.push(Unlink("dir/t"));
        }
        if i % 5 == 4 {
            // Moved into the directory and back, renamed on the way.
            ops.push(Rename("b", "dir/moved"));
            ops.push(Rename("dir/moved", "b"));
        }
        if i % 13 == 6 {
            ops.push(Checkpoint);
            ops.push(Trunc("big", 30_000 + i as u64 * 1000));
        }
    }
    ops.push(Unlink("dir/a"));
    ops.push(Unlink("dir"));
    ops
}

const CRASH_SEGS: u64 = 10;

/// Run the workload on a fresh volume, its writes cut off after `budget`
/// blocks (None: no crash), stopping at the first failure. Returns the
/// disk, the volume and how many operations succeeded.
fn crash_run(budget: Option<u64>, limit: usize) -> (MemDisk, Box<Volume>, usize) {
    let mut d = MemDisk::segs(CRASH_SEGS);
    let mut v = mounted(&mut d);
    d.budget = budget;
    let mut ok = 0;
    for (k, op) in workload().into_iter().take(limit).enumerate() {
        v.set_time(1_000_000_000 * (k as u64 + 1));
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
    let states: Vec<_> = (0..=ops)
        .map(|n| {
            let (mut d, mut v, _) = crash_run(None, n);
            dump(&mut v, &mut d)
        })
        .collect();
    let (full, v, ok) = crash_run(None, ops);
    assert_eq!(ok, ops);
    let i = v.info();
    assert!(i.checkpoints >= 5 && i.cleaned >= 1, "the workload checkpoints and cleans on its own: {i:?}");
    let formatted = {
        let mut d = MemDisk::segs(CRASH_SEGS);
        volume().mount(&mut d).unwrap();
        d.writes
    };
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
        // last block is written, and one cut short left no trace (a torn
        // chunk, or a checkpoint whose block never got written).
        let mut r = mounted(&mut d);
        assert!(dump(&mut r, &mut d) == states[ok], "budget {budget}: not the state after {ok} operations");
        // It goes on working, and the next remount agrees.
        let f = r.create(&mut d, ROOT, b"after-crash", KIND_FILE).unwrap();
        r.write(&mut d, f, 0, b"ok").unwrap();
        assert_eq!(r.audit(&mut d), Ok(()), "budget {budget}");
        let again = dump(&mut r, &mut d);
        assert_eq!(dump(&mut mounted(&mut d), &mut d), again, "budget {budget}");
    }
    assert!(mid > 500, "{mid} crash points");
}

#[test]
fn torn_tail_is_left_behind() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"kept").unwrap();
    let head = v.info().head;
    // A chunk of a header and five blocks, cut off after three.
    d.budget = Some(3);
    assert_eq!(v.write(&mut d, f, 4, &[b'x'; 5 * BLOCK]), Err(CRASHED));
    d.budget = None;
    let mut v = mounted(&mut d);
    let info = v.info();
    assert_eq!(info.stop, STOP_TORN);
    assert_eq!(contents(&mut v, &mut d, f), b"kept");
    // The log went on in a fresh segment, past what is left of it.
    assert_eq!(info.head, SEG_START + SEG_BLOCKS, "the next segment");
    assert_eq!(d.b[head as usize][12], 1, "a jump chunk over the torn header");
    v.append(&mut d, f, b"!").unwrap();
    let mut v = mounted(&mut d);
    assert_eq!(v.info().stop, STOP_END);
    assert_eq!(contents(&mut v, &mut d, f), b"kept!");
}

/// Where the inode slots of a chunk header start, and an inode's name.
const H_INODES: usize = 656;
const NAME_AT: usize = 96;

#[test]
fn corruption_stops_the_roll_forward() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"one").unwrap();
    let at = v.info().head;
    v.write(&mut d, f, 0, b"two").unwrap();
    v.append(&mut d, f, b"three").unwrap();
    // Flip a bit of the second write's data block.
    d.b[at as usize + 1][1] ^= 0x20;
    let mut v = mounted(&mut d);
    assert_eq!(v.info().stop, STOP_TORN);
    assert_eq!(contents(&mut v, &mut d, f), b"one", "everything before it is kept");
    v.append(&mut d, f, b"+").unwrap();
    assert_eq!(contents(&mut mounted(&mut d), &mut d, f), b"one+");

    // A chunk with good checksums that doesn't apply (written by a buggy
    // or hostile writer): the roll-forward stops there too.
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let at = v.info().head;
    file(&mut v, &mut d, "f");
    let h = &mut d.b[at as usize];
    h[H_INODES + NAME_AT..H_INODES + NAME_AT + 2].copy_from_slice(b"..");
    h[H_INODES + 9] = 2;
    let crc = crc32(&h[12..]);
    h[8..12].copy_from_slice(&crc.to_le_bytes());
    let v = mounted(&mut d);
    assert_eq!((v.info().stop, v.info().replayed, v.info().nodes), (STOP_BAD, 0, 1));
}

#[test]
fn checkpoints() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    assert_eq!(v.info().checkpoint, 1);
    let f = file(&mut v, &mut d, "f");
    v.write(&mut d, f, 0, b"before").unwrap();
    v.checkpoint(&mut d).unwrap();
    assert_eq!(v.info().checkpoint, 2);
    v.write(&mut d, f, 0, b"AFTER!").unwrap();
    let now = dump(&mut v, &mut d);
    assert_eq!(dump(&mut mounted(&mut d), &mut d), now);

    // Lose the newer checkpoint (2, in slot 0): the older one and the log
    // after it, all still there, give the same volume.
    let mut lost = d.clone();
    lost.b[0][20] ^= 1;
    let mut v2 = mounted(&mut lost);
    assert_eq!(v2.info().checkpoint, 1);
    assert_eq!(dump(&mut v2, &mut lost), now);

    // A checkpoint in the wrong slot, or for a device of another size,
    // doesn't count.
    let mut moved = d.clone();
    moved.b.swap(0, 1);
    assert_eq!(mounted(&mut moved).info().checkpoint, 1, "only checkpoint 1, in its own slot, is valid");
    let mut bigger = d.clone();
    bigger.b.resize(bigger.b.len() + SEG_BLOCKS as usize, [0; BLOCK]);
    assert!(mounted(&mut bigger).info().formatted);
    // Blocks past the last whole segment are left alone.
    let mut ragged = d.clone();
    ragged.b.resize(ragged.b.len() + 5, [0; BLOCK]);
    assert_eq!(dump(&mut mounted(&mut ragged), &mut ragged), now);
    assert_eq!(volume().mount(&mut MemDisk::segs(MIN_SEGS - 1)), Err(E_INVAL));
    assert!(volume().mount(&mut MemDisk::segs(MIN_SEGS)).is_ok());
}

/// Change `from` (a name in one of its inodes) to `to` in the chunk header
/// at block `at`, fixing the header's CRC or not.
fn edit_header(d: &mut MemDisk, at: u64, from: &[u8], to: &[u8], fix_crc: bool) {
    let h = &mut d.b[at as usize];
    let i = h.windows(from.len()).position(|w| w == from).expect("the name is in the header");
    h[i..i + to.len()].copy_from_slice(to);
    if fix_crc {
        let crc = crc32(&h[12..]);
        h[8..12].copy_from_slice(&crc.to_le_bytes());
    }
}

#[test]
fn headers_are_checked() {
    // A header that changed fails its CRC: the log ends before it.
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    file(&mut v, &mut d, "keep");
    let at = v.info().head;
    file(&mut v, &mut d, "zzzz");
    edit_header(&mut d, at, b"zzzz", b"yyyy", false);
    let v = mounted(&mut d);
    assert_eq!((v.info().stop, v.info().nodes), (STOP_END, 2));
    assert!(v.walk(ROOT, b"keep").is_ok());
    assert_eq!((v.walk(ROOT, b"yyyy"), v.walk(ROOT, b"zzzz")), (Err(E_NOENT), Err(E_NOENT)));

    // One with good CRCs that gives a directory a second entry of a name:
    // the roll-forward stops there, and the first one stays as it was.
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let keep = file(&mut v, &mut d, "keep");
    v.write(&mut d, keep, 0, b"first").unwrap();
    let at = v.info().head;
    file(&mut v, &mut d, "kee2");
    edit_header(&mut d, at, b"kee2", b"keep", true);
    let mut v = mounted(&mut d);
    assert_eq!((v.info().stop, v.info().nodes), (STOP_BAD, 2));
    let keep = v.walk(ROOT, b"keep").unwrap();
    assert_eq!(contents(&mut v, &mut d, keep), b"first");
}

#[test]
fn checkpoint_blocks_are_checked() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    for i in 0..40u8 {
        let f = file(&mut v, &mut d, &format!("f{i}"));
        v.write(&mut d, f, 0, &[i; 300]).unwrap();
    }
    let before = d.clone();
    v.checkpoint(&mut d).unwrap();
    // What the checkpoint wrote besides its slot: its chunks' headers, and
    // their payloads (the node table, the segments' usage), which the
    // checkpoint block lists with their CRCs.
    let payloads: Vec<usize> = (SEG_START as usize..d.b.len()).filter(|&b| d.b[b] != before.b[b] && d.b[b][..8] != LOG_MAGIC).collect();
    assert!(payloads.len() >= 3, "two blocks of nodes and one of usage: {payloads:?}");
    for &b in &payloads {
        // The last byte is past what a node or usage block uses: only the
        // CRC notices.
        let mut bad = d.clone();
        bad.b[b][BLOCK - 1] ^= 1;
        assert_eq!(volume().mount(&mut bad), Err(abi::E_IO), "block {b} corrupted");
    }
    assert_eq!(dump(&mut mounted(&mut d), &mut d).len(), 41);
}

#[test]
fn the_cleaner_moves_indirect_blocks() {
    // Truncating a file writes its indirect block with none of its data,
    // so a segment can hold that block live and nothing else of the file.
    // Cleaning the segment must move it, or the segment never empties.
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let big = file(&mut v, &mut d, "big");
    let data: Vec<u8> = (0..100 * BLOCK).map(|i| (i ^ i >> 12) as u8 | 1).collect();
    v.write(&mut d, big, 0, &data).unwrap();
    // Most of it stays, so the segments holding its data stay more than
    // half live and compact leaves them alone.
    v.truncate(&mut d, big, 95 * BLOCK as u64).unwrap();
    let seg = |a: u64| ((a - SEG_START) / SEG_BLOCKS) as usize;
    let s = seg(v.info().head - 1);
    // The rest of that segment: writes that die.
    let small = file(&mut v, &mut d, "small");
    while seg(v.info().head) == s {
        v.write(&mut d, small, 0, b"x").unwrap();
    }
    v.checkpoint(&mut d).unwrap();
    assert!(v.seg_live(s) > 0 && v.seg_live(s) < 4, "segment {s}: {} live", v.seg_live(s));
    assert!(v.compact(&mut d).unwrap() > 0);
    assert_eq!(v.seg_live(s), 0, "segment {s} was cleaned and holds nothing live");
    assert_eq!(v.audit(&mut d), Ok(()));
    assert_eq!(contents(&mut v, &mut d, big), &data[..95 * BLOCK]);
    let mut v = mounted(&mut d);
    assert_eq!(contents(&mut v, &mut d, big), &data[..95 * BLOCK]);
}

#[test]
fn rename() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let docs = v.create(&mut d, ROOT, b"docs", KIND_DIR).unwrap();
    let sub = v.create(&mut d, docs, b"sub", KIND_DIR).unwrap();
    let a = v.create(&mut d, ROOT, b"a", KIND_FILE).unwrap();
    v.write(&mut d, a, 0, b"alpha").unwrap();
    // Renamed in place: the same node, under the new name only.
    v.rename(&mut d, a, ROOT, b"b").unwrap();
    assert_eq!((v.walk(ROOT, b"b"), v.walk(ROOT, b"a")), (Ok(a), Err(E_NOENT)));
    // Moved into a directory made after it.
    v.rename(&mut d, a, sub, b"c").unwrap();
    assert_eq!(v.walk(ROOT, b"docs/sub/c"), Ok(a));
    assert_eq!(contents(&mut v, &mut d, a), b"alpha");
    assert_eq!((v.stat(sub).unwrap().size, v.stat(ROOT).unwrap().size), (1, 1));
    // Over a file: that one is gone.
    let x = v.create(&mut d, docs, b"x", KIND_FILE).unwrap();
    v.write(&mut d, x, 0, &[7; 9000]).unwrap();
    let live = v.info().live;
    v.rename(&mut d, a, docs, b"x").unwrap();
    assert_eq!((v.walk(ROOT, b"docs/x"), v.stat(x)), (Ok(a), Err(E_NOENT)));
    assert!(v.info().live < live, "the replaced file's blocks died");
    // Not over a directory, nor a directory over a file.
    let e = v.create(&mut d, ROOT, b"e", KIND_DIR).unwrap();
    assert_eq!(v.rename(&mut d, a, ROOT, b"e"), Err(E_EXIST));
    assert_eq!(v.rename(&mut d, e, docs, b"x"), Err(E_EXIST));
    // A directory not below itself, the root not at all, names checked.
    assert_eq!(v.rename(&mut d, docs, sub, b"loop"), Err(E_INVAL));
    assert_eq!(v.rename(&mut d, docs, docs, b"loop"), Err(E_INVAL));
    assert_eq!(v.rename(&mut d, ROOT, docs, b"r"), Err(E_INVAL));
    assert_eq!(v.rename(&mut d, a, ROOT, b".."), Err(E_INVAL));
    assert_eq!(v.rename(&mut d, a, a, b"y"), Err(E_INVAL), "into a file");
    assert_eq!(v.rename(&mut d, a, docs, b"x"), Ok(()), "to itself: nothing");
    // A directory moves with what is in it, below one made after it.
    v.rename(&mut d, docs, e, b"docs2").unwrap();
    assert_eq!(v.walk(ROOT, b"e/docs2/sub"), Ok(sub));
    assert_eq!(v.walk(ROOT, b"e/docs2/x"), Ok(a));
    // All of it, after a roll-forward and after a checkpoint.
    let now = dump(&mut v, &mut d);
    assert_eq!(dump(&mut mounted(&mut d), &mut d), now);
    v.checkpoint(&mut d).unwrap();
    assert_eq!(dump(&mut mounted(&mut d), &mut d), now);
    assert_eq!(v.audit(&mut d), Ok(()));
}

#[test]
fn times() {
    let mut d = MemDisk::segs(64);
    let mut v = mounted(&mut d);
    let t = |v: &Volume, ino| v.stat(ino).unwrap().mtime;
    assert_eq!(t(&v, ROOT), 0, "a new volume's root: not known");
    v.set_time(100);
    let dir = v.create(&mut d, ROOT, b"dir", KIND_DIR).unwrap();
    assert_eq!((t(&v, dir), t(&v, ROOT)), (100, 100), "made, and an entry in the root");
    v.set_time(200);
    let f = v.create(&mut d, dir, b"f", KIND_FILE).unwrap();
    assert_eq!((t(&v, f), t(&v, dir), t(&v, ROOT)), (200, 200, 100), "only its own directory");
    v.set_time(300);
    v.write(&mut d, f, 0, b"x").unwrap();
    assert_eq!((t(&v, f), t(&v, dir)), (300, 200), "written: the file, not its directory");
    v.set_time(400);
    v.truncate(&mut d, f, 0).unwrap();
    assert_eq!(t(&v, f), 400);
    v.set_time(500);
    v.rename(&mut d, f, ROOT, b"g").unwrap();
    assert_eq!((t(&v, f), t(&v, dir), t(&v, ROOT)), (400, 500, 500), "moved: both directories, not the file");
    v.set_time(600);
    v.unlink(&mut d, f).unwrap();
    assert_eq!((t(&v, dir), t(&v, ROOT)), (500, 600));
    v.set_time(700);
    let mut big = vec![1u8; 200_000];
    big[0] = 2;
    let h = v.create(&mut d, dir, b"big", KIND_FILE).unwrap();
    v.write(&mut d, h, 0, &big).unwrap();
    // They survive a roll-forward, a checkpoint and the cleaner.
    let before = dump(&mut v, &mut d);
    assert_eq!(dump(&mut mounted(&mut d), &mut d), before);
    v.checkpoint(&mut d).unwrap();
    v.compact(&mut d).unwrap();
    assert_eq!(dump(&mut mounted(&mut d), &mut d), before);
    assert_eq!(t(&mounted(&mut d), ROOT), 600);
}
