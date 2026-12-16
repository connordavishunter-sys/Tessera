//! The kernel: what it says about the system (`ps`, `stats`), and tests of
//! its protections (`regs`: registers kept across system calls; `crash`:
//! what a task must not be able to do).

use crate::*;

pub(crate) fn ps() {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    println!("\x1b[1m TID  NAME        STATE           CPU%  PAGES    MEM  LIMIT  RESTARTS  PRIV  BASE\x1b[0m");
    for tid in 0..si.max_tasks {
        let mut t = TaskInfo::default();
        if task_info(tid, &mut t) != 0 || t.state == TASK_FREE {
            continue;
        }
        let len = t.name.iter().position(|&c| c == 0).unwrap_or(16);
        let name = core::str::from_utf8(&t.name[..len]).unwrap_or("?");
        // A thread: its task's name and which thread it is. Its pages are
        // its stack; the rest is its task's.
        let name = Name(name, t.thread);
        let pct = t.cpu_ns * 1000 / si.uptime_ns.max(1);
        let mut privs = [b'-'; 4];
        for (i, (bit, c)) in PRIV_LETTERS.iter().enumerate() {
            if t.privileges & bit != 0 {
                privs[i] = *c as u8;
            }
        }
        println!(
            " {:>3}  {:<10}  {:<14} {:>3}.{}  {:>5}  {:>5}  {:>5}  {:>8}  {}  {:#x}",
            tid,
            name,
            task_state_name(t.state),
            pct / 10,
            pct % 10,
            t.user_pages,
            t.mem_pages,
            Limit(t.mem_limit),
            t.restarts,
            core::str::from_utf8(&privs).unwrap_or("?"),
            t.base
        );
    }
}

/// A task's name, or a thread's (`name/n`), without the heap.
struct Name<'a>(&'a str, u64);

impl core::fmt::Display for Name<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        if self.1 == 0 {
            return f.pad(self.0);
        }
        let mut buf = [0u8; 24];
        let mut w = Buf(&mut buf, 0);
        let _ = core::fmt::Write::write_fmt(&mut w, format_args!("{}/{}", self.0, self.1));
        let n = w.1;
        f.pad(core::str::from_utf8(&buf[..n]).unwrap_or("?"))
    }
}

struct Buf<'a>(&'a mut [u8], usize);

impl core::fmt::Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.0.len() - self.1);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}

/// A memory limit in pages, `-` for none.
struct Limit(u64);

impl core::fmt::Display for Limit {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        if self.0 == u64::MAX { "-".fmt(f) } else { self.0.fmt(f) }
    }
}

pub(crate) fn stats() {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let ms = si.uptime_ns / 1_000_000;
    println!("uptime        {}.{:03} s (TSC {} MHz)", ms / 1000, ms % 1000, si.tsc_hz / 1_000_000);
    println!("timer irqs    {} (tickless: only when a timeout or time slice is due)", si.timer_irqs);
    if si.rtc_ns == 0 {
        println!("cmos clock    none");
    } else {
        println!("cmos clock    {} s since 1970 at {} us uptime", si.rtc_secs, si.rtc_ns / 1000);
    }
    println!(
        "memory        {} KiB free of {} KiB ({} MiB), {} KiB in task page tables",
        si.free_frames * 4,
        si.total_frames * 4,
        si.total_frames / 256,
        si.table_frames * 4
    );
    println!("dma pool      {} of {} pages in use", si.dma_used, si.dma_pages);
    println!("shared memory {} objects, {} pages", si.mem_objects, si.mem_pages);
    println!("ctx switches  {}", si.ctx_switches);
    println!("ipc messages  {}", si.ipc_messages);
    println!("syscalls      {}", si.syscalls);
    println!("spawned       {} tasks since boot", si.spawned);
    println!("glaze image   at {:#x} (as glaze sees it)", image_base());
}

