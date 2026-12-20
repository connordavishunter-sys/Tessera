//! System calls and synchronous IPC: the dispatch, and the two copies to
//! and from user memory, here; the calls themselves in `ipc`, `tasks`,
//! `info` and `device`.
//!
//! IPC is a rendezvous on endpoints, named through handles (see cap.rs):
//! `send` on a client handle blocks until the endpoint's owner takes the
//! message, `recv` on an owner handle blocks until a client sends. `call` =
//! send + wait for `reply`, as one operation, which is how clients talk to
//! servers; `recv` hands the server a reply handle for it. `reply` never
//! blocks. Messages are fixed-size (256 bytes) and copied by the kernel.
//!
//! send, recv and call take a timeout in milliseconds (`TIMEOUT_NEVER` to
//! wait forever, 0 to fail with `E_TIMEOUT` instead of blocking). For call it
//! covers the whole operation, including the wait for the reply.

use crate::arch;
use crate::cap::{self, Handle, Kind};
use crate::mm::{self, PAGE, PTE_DEVICE, PTE_U, PTE_W, PTE_WC};
use crate::task::{self, MAX_TASKS, State};
use crate::trace;
use crate::arch::TrapFrame;
use abi::*;
use core::mem::size_of;

mod device;
mod info;
mod ipc;
mod tasks;

use device::*;
use info::*;
use ipc::*;
use tasks::*;

pub(super) const MSG_SIZE: u64 = size_of::<Message>() as u64;

pub fn dispatch(f: &mut TrapFrame) {
    task::k().syscalls += 1;
    let (a, b, c) = f.syscall_args();
    let (nr, cur) = (f.syscall_nr(), task::current());
    let ret = match nr {
        SYS_SEND => send(a, b, c, false),
        SYS_CALL => send(a, b, c, true),
        SYS_RECV => recv(a, b, c),
        SYS_REPLY => reply(a, b),
        SYS_YIELD => {
            task::schedule();
            0
        }
        SYS_EXIT => task::exit_current(a & 0xFF),
        SYS_IRQ_REGISTER => irq_register(a, b),
        SYS_TASK_INFO => task_info(a, b),
        SYS_SYSINFO => sysinfo(a),
        SYS_MAP_FRAMEBUFFER => map_framebuffer(a),
        SYS_SLEEP => sleep(a),
        SYS_HANDLE_MINT => cap::mint(task::me(), a, b, c),
        SYS_HANDLE_DUP => cap::dup(task::me(), a, b),
        SYS_HANDLE_CLOSE => handle_close(a),
        SYS_MEM_CREATE => cap::mem_create(task::me(), a),
        SYS_MEM_MAP => cap::mem_map(task::me(), a, b, c),
        SYS_MEM_UNMAP => crate::shm::unmap(task::me(), a),
        SYS_MEM_REVOKE => cap::mem_revoke(task::me(), a),
        SYS_HANDLE_INFO => handle_info(a, b),
        SYS_HANDLE_FIND => cap::find(task::me(), a),
        SYS_TRACE => trace_ctl(a, b),
        SYS_TRACE_READ => trace_read(a, b, c),
        SYS_POWER => power(a),
        SYS_KLOG_READ => klog_read(a, b, c),
        SYS_KLOG_SERIAL => klog_serial(a),
        SYS_NOTIFY => notify(a, b),
        SYS_TIMER => timer(a, b, c),
        SYS_PCI_INFO => pci_info(a, b),
        SYS_PCI_CLAIM => pci_call(|t| crate::platform::pci::claim(t, a as usize)),
        SYS_PCI_CONFIG_READ => pci_call(|t| crate::platform::pci::config_read(t, a as usize, b, c)),
        SYS_PCI_CONFIG_WRITE => pci_call(|t| crate::platform::pci::config_write(t, a as usize, b, c)),
        SYS_PCI_MAP_BAR => pci_call(|t| crate::platform::pci::map_bar(t, a as usize, b)),
        SYS_PCI_MSI => pci_call(|t| pci_msi(t, a as usize, b)),
        SYS_DMA_ALLOC => pci_call(|t| dma_alloc(t, a, b)),
        SYS_MEM_ALLOC => crate::platform::firmware::mem_alloc(a),
        SYS_PHYS_MAP => crate::platform::firmware::phys_map(a, b),
        SYS_PORT_IO => crate::platform::firmware::port_io(a, b),
        SYS_PCI_ADDR_CONFIG => crate::platform::firmware::pci_addr_config(a, b),
        SYS_IRQ_DONE => irq_done(a),
        SYS_EP_CREATE => cap::ep_create(task::me(), a),
        SYS_SPAWN => spawn(a),
        SYS_TASK_WAIT => task_wait(a, b),
        SYS_TASK_KILL => task_kill(a),
        SYS_TASK_ARGS => task_args(a, b),
        SYS_INITRD_READ => initrd_read(a, b, c),
        SYS_THREAD_CREATE => thread_create(a, b, c),
        SYS_THREAD_EXIT => task::exit_thread(a & 0xFF),
        SYS_FUTEX_WAIT => futex_wait(a, b, c),
        SYS_FUTEX_WAKE => futex_wake(a, b),
        SYS_SET_TLS => set_tls(a),
        _ => E_INVAL,
    };
    f.set_syscall_result(ret);
    // A verbose kernel log names every system call the kernel refused for
    // lack of a right, the protocol checks' included. (A server's own
    // refusals travel in its reply message, so they aren't counted.)
    if abi::config::KERNEL_LOG_VERBOSE && ret == E_PERM {
        let what = match nr {
            SYS_SEND => "send",
            SYS_CALL => "call",
            SYS_RECV => "recv",
            SYS_REPLY => "reply",
            _ => "syscall",
        };
        kprintln!("kiln: task {} '{}': {} {} (args {:#x}, {:#x}) refused: E_PERM", cur, task::name(cur), what, nr, a, b);
    }
}

pub(super) fn cur_pml4() -> u64 {
    let k = task::k();
    k.tasks[k.current].pml4
}

/// Copy a `T` from user memory in the *current* address space. These two
/// functions are the main places the kernel touches user pages (SMAP); each
/// such access goes through `arch::user_addr`, where user mode finds the
/// task's memory (on x86_64 it is the address itself).
pub(super) fn read_user<T: Copy>(ptr: u64) -> Option<T> {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, false) {
        return None;
    }
    let p = arch::user_addr(ptr) as *const T;
    Some(arch::user_access(|| unsafe { core::ptr::read_unaligned(p) }))
}

/// Copy `v` to user memory in the *current* address space.
pub(super) fn write_user<T: Copy>(ptr: u64, v: T) -> bool {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, true) {
        return false;
    }
    let p = arch::user_addr(ptr) as *mut T;
    arch::user_access(|| unsafe { core::ptr::write_unaligned(p, v) });
    true
}

/// The time (ns since boot) at which a wait of `ms` milliseconds expires,
/// or 0 for never. The one-shot timer is set for it, so the wait ends as
/// soon after as the interrupt can be taken.
pub(super) fn deadline(ms: u64) -> u64 {
    if ms == TIMEOUT_NEVER {
        return 0;
    }
    let d = arch::now_ns().saturating_add(ms.saturating_mul(1_000_000)).max(1);
    let k = task::k();
    k.next_deadline = k.next_deadline.min(d);
    d
}
