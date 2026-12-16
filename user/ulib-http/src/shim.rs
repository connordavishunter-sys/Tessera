//! The C library calls ring makes, through getrandom: kiln has no C
//! library, so this crate provides them (for fetch and tpkg).
//!
//! On Linux, getrandom (0.2) asks the kernel with `syscall(SYS_getrandom)`
//! and falls back to reading `/dev/urandom` (`open`, `poll`, `read`,
//! `close`, under a pthread mutex) if that fails. Here the system call is
//! answered with RDRAND, or with the virtio entropy driver when the CPU
//! has no RDRAND; the fallback's calls all fail (they never run while the
//! system call works).

use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

const SYS_GETRANDOM: i64 = 318;
const EIO: i32 = 5;
const ENOSYS: i32 = 38;

static ERRNO: AtomicI32 = AtomicI32::new(0);
/// The entropy driver's handle (0: none), for a CPU without RDRAND.
pub static RNG: AtomicU64 = AtomicU64::new(0);

fn fail(e: i32) -> i64 {
    ERRNO.store(e, Ordering::Relaxed);
    -1
}

fn has_rdrand() -> bool {
    core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0
}

fn rdrand() -> Option<u64> {
    // RDRAND may come back empty when asked fast enough; retry, as Intel advises.
    for _ in 0..10 {
        let mut v = 0u64;
        if unsafe { core::arch::x86_64::_rdrand64_step(&mut v) } == 1 {
            return Some(v);
        }
    }
    None
}

/// Fill `buf` with random bytes.
pub fn fill(buf: &mut [u8]) -> bool {
    if has_rdrand() {
        for chunk in buf.chunks_mut(8) {
            let Some(v) = rdrand() else { return false };
            chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]);
        }
        return true;
    }
    let h = RNG.load(Ordering::Relaxed);
    if h == 0 {
        return false;
    }
    let mut got = [0u8; abi::MSG_DATA];
    for chunk in buf.chunks_mut(abi::MSG_DATA) {
        match ulib::proto::rng::read(h, chunk.len() as u64, &mut got) {
            Ok(n) if n == chunk.len() => chunk.copy_from_slice(&got[..n]),
            _ => return false,
        }
    }
    true
}

/// `syscall(n, a, b, c)`: a variadic function in C, but on x86-64 its
/// integer arguments come in the same registers either way.
#[unsafe(no_mangle)]
extern "C" fn syscall(n: i64, buf: *mut u8, len: usize, _flags: u32) -> i64 {
    if n != SYS_GETRANDOM {
        return fail(ENOSYS);
    }
    if len == 0 {
        return 0; // getrandom's "is the call there?" probe
    }
    let b = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    if fill(b) { len as i64 } else { fail(EIO) }
}

#[unsafe(no_mangle)]
extern "C" fn __errno_location() -> *mut i32 {
    ERRNO.as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn open(_path: *const u8, _flags: i32, _mode: u32) -> i32 {
    fail(ENOSYS) as i32
}

#[unsafe(no_mangle)]
extern "C" fn read(_fd: i32, _buf: *mut u8, _len: usize) -> isize {
    fail(ENOSYS) as isize
}

#[unsafe(no_mangle)]
extern "C" fn poll(_fds: *mut u8, _n: u64, _ms: i32) -> i32 {
    fail(ENOSYS) as i32
}

#[unsafe(no_mangle)]
extern "C" fn close(_fd: i32) -> i32 {
    fail(ENOSYS) as i32
}

#[unsafe(no_mangle)]
extern "C" fn pthread_mutex_lock(_m: *mut u8) -> i32 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn pthread_mutex_unlock(_m: *mut u8) -> i32 {
    0
}