/// Fill every general-purpose register (except rsp, and rax/rcx/r11, which
/// `syscall` uses) with a pattern, make a system call, and compare.
pub(crate) fn regs(n: u64) {
    const NAMES: [&str; 12] = ["rbx", "rdx", "rsi", "rdi", "rbp", "r8", "r9", "r10", "r12", "r13", "r14", "r15"];
    for i in 0..n {
        let want: [u64; 12] = core::array::from_fn(|r| 0x5A5A_0000_0000_0000 ^ (i << 8) ^ r as u64);
        let mut got = want;
        let p = got.as_mut_ptr();
        // rbx and rbp can't be asm operands, so the block loads and stores
        // all twelve itself. `p` comes in r15 (loaded last) and is kept on
        // the stack across the call.
        unsafe {
            core::arch::asm!(
                "push rbx", "push rbp", "push r15",
                "mov rbx, [r15]", "mov rdx, [r15+8]", "mov rsi, [r15+16]", "mov rdi, [r15+24]",
                "mov rbp, [r15+32]", "mov r8, [r15+40]", "mov r9, [r15+48]", "mov r10, [r15+56]",
                "mov r12, [r15+64]", "mov r13, [r15+72]", "mov r14, [r15+80]", "mov r15, [r15+88]",
                "syscall",
                "mov rax, [rsp]",
                "mov [rax], rbx", "mov [rax+8], rdx", "mov [rax+16], rsi", "mov [rax+24], rdi",
                "mov [rax+32], rbp", "mov [rax+40], r8", "mov [rax+48], r9", "mov [rax+56], r10",
                "mov [rax+64], r12", "mov [rax+72], r13", "mov [rax+80], r14", "mov [rax+88], r15",
                "pop r15", "pop rbp", "pop rbx",
                inout("r15") p => _,
                inout("rax") SYS_YIELD => _,
                out("rcx") _, out("rdx") _, out("rsi") _, out("rdi") _, out("r8") _, out("r9") _,
                out("r10") _, out("r11") _, out("r12") _, out("r13") _, out("r14") _,
            );
        }
        for r in 0..12 {
            if got[r] != want[r] {
                println!("regs: {} changed across system call {}: {:#x} -> {:#x}", NAMES[r], i, want[r], got[r]);
                return;
            }
        }
    }
    println!("regs: {} system calls preserved all 12 registers", n);
}

pub(crate) fn crash(what: &str) {
    match what {
        "kernel" => {
            let addr = 0xFFFF_FFFF_8000_0000u64;
            println!("reading kernel memory at {:#x} from user mode...", addr);
            let v = unsafe { core::ptr::read_volatile(addr as *const u64) };
            println!("read {:#x}?! isolation is broken", v);
        }
        "nx" => {
            // A `ret` instruction in a stack buffer: harmless if it runs.
            let mut code = [0u8; 16];
            code[0] = 0xC3;
            let code = core::hint::black_box(&mut code);
            println!("jumping to code on the stack at {:#x}...", code.as_ptr() as u64);
            let f: extern "C" fn() = unsafe { core::mem::transmute(code.as_ptr()) };
            f();
            println!("ran code on the stack?! NX is not enforced");
        }
        "wx" => {
            let addr = core::hint::black_box(crash as *const () as *mut u8);
            println!("writing to my own code at {:#x}...", addr as u64);
            unsafe { core::ptr::write_volatile(addr, 0xC3) };
            println!("wrote to code?! text is writable");
        }
        "rodata" => {
            // A `ret` instruction in read-only data: harmless if it runs.
            static RET: [u8; 1] = [0xC3];
            let code = core::hint::black_box(&RET);
            println!("jumping to read-only data at {:#x}...", code.as_ptr() as u64);
            let f: extern "C" fn() = unsafe { core::mem::transmute(code.as_ptr()) };
            f();
            println!("ran read-only data?! it is executable");
        }
        "data" => {
            // A `ret` instruction in writable data: harmless if it runs.
            static RET: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0xC3);
            let code = core::hint::black_box(RET.as_ptr());
            println!("jumping to writable data at {:#x}...", code as u64);
            let f: extern "C" fn() = unsafe { core::mem::transmute(code) };
            f();
            println!("ran writable data?! it is executable");
        }
        "int80" => {
            println!("trying the old int 0x80 system call gate...");
            unsafe { core::arch::asm!("int 0x80", in("rax") SYS_YIELD) };
            println!("int 0x80 still works?! the gate should be gone");
        }
        _ => println!("crash: unknown kind '{}' (kernel, nx, wx, rodata, data or int80)", what),
    }
}
