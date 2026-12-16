//! Tasks' Linux processes, the kernel's side.
//!
//! An address space is a process (as in Linux's arch/um): the first time a
//! task runs, the kernel starts this program again as `kiln --um-task`
//! (`task.rs`), joined to it by a socket and sharing the memfd that is
//! physical memory. From then on, running the task means: send it its
//! registers (and its mappings, if its page tables changed), and wait for
//! it to trap back with a system call, a fault or port I/O, or for an
//! interrupt. A trap fills in the task's TrapFrame, which the x86_64 trap
//! handler then takes as if the CPU had pushed it.
//!
//! While a task runs, the kernel is idle, as the CPU would be in user mode.
//! A task interrupted (by the timer, or the UART) keeps running in its
//! process meanwhile; its next trap waits until it is scheduled again.
//!
//! The kernel sees each address space's user pages in a view of its own in
//! this process (a slot of `VIEW_STRIDE` bytes from `VIEW_BASE`, at the
//! same offsets as in the task), mapped when the address space is first
//! touched and again only when its page tables change. `arch::user_addr`
//! turns a user address of the current task into its place in the view, so
//! IPC between tasks costs no mapping at all.

use super::task::{Event, Run, EV_FAULT, EV_PORT_IO, EV_START, EV_SYSCALL, MAX_RUNS, RESUME_SIZE, Resume};
use super::{boot, ports, TrapFrame, CR2, IO_ALLOWED, USER_WINDOW};
use crate::mm::{self, PAGE, PTE_NX, PTE_W};
use crate::KCell;
use std::collections::HashMap;
use std::os::unix::process::CommandExt;

struct Proc {
    pid: i32,
    /// Our end of the socket.
    fd: i32,
    /// It sent a trap (or its start) and waits for its registers back.
    waiting: bool,
    /// Its page tables changed since its mappings were sent.
    dirty: bool,
}

/// The process of each thread: by its address space (top page table) and
/// its slot. A task's threads each have a process of their own, with its
/// own registers, mapping the same memory.
static PROCS: KCell<Option<HashMap<(u64, usize), Proc>>> = KCell::new(None);

fn procs() -> &'static mut HashMap<(u64, usize), Proc> {
    PROCS.get().get_or_insert_with(HashMap::new)
}

/// Where the views of address spaces are: slot i at VIEW_BASE + i *
/// VIEW_STRIDE, holding its user window at the same offsets.
pub const VIEW_BASE: u64 = 0x2000_0000_0000;
pub const VIEW_STRIDE: u64 = 0x8_0000_0000;
pub const VIEW_SLOTS: usize = 64;
const _: () = assert!(USER_WINDOW.1 <= VIEW_STRIDE);

/// An address space's view: its slot, and whether its page tables changed
/// since it was mapped.
struct View {
    slot: usize,
    stale: bool,
}

struct Views {
    of: HashMap<u64, View>,
    free: Vec<usize>,
    /// The current address space's view (pml4, base), for `user_addr`.
    current: (u64, u64),
}
static VIEWS: KCell<Option<Views>> = KCell::new(None);

fn views() -> &'static mut Views {
    VIEWS.get().get_or_insert_with(|| Views {
        of: HashMap::new(),
        free: (0..VIEW_SLOTS).rev().collect(),
        current: (u64::MAX, 0),
    })
}

// ---------------------------------------------------------------------------
// Mappings
// ---------------------------------------------------------------------------

/// The user pages of `pml4` as runs of contiguous memory, with the access
/// the task has (or read/write for everything, for the kernel's view).
/// Device memory (outside the memfd) is left out: there is none here.
fn runs(pml4: u64, kernel_view: bool, out: &mut Vec<Run>) {
    out.clear();
    let mem = boot::memory_bytes();
    mm::for_each_user_page(pml4, |va, pte| {
        let pa = mm::pte_addr(pte);
        if pa + PAGE > mem || va < USER_WINDOW.0 || va + PAGE > USER_WINDOW.1 {
            return;
        }
        let prot = if kernel_view {
            (libc::PROT_READ | libc::PROT_WRITE) as u64
        } else {
            let mut p = libc::PROT_READ;
            if pte & PTE_W != 0 {
                p |= libc::PROT_WRITE;
            }
            if pte & PTE_NX == 0 {
                p |= libc::PROT_EXEC;
            }
            p as u64
        };
        if let Some(r) = out.last_mut() {
            if r.va + r.len == va && r.pa + r.len == pa && r.prot == prot {
                r.len += PAGE;
                return;
            }
        }
        out.push(Run { va, pa, len: PAGE, prot });
    });
}

