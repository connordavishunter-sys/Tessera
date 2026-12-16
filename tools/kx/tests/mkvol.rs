//! mkvol: the volume it builds mounts (as the fs server mounts the initial
//! ramdisk) and holds the files it was given; and the ABI's spawn and name
//! server helpers.

use storage::fs::*;
use std::alloc::{Layout, alloc_zeroed};
use std::process::Command;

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

fn volume() -> Box<Volume> {
    unsafe { Box::from_raw(alloc_zeroed(Layout::new::<Volume>()) as *mut Volume) }
}

/// The image as the ramdisk holds it: copied to the start of a zeroed
/// device of `size` bytes.
fn device(image: &[u8], size: usize) -> MemDisk {
    let mut d = MemDisk(vec![[0; BLOCK]; size / BLOCK]);
    for (i, chunk) in image.chunks(BLOCK).enumerate() {
        d.0[i][..chunk.len()].copy_from_slice(chunk);
    }
    d
}

fn mkvol(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mkvol")).current_dir(dir).args(args).output().unwrap()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("kiln-mkvol-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn read_all(v: &mut Volume, d: &mut MemDisk, path: &str) -> Vec<u8> {
    let ino = v.walk(ROOT, path.as_bytes()).unwrap_or_else(|e| panic!("{path}: {}", abi::err_name(e)));
    let mut out = vec![0; v.stat(ino).unwrap().size as usize];
    let n = v.read(d, ino, 0, &mut out).unwrap();
    assert_eq!(n, out.len());
    out
}

#[test]
fn builds_a_volume_that_mounts() {
    let d = scratch("mount");
    let big: Vec<u8> = (0..40_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(d.join("prog.kx"), &big).unwrap();
    std::fs::write(d.join("init"), b"shout pipe filter upper\n").unwrap();
    let out = mkvol(&d, &["-o", "img", "prog.kx=/bin/prog.kx", "init=/etc/init", "init=/etc/deep/er/copy"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let image = std::fs::read(d.join("img")).unwrap();
    // Trimmed: the empty rest of the 4 MiB device isn't in the file.
    assert!(image.len() < 128 << 10 && image.len() % BLOCK == 0, "image is {} bytes", image.len());

    let mut dev = device(&image, 4 << 20);
    let mut v = volume();
    v.mount(&mut dev).unwrap();
    let i = v.info();
    assert!(!i.formatted, "mounting made a new volume instead of reading the image");
    assert_eq!(i.replayed, 0, "it ends with a checkpoint");
    assert_eq!((i.files, i.dirs), (3, 4)); // bin, etc, etc/deep, etc/deep/er
    assert_eq!(read_all(&mut v, &mut dev, "bin/prog.kx"), big);
    assert_eq!(read_all(&mut v, &mut dev, "etc/init"), b"shout pipe filter upper\n");
    assert_eq!(read_all(&mut v, &mut dev, "etc/deep/er/copy"), b"shout pipe filter upper\n");
    // It is an ordinary volume: it takes writes and mounts again after.
    let f = v.create(&mut dev, ROOT, b"new", KIND_FILE).unwrap();
    v.write(&mut dev, f, 0, b"more").unwrap();
    let mut again = volume();
    again.mount(&mut dev).unwrap();
    assert_eq!(read_all(&mut again, &mut dev, "new"), b"more");
    assert_eq!(read_all(&mut again, &mut dev, "bin/prog.kx"), big);
}

#[test]
fn only_mounts_on_a_device_of_its_size() {
    let d = scratch("size");
    std::fs::write(d.join("f"), b"x").unwrap();
    assert!(mkvol(&d, &["-o", "img", "f=/f"]).status.success());
    let image = std::fs::read(d.join("img")).unwrap();
    // On a device of another size the checkpoint doesn't match: a new
    // volume is made, which holds nothing.
    let mut dev = device(&image, 2 << 20);
    let mut v = volume();
    v.mount(&mut dev).unwrap();
    assert!(v.info().formatted);
    assert_eq!(v.info().files, 0);
}

#[test]
fn refuses_what_does_not_fit() {
    let d = scratch("refuse");
    // Bigger than the device.
    std::fs::write(d.join("huge"), vec![1u8; 5 << 20]).unwrap();
    let out = mkvol(&d, &["-o", "img", "huge=/bin/huge"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("/bin/huge") && err.contains("E_FULL"), "{err}");
    // A big file fits on a big enough device.
    let out = mkvol(&d, &["-o", "img", "--size", "16777216", "huge=/bin/huge"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let image = std::fs::read(d.join("img")).unwrap();
    let mut dev = device(&image, 16 << 20);
    let mut v = volume();
    v.mount(&mut dev).unwrap();
    assert_eq!(read_all(&mut v, &mut dev, "bin/huge"), vec![1u8; 5 << 20]);
    let out = mkvol(&d, &["-o", "img", "huge=relative"]);
    assert!(!out.status.success());
    let out = mkvol(&d, &["-o", "img", "missing=/x"]);
    assert!(!out.status.success());
}

#[test]
fn service_names_and_protocols() {
    for ok in ["shout", "a", "s59", "my-svc_2", "fifteen-chars-x"] {
        assert!(abi::proto::names::valid_service_name(ok.as_bytes()), "{ok}");
    }
    for bad in ["", "sixteen-chars-xx", "a b", "a/b", "dot.", "caf\u{e9}"] {
        assert!(!abi::proto::names::valid_service_name(bad.as_bytes()), "{bad}");
    }
    // ep_create takes an index into PROTOCOLS: every protocol has one, and
    // names are unique.
    for (i, p) in abi::PROTOCOLS.iter().enumerate() {
        assert_eq!(abi::protocol_index(p.name), Some(i as u64));
    }
    assert_eq!(abi::protocol_index("nope"), None);
    assert!(abi::protocol_index("names").is_some() && abi::protocol_index("pipe").is_some());
    // Each handle: its slot (4 bytes), the rights it goes without (2) and
    // its name (8); then the flags and the memory limit.
    assert_eq!(core::mem::size_of::<abi::SpawnArgs>(), 8 + 8 + 16 + 8 + abi::ARGS_MAX + 14 * abi::SPAWN_HANDLES + 8 + 8);
}
