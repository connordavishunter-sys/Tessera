//! Random bytes come from the virtio entropy driver, through the handle
//! called `rng` that the `random` permission is (docs/apps.md). Without it
//! `fill_bytes` panics, but `HashMap`'s keys still get what they can: the
//! time stamp counter and addresses (the kernel loads each task at a random
//! base).

use crate::ptr;
use crate::sys::pal::abi::{self, Message};

/// Label of the rng protocol's READ (abi/src/proto/rng.rs).
const READ: u64 = 1;

fn try_fill(buf: &mut [u8]) -> bool {
    let h = abi::handle("rng");
    if h == 0 {
        return false;
    }
    for chunk in buf.chunks_mut(abi::MSG_DATA) {
        let mut m = Message::new(READ);
        m.args[0] = chunk.len() as u64;
        // The driver may give fewer bytes than asked for: ask until done.
        let mut done = 0;
        while done < chunk.len() {
            m.len = 0;
            m.args[0] = (chunk.len() - done) as u64;
            if abi::call(h, &mut m) != 0 || m.bytes().is_empty() {
                return false;
            }
            let n = m.bytes().len().min(chunk.len() - done);
            chunk[done..done + n].copy_from_slice(&m.bytes()[..n]);
            done += n;
        }
    }
    true
}

pub fn fill_bytes(buf: &mut [u8]) {
    if !try_fill(buf) {
        panic!("random data needs the `random` permission (the `rng` handle)");
    }
}

pub fn hashmap_random_keys() -> (u64, u64) {
    let mut keys = [0u8; 16];
    if try_fill(&mut keys) {
        let (a, b) = keys.split_at(8);
        return (u64::from_le_bytes(a.try_into().unwrap()), u64::from_le_bytes(b.try_into().unwrap()));
    }
    let stack = 0u8;
    let heap = Box::new(0u8);
    let tsc = unsafe { crate::arch::x86_64::_rdtsc() };
    let k1 = ptr::from_ref(&stack).addr() as u64 ^ tsc.rotate_left(32);
    let k2 = ptr::from_ref(&*heap).addr() as u64 ^ tsc;
    (k1, k2)
}
