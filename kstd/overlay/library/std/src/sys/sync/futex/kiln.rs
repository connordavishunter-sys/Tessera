//! The futex over the kernel's `futex_wait` and `futex_wake`: a thread
//! blocks in the kernel while the word holds the expected value, and a wake
//! (or the timeout) ends the wait.

use crate::sync::atomic::Atomic;
use crate::sys::pal::abi;
use crate::time::Duration;

/// An atomic for use as a futex that is at least 32-bits but may be larger
pub type Futex = Atomic<Primitive>;
/// Must be the underlying type of Futex
pub type Primitive = u32;

/// An atomic for use as a futex that is at least 8-bits but may be larger.
pub type SmallFutex = Atomic<SmallPrimitive>;
/// Must be the underlying type of SmallFutex
pub type SmallPrimitive = u32;

/// Wait while `*futex == expected`; false if `timeout` ran out first.
/// (A spurious early return is allowed: std rechecks.)
pub fn futex_wait(futex: &Atomic<u32>, expected: u32, timeout: Option<Duration>) -> bool {
    // The kernel counts milliseconds: round up, so a short wait isn't a spin.
    let ms = match timeout {
        None => abi::TIMEOUT_NEVER,
        Some(t) => {
            let ms = t.as_nanos().div_ceil(1_000_000);
            u64::try_from(ms).unwrap_or(u64::MAX - 1).min(u64::MAX - 1).max(1)
        }
    };
    abi::syscall3(abi::SYS_FUTEX_WAIT, futex as *const _ as u64, expected as u64, ms) != abi::E_TIMEOUT
}

/// Wake one waiter; true if there was one.
#[inline]
pub fn futex_wake(futex: &Atomic<u32>) -> bool {
    abi::syscall(abi::SYS_FUTEX_WAKE, futex as *const _ as u64, 1) != 0
}

#[inline]
pub fn futex_wake_all(futex: &Atomic<u32>) {
    abi::syscall(abi::SYS_FUTEX_WAKE, futex as *const _ as u64, u32::MAX as u64);
}