/// Unmap the whole user window of this process (reserved, not mapped), or
/// of a view of one (`base`, 0 for the window itself).
pub fn clear_window(base: u64) {
    let (lo, hi) = (base + USER_WINDOW.0, base + USER_WINDOW.1);
    let p = unsafe {
        libc::mmap(
            lo as *mut libc::c_void,
            (hi - lo) as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert!(p != libc::MAP_FAILED, "cannot reserve the user window: {}", std::io::Error::last_os_error());
}

/// Map `runs` of the memfd `mem` at their addresses (plus `base`).
pub fn map_runs(mem: i32, runs: &[Run], base: u64) -> bool {
    runs.iter().all(|r| {
        let p = unsafe {
            libc::mmap(
                (base + r.va) as *mut libc::c_void,
                r.len as usize,
                r.prot as i32,
                libc::MAP_SHARED | libc::MAP_FIXED,
                mem,
                r.pa as libc::off_t,
            )
        };
        p != libc::MAP_FAILED
    })
}

/// Where the kernel finds user address `va` of address space `pml4`: in
/// its view, (re)mapped first if it isn't up to date.
pub fn user_addr(pml4: u64, va: u64) -> u64 {
    let v = views();
    if v.current.0 == pml4 {
        if let Some(view) = v.of.get(&pml4) {
            if !view.stale {
                return v.current.1 + va;
            }
        }
    }
    if !v.of.contains_key(&pml4) {
        let slot = v.free.pop().expect("more address spaces than user mode has views for");
        v.of.insert(pml4, View { slot, stale: true });
    }
    let view = v.of.get_mut(&pml4).unwrap();
    let base = VIEW_BASE + view.slot as u64 * VIEW_STRIDE;
    if view.stale {
        let mut r = Vec::new();
        runs(pml4, true, &mut r);
        clear_window(base);
        assert!(map_runs(boot::memfd(), &r, base), "cannot map user memory: {}", std::io::Error::last_os_error());
        view.stale = false;
    }
    v.current = (pml4, base);
    base + va
}

pub fn page_table_changed(pml4: u64) {
    if let Some(view) = views().of.get_mut(&pml4) {
        view.stale = true;
    }
    for (_, p) in procs().iter_mut().filter(|((space, _), _)| *space == pml4) {
        p.dirty = true;
    }
}

/// The address space is gone: so is its process.
pub fn address_space_freed(pml4: u64) {
    let v = views();
    if let Some(view) = v.of.remove(&pml4) {
        clear_window(VIEW_BASE + view.slot as u64 * VIEW_STRIDE);
        v.free.push(view.slot);
    }
    if v.current.0 == pml4 {
        v.current = (u64::MAX, 0);
    }
    let gone: Vec<(u64, usize)> = procs().keys().filter(|(space, _)| *space == pml4).copied().collect();
    for key in gone {
        end(key);
    }
}

/// Thread `tid` of address space `pml4` is gone: so is its process.
pub fn thread_gone(pml4: u64, tid: usize) {
    end((pml4, tid));
}

fn end(key: (u64, usize)) {
    if let Some(p) = procs().remove(&key) {
        unsafe {
            libc::kill(p.pid, libc::SIGKILL);
            libc::close(p.fd);
        }
    }
}

/// An image copy's page (`mm::image_alloc`), mapped in this process.
pub fn map_kernel_page(va: u64, pa: u64) {
    let r = Run { va, pa, len: PAGE, prot: (libc::PROT_READ | libc::PROT_WRITE) as u64 };
    assert!(map_runs(boot::memfd(), &[r], 0), "cannot map an image page: {}", std::io::Error::last_os_error());
}

pub fn unmap_kernel_page(va: u64) {
    unsafe {
        libc::mmap(
            va as *mut libc::c_void,
            PAGE as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED,
            -1,
            0,
        );
    }
}

// ---------------------------------------------------------------------------
// Running a task
// ---------------------------------------------------------------------------

/// Start the process for a new address space.
fn spawn() -> Proc {
    let mut fds = [0i32; 2];
    let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) };
    assert!(r == 0, "socketpair: {}", std::io::Error::last_os_error());
    let (ours, theirs, mem) = (fds[0], fds[1], boot::memfd());
    let exe = std::env::current_exe().expect("can't find this program to start a task");
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(super::task::TASK_ARG)
        .arg(theirs.to_string())
        .arg(mem.to_string())
        // The terminal's input is the UART's, not the tasks'.
        .stdin(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(move || {
            // Keep these two open across exec (they are close-on-exec).
            for fd in [theirs, mem] {
                if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let child = cmd.spawn().expect("can't start a task's process");
    unsafe { libc::close(theirs) };
    Proc { pid: child.id() as i32, fd: ours, waiting: false, dirty: true }
}

static RESUME: KCell<Option<Box<Resume>>> = KCell::new(None);
static RUNS: KCell<Vec<Run>> = KCell::new(Vec::new());

/// Send the process its registers, and its mappings if they changed.
fn resume(key: (u64, usize), tf: &TrapFrame) {
    let pml4 = key.0;
    let p = procs().get_mut(&key).unwrap();
    let msg = RESUME.get().get_or_insert_with(|| Box::new(Resume::EMPTY));
    msg.regs = *tf;
    msg.runs = u64::MAX;
    let mut len = size_of::<TrapFrame>() + 8;
    if p.dirty {
        let r = RUNS.get();
        runs(pml4, false, r);
        assert!(
            r.len() <= MAX_RUNS,
            "task '{}' has its memory in {} pieces; user mode handles {}",
            crate::task::name(crate::task::current()),
            r.len(),
            MAX_RUNS
        );
        msg.run[..r.len()].copy_from_slice(r);
        msg.runs = r.len() as u64;
        len += r.len() * size_of::<Run>();
        p.dirty = false;
    }
    debug_assert!(len <= RESUME_SIZE);
    let n = unsafe { libc::send(p.fd, &**msg as *const Resume as *const libc::c_void, len, libc::MSG_NOSIGNAL) };
    // A process that died is noticed when its trap doesn't come.
    let _ = n;
    p.waiting = false;
}

/// Receive the process's next trap; None if it died.
fn receive(fd: i32) -> Option<Event> {
    let mut ev = Event::default();
    loop {
        let n = unsafe { libc::recv(fd, &mut ev as *mut Event as *mut libc::c_void, size_of::<Event>(), 0) };
        if n == size_of::<Event>() as isize {
            return Some(ev);
        }
        if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return None;
    }
}

/// I/O ports the console driver may use, as on x86_64 (its TSS bitmap).
const DRIVER_PORTS: &[(u16, u16)] = &[(0x3F8, 0x3FF), (0x60, 0x60), (0x64, 0x64), (0x604, 0x605)];

/// Run the current task (address space CR3) until it traps: on return
/// `tf` is its trap frame, as the CPU would have pushed it.
pub fn run_user(tf: &mut TrapFrame) {
    let key = (super::read_cr3(), crate::task::current());
    if !procs().contains_key(&key) {
        let p = spawn();
        procs().insert(key, p);
    }
    if procs()[&key].waiting {
        resume(key, tf);
    }
    loop {
        let fd = procs()[&key].fd;
        if let Some(vector) = super::wait_event(Some(fd)) {
            // An interrupt while the task runs: it carries on in its
            // process, and `tf`'s registers aren't looked at.
            tf.vector = vector;
            tf.error = 0;
            return;
        }
        let Some(ev) = receive(fd) else {
            let tid = crate::task::current();
            kprintln!("kiln: task {} '{}' killed: its Linux process ended", tid, crate::task::name(tid));
            crate::task::exit_current(abi::EXIT_FAULT);
        };
        let p = procs().get_mut(&key).unwrap();
        p.waiting = true;
        match ev.kind {
            EV_START => {
                // Its first entry: the registers the task starts with.
                resume(key, tf);
            }
            EV_SYSCALL => {
                *tf = ev.regs;
                tf.vector = 0x80;
                tf.error = 0;
                return;
            }
            EV_PORT_IO => {
                let (port, size, write, len) =
                    (ev.addr as u16, (ev.addr >> 16) as u8, ev.addr >> 24 & 1 != 0, ev.addr >> 32);
                let allowed = *IO_ALLOWED.get()
                    && DRIVER_PORTS.iter().any(|&(lo, hi)| port >= lo && port as u32 + size as u32 - 1 <= hi as u32);
                *tf = ev.regs;
                if !allowed {
                    // What the TSS bitmap does: #GP.
                    tf.vector = 13;
                    tf.error = 0;
                    return;
                }
                let mask = if size == 4 { 0xFFFF_FFFF } else { (1u64 << (size * 8)) - 1 };
                let v = ports::access(port, size, write.then_some((tf.rax & mask) as u32));
                if !write {
                    // `in eax` zero-extends into rax; the narrower ones merge.
                    tf.rax = if size == 4 { v as u64 } else { tf.rax & !mask | v as u64 & mask };
                }
                tf.rip += len;
                resume(key, tf);
            }
            EV_FAULT => {
                *tf = ev.regs;
                tf.vector = ev.trapno;
                tf.error = ev.err;
                *CR2.get() = ev.addr;
                return;
            }
            k => panic!("task process sent trap kind {k}"),
        }
    }
}
