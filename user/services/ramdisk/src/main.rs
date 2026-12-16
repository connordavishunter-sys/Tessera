//! The ramdisk: memory served as a block device (`proto::block::PROTOCOL`), 12 MiB
//! unless kiln.kconfig's `RAMDISK_MIB` says otherwise.
//! It holds the file system's log.
//!
//! The storage is `OBJECTS` memory objects of 1 MiB. The fs server asks
//! for handles to them (`proto::block::STORAGE`) and maps them, and from then on
//! reads and writes the device as memory, with no message per block. Its
//! references keep the storage alive when the ramdisk dies, and it gives
//! them to the new ramdisk (`proto::block::ADOPT`), which serves the same bytes: a
//! ramdisk restart loses nothing. Only the fs server dying as well (or
//! the machine) loses them.
//!
//! It starts out holding the initial ramdisk image the loader read
//! (`\kiln\initrd.img`, a volume the build made with the programs and
//! `/etc/init`), or nothing. Glaze reads it a piece at a time.
//!
//! Only the fs server may write or take the storage (`proto::block::R_WRITE`,
//! checked by the kernel); glaze may read and crash it.
#![no_std]
#![no_main]

use abi::fs::PIECE;
use ulib::*;

ulib::entry!(main);

const OBJECTS: usize = abi::config::RAMDISK_MIB as usize;
const OBJECT: usize = proto::block::OBJECT_PAGES as usize * 4096;
const SIZE: usize = OBJECTS * OBJECT;
const PIECES: u64 = (SIZE / PIECE) as u64;

/// The storage: a handle to each object and where it is mapped.
struct Storage {
    h: [u64; OBJECTS],
    va: [u64; OBJECTS],
}

impl Storage {
    /// `n` bytes at `at`, which don't cross an object's end.
    fn bytes(&mut self, at: usize, n: usize) -> &mut [u8] {
        let (o, off) = (at / OBJECT, at % OBJECT);
        unsafe { core::slice::from_raw_parts_mut((self.va[o] as usize + off) as *mut u8, n.min(OBJECT - off)) }
    }
}

fn make() -> Result<Storage, u64> {
    let mut s = Storage { h: [0; OBJECTS], va: [0; OBJECTS] };
    for i in 0..OBJECTS {
        let h = mem_create(proto::block::OBJECT_PAGES);
        if is_err(h) {
            return Err(h);
        }
        let va = mem_map(h);
        if is_err(va) {
            return Err(va);
        }
        (s.h[i], s.va[i]) = (h, va);
    }
    // Fresh objects are zeroed; the image goes at the start.
    let mut n = 0;
    while n < SIZE {
        let got = initrd_read(n as u64, s.bytes(n, SIZE - n));
        if got == 0 || is_err(got) {
            break;
        }
        n += got as usize;
    }
    Ok(s)
}

fn main() {
    match make() {
        Ok(mut s) => serve(Some(&mut s), 0),
        // Without memory there is no disk: answer every call with the error.
        Err(e) => serve(None, e),
    }
}

/// Take `h` as object `o`, if it is a writable storage object.
fn adopt(s: &mut Storage, o: usize, h: u64) -> Result<(), u64> {
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY || hi.badge != proto::block::OBJECT_PAGES || hi.rights & R_MEM_WRITE == 0 {
        return Err(E_INVAL);
    }
    let va = mem_map(h);
    if is_err(va) {
        return Err(va);
    }
    mem_unmap(s.va[o]);
    handle_close(s.h[o]);
    (s.h[o], s.va[o]) = (h, va);
    Ok(())
}

fn serve(mut store: Option<&mut Storage>, why: u64) -> ! {
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        let got = m.handles;
        m.handles = [0, 0];
        let mut kept = [false; 2];
        let arg = m.args[0];
        m.label = match (m.label, store.as_deref_mut()) {
            (proto::block::CRASH, _) => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            (_, None) => {
                m.len = 0;
                why
            }
            (proto::block::INFO, Some(_)) => {
                proto::block::Info { pieces: PIECES, piece_size: PIECE as u64, flags: 0 }.put(&mut m);
                m.len = 0;
                0
            }
            (proto::block::READ, Some(s)) if arg < PIECES => {
                let mut buf = [0u8; PIECE];
                buf.copy_from_slice(s.bytes(arg as usize * PIECE, PIECE));
                m.set_bytes(&buf);
                0
            }
            (proto::block::WRITE, Some(s)) if arg < PIECES && m.len == PIECE as u64 => {
                s.bytes(arg as usize * PIECE, PIECE).copy_from_slice(&m.data[..PIECE]);
                m.len = 0;
                0
            }
            (proto::block::STORAGE, Some(s)) if (arg as usize) * 2 < OBJECTS => {
                m.len = 0;
                m.args[0] = OBJECTS as u64;
                let mut r = 0;
                for k in 0..2 {
                    let o = arg as usize * 2 + k;
                    if o < OBJECTS && r == 0 {
                        let h = handle_dup(s.h[o], R_GRANT | R_MEM_WRITE);
                        if is_err(h) {
                            r = h;
                        } else {
                            m.handles[k] = h as u32;
                        }
                    }
                }
                r
            }
            (proto::block::ADOPT, Some(s)) if (arg as usize) * 2 < OBJECTS => {
                m.len = 0;
                let mut r = 0;
                for k in 0..2 {
                    let o = arg as usize * 2 + k;
                    if o < OBJECTS && got[k] != 0 {
                        match adopt(s, o, got[k] as u64) {
                            Ok(()) => kept[k] = true,
                            Err(e) => r = e,
                        }
                    }
                }
                r
            }
            _ => {
                m.len = 0;
                E_INVAL // past the end, or not a whole piece
            }
        };
        for (k, &h) in got.iter().enumerate() {
            if h != 0 && !kept[k] {
                handle_close(h as u64);
            }
        }
        let mine = m.handles;
        if m.label != 0 {
            m.handles = [0, 0];
        }
        if r != 0 {
            reply(r, &m);
        }
        // The copies a reply carried are the caller's now.
        for h in mine.into_iter().filter(|&h| h != 0) {
            handle_close(h as u64);
        }
    }
}
