//! The ramdisk: 4 MiB of memory served as a block device (`PROTO_BLOCK`),
//! one 128-byte piece per message. It holds the file system's log, so the
//! fs server can die and come back without losing anything. What it holds
//! is RAM: it is gone when the ramdisk itself restarts (or the machine
//! does), and the fs server then writes the volume back from its memory.
//!
//! It starts out holding the initial ramdisk image the loader read
//! (`\kiln\initrd.img`, a volume the build made with the programs and
//! `/etc/init`), or nothing.
//!
//! Only the fs server may write (`R_BLK_WRITE`, checked by the kernel);
//! glaze may read and crash it.
#![no_std]
#![no_main]

use abi::fs::PIECE;
use ulib::*;

ulib::entry!(main);

const SIZE: usize = 4 << 20;
const PIECES: u64 = (SIZE / PIECE) as u64;

fn main() {
    let base = mem_alloc((SIZE / 4096) as u64);
    if is_err(base) {
        // Without memory there is no disk: answer every call with the error.
        serve(None, base);
    }
    // mem_alloc's pages are zeroed and stay ours until we die.
    let disk = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, SIZE) };
    let mut n = 0;
    while n < SIZE {
        let got = initrd_read(n as u64, &mut disk[n..]);
        if got == 0 || is_err(got) {
            break;
        }
        n += got as usize;
    }
    serve(Some(disk), 0);
}

fn serve(mut disk: Option<&mut [u8]>, why: u64) -> ! {
    let mut m = Message::new(0);
    loop {
        let r = recv(H_SERVICE, &mut m);
        if is_err(r) {
            continue;
        }
        for &h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(h as u64); // nothing here takes handles
        }
        m.handles = [0, 0];
        let piece = m.args[0];
        m.label = match (m.label, disk.as_deref_mut()) {
            (BLK_CRASH, _) => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            (_, None) => {
                m.len = 0;
                why
            }
            (BLK_INFO, Some(_)) => {
                m.args[0] = PIECES;
                m.args[1] = PIECE as u64;
                m.len = 0;
                0
            }
            (BLK_READ, Some(d)) if piece < PIECES => {
                let at = piece as usize * PIECE;
                m.set_bytes(&d[at..at + PIECE]);
                0
            }
            (BLK_WRITE, Some(d)) if piece < PIECES && m.len == PIECE as u64 => {
                let at = piece as usize * PIECE;
                d[at..at + PIECE].copy_from_slice(&m.data[..PIECE]);
                m.len = 0;
                0
            }
            _ => {
                m.len = 0;
                E_INVAL // past the end, or not a whole piece
            }
        };
        if r != 0 {
            reply(r, &m);
        }
    }
}
