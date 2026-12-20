//! Thread-local storage: a block for each thread, and the thread pointer
//! (the kernel's `set_tls`, the x86_64 FS base) pointing into it.
//!
//! This is the x86_64 ELF layout ("variant II"): the thread's variables
//! sit just below the thread pointer, at the offsets the linker worked
//! out, and `%fs:0` holds the thread pointer itself. user/pie.ld says what
//! to copy: `.tdata`'s bytes are the initial values, the rest of the
//! block (`.tbss`) starts as zeros, and `__tls_info` has the three sizes.
//!
//! ```text
//!   block                         thread pointer
//!   |<-------- tls_size ---------->|<-- TCB -->|
//!   | .tdata copy | .tbss zeros | pad | self ptr ...
//! ```

use crate::alloc::{Layout, alloc_zeroed, dealloc};
use crate::sys::pal::abi;

unsafe extern "C" {
    /// The initial values of the thread-locals (user/pie.ld).
    static __tdata_begin: u8;
    /// `[bytes of .tdata, bytes of the whole block, alignment]`.
    static __tls_info: [u64; 3];
}

/// The thread control block after the thread pointer: its first word is
/// the thread pointer itself (what `%fs:0` reads, which compilers use to
/// find a thread's variables). The rest is room for a C library's.
const TCB_SIZE: usize = 64;

/// A thread's block, to give back when the thread ends.
pub struct Block {
    base: *mut u8,
    layout: Layout,
}

/// Make the calling thread's block and point its thread pointer at it.
///
/// # Safety
/// Once per thread, before the thread touches a thread-local, and with the
/// allocator usable.
pub unsafe fn init_thread() -> Block {
    // SAFETY: the linker script defines these; plain numbers, not relocated.
    let [filesz, memsz, align] = unsafe { crate::ptr::read_volatile(&raw const __tls_info) };
    let (filesz, memsz) = (filesz as usize, memsz as usize);
    let align = (align as usize).max(16);
    // The thread pointer sits at the end of the variables, rounded up so
    // they keep their alignment (the linker counts offsets back from there).
    let tp_off = memsz.next_multiple_of(align);
    let layout = Layout::from_size_align(tp_off + TCB_SIZE, align).unwrap();
    // SAFETY: the layout isn't empty. Zeroed: .tbss, and the padding.
    let base = unsafe { alloc_zeroed(layout) };
    if base.is_null() {
        abi::exit(101); // no memory for the thread's own variables
    }
    // SAFETY: `filesz` bytes of template, inside the block (filesz <= memsz).
    unsafe { crate::ptr::copy_nonoverlapping(&raw const __tdata_begin, base, filesz) };
    let tp = unsafe { base.add(tp_off) };
    // SAFETY: inside the block, aligned (`align` >= 16).
    unsafe { (tp as *mut usize).write(tp as usize) };
    if abi::syscall(abi::SYS_SET_TLS, tp as u64, 0) != 0 {
        abi::exit(101);
    }
    Block { base, layout }
}

/// The thread has run its last thread-local destructor: take the thread
/// pointer away and free the block.
///
/// # Safety
/// Nothing of the thread's may touch a thread-local afterwards.
pub unsafe fn exit_thread(b: Block) {
    abi::syscall(abi::SYS_SET_TLS, 0, 0);
    unsafe { dealloc(b.base, b.layout) };
}
