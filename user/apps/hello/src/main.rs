//! hello: a program that isn't a boot task. It lives in the initial
//! ramdisk (`/bin/hello.kx`) and runs only when someone spawns it; it does
//! what its arguments say, to show what a spawned task can and can't do:
//!
//! - (none): say who it is;
//! - `exit <n>`: end with exit status n;
//! - `crash`: fault;
//! - `sleep <ms>`: sleep, then end;
//! - `forever`: sleep until killed; `spin`: run until killed;
//! - `end`: end the task behind the task handle glaze passed first
//!   (`arg1`; say `run +%1 hello end`), and wait for it, saying what the
//!   kernel allowed (each needs its right: KILL, WAIT);
//! - `handles`: list the handles it was given (slot, name, kind and
//!   protocol);
//! - `find <name>`: say which slot its handle called name is in;
//! - `power`: try to reboot through its console handle (it has no right to);
//! - `spawn`: try to spawn a task (it has no right to);
//! - `shm [write|unmap]`: map the memory object glaze passed first
//!   (`arg1`),
//!   check glaze's pattern in it, then write to it (with `write`: a mark in
//!   the second word of each page; without: anywhere, which faults if the
//!   handle lacks `R_MEM_WRITE`; with `unmap`: unmap it and read it, which
//!   faults);
//! - `hoard`: make memory objects until the kernel refuses (a task may
//!   have `MEM_OBJECTS` alive), then close them;
//! - `shm part <first> <pages>`: try ranges the kernel refuses, map those
//!   pages of it, check the pattern there, and read the page after them
//!   (which faults);
//! - `shm hold <ms>`: map it, sleep, then say what became of the handle,
//!   try to map and copy it, and read the mapping (which faults if glaze
//!   revoked the object meanwhile);
//! - `probe <a> <ms>`: say what handle a reaches, close it, and crash
//!   after ms (started with -r, each restart probes it again);
//! - `rng <slot> <n> <at> <ms>`: when the uptime reaches `at` ms (so
//!   several started one after another read at the same time), n reads of
//!   16 bytes from the rng driver through handle `slot`; then, after ms
//!   more (so several don't print over each other), each read's first 4
//!   bytes;
//! - `lookup <name> <text>`: look a service up in the name server and send
//!   it the text (a pipe is connected to this task's console and gets
//!   OPEN, DATA, END; a console gets WRITE);
//! - `fpu <seed> <rounds> <spins>`: say what FPU state it started with and
//!   do some floating point; then fill the SSE registers (AVX's, if the
//!   kernel turned AVX on) with values made from the seed, and set MXCSR
//!   and the x87 control word to unusual values. Each round spins with them
//!   in the registers, then yields (odd rounds sleep 1 ms), and checks that
//!   they are all still there: other tasks ran in between, with registers
//!   of their own. It counts the rounds in which it was preempted during
//!   the spin (the TSC jumped by over 2 ms between two passes);
//! - `heap [oom]`: use the heap (`Vec`, `String`, `BTreeMap`, boxes of
//!   random sizes), check everything, drop it all, and twice say what the
//!   heap holds; with `oom`, ask for more than a task may have, first with
//!   `try_reserve` (refused), then with `vec!` (which panics);
//! - `threads [crash|exit|overflow|kill|many|big|hold|restart]`: threads
//!   (see `threads`);
//! - anything else: echo it.
//!
//! What it prints goes to its handle called `console`.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

fn main() {
    // My output may be a pipe (`run hello | upper`): it takes text only in
    // a session of my own, which joins the stream my spawner opened.
    let mut hi = HandleInfo::default();
    if handle_info(console::handle(), &mut hi) == 0 && hi.protocol.starts_with(b"pipe\0") {
        let _ = proto::pipe::open(console::handle());
    }
    let mut buf = [0u8; ARGS_MAX];
    let args = task_args(&mut buf);
    let args = core::str::from_utf8(args).unwrap_or("?");
    let mut words = args.split_whitespace();
    let num = |w: Option<&str>| w.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    match words.next() {
        None => {
            let mut me = TaskInfo::default();
            task_info(TASK_SELF, &mut me);
            let n = me.name.iter().position(|&c| c == 0).unwrap_or(16);
            let name = core::str::from_utf8(&me.name[..n]).unwrap_or("?");
            println!("hello: I am '{}', spawned at {:#x} with {} pages, and no arguments", name, me.base, me.user_pages);
        }
        Some("exit") => {
            let n = num(words.next());
            println!("hello: exiting with {}", n);
            exit_with(n as u8);
        }
        Some("crash") => unsafe {
            core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
        },
        Some("sleep") => {
            let ms = num(words.next());
            sleep(ms);
            println!("hello: slept {} ms", ms);
        }
        Some("forever") => loop {
            sleep(TIMEOUT_NEVER);
        },
        Some("end") => end_task(),
        Some("spin") => loop {
            core::hint::spin_loop();
        },
        Some("probe") => {
            // Say what handle A reaches, close my copy of it, and crash
            // after `ms`: started with -r, the restarts probe A again.
            let (a, ms) = (num(words.next()), num(words.next()));
            let r = call(a, &mut Message::new(proto::pipe::OPEN));
            println!("hello: probe {}: {}", a, err_name(r));
            handle_close(a);
            sleep(ms);
            unsafe { core::ptr::read_volatile(0x10 as *const u8) };
        }
        Some("rng") => {
            let (h, n) = (num(words.next()), num(words.next()).min(RNG_MAX_READS as u64) as usize);
            let at = num(words.next());
            rng(h, n, at, num(words.next()));
        }
        Some("handles") => handles(),
        Some("notify") => {
            // Post bit i on handle arg1, n times, `gap` ms apart.
            let (h, n, gap) = (handle("arg1"), num(words.next()), num(words.next()));
            for i in 0..n {
                let r = notify(h, 1 << i);
                if r != 0 {
                    println!("hello: notify {}: {}", i, err_name(r));
                    exit_with(1);
                }
                sleep(gap);
            }
            println!("hello: notified {} times", n);
        }
        Some("find") => {
            let name = words.next().unwrap_or("");
            let r = syscall(SYS_HANDLE_FIND, handle_name(name), 0);
            if is_err(r) {
                println!("hello: find '{}': {}", name, err_name(r));
            } else {
                println!("hello: find '{}': slot {}", name, r);
            }
        }
        Some("shm") => shm(words),
        Some("hoard") => {
            let mut hs = [0u64; 2 * MEM_OBJECTS];
            let mut n = 0;
            let why = loop {
                let h = if n < hs.len() { mem_create(1) } else { 0 };
                if h == 0 || is_err(h) {
                    break h;
                }
                hs[n] = h;
                n += 1;
            };
            for &h in &hs[..n] {
                handle_close(h);
            }
            println!("hello: hoard: made {}, then {}", n, err_name(why));
        }
        Some("power") => {
            let e = proto::console::reboot(console::handle());
            println!("hello: reboot through my console handle: {}", e.name());
        }
        Some("fill") => fill(),
        Some("threads") => threads(words.next()),
        Some("eat") => eat(),
        Some("tight") => tight(num(words.next())),
        Some("limit") => {
            let mut me = TaskInfo::default();
            task_info(TASK_SELF, &mut me);
            println!("hello: limit: {} pages, {} used", me.mem_limit, me.mem_pages);
        }
        Some("spawn") => {
            let a = spawn_args(b"KX", "child", b"");
            println!("hello: spawn: {}", err_name(spawn(&a)));
        }
        Some("lookup") => match words.next() {
            Some(name) => {
                let rest = words.next().map_or("", |w| &args[w.as_ptr() as usize - args.as_ptr() as usize..]);
                lookup(name, rest);
            }
            None => println!("hello: lookup what?"),
        },
        Some("fpu") => {
            let (seed, rounds, spins) = (num(words.next()), num(words.next()), num(words.next()));
            fpu(seed, rounds, spins.max(1));
        }
        Some("heap") => heap(words.next()),
        Some(_) => println!("hello: {}", args),
    }
}

/// See `heap` in the list at the top.
fn heap(arg: Option<&str>) {
    use ulib::alloc::{boxed::Box, collections::BTreeMap, format, string::String, vec, vec::Vec};
    if arg == Some("oom") {
        let mut v: Vec<u8> = Vec::new();
        let r = v.try_reserve(2 * HEAP_MAX as usize);
        println!("hello: heap: try_reserve of {} MiB: {}", 2 * HEAP_MAX >> 20, if r.is_err() { "refused" } else { "granted" });
        // black_box: an allocation nothing looks at may be left out.
        let big = core::hint::black_box(vec![1u8; core::hint::black_box(2 * HEAP_MAX as usize)]);
        println!("hello: heap: got {} bytes", big.len());
        return;
    }
    for pass in 1..=2 {
        // A growing vector: reallocated as it doubles.
        let v: Vec<u64> = (0..100_000u64).collect();
        let sum: u64 = v.iter().sum();
        // Strings.
        let mut text = String::new();
        for i in 0..1000 {
            text.push_str(&format!("line {i}\n"));
        }
        // A map, half of it removed again.
        let mut map = BTreeMap::new();
        for i in 0..2000u32 {
            map.insert(i, format!("{i:x}"));
        }
        map.retain(|k, _| k % 2 == 1);
        let map_ok = map.len() == 1000 && map.get(&1999).map(String::as_str) == Some("7cf");
        // Boxes of random sizes, freed at random, each filled with its own
        // byte and checked before it goes.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut live: Vec<(Box<[u8]>, u8)> = Vec::new();
        let mut boxes_ok = true;
        for i in 0..4000u32 {
            if live.is_empty() || rand(100) < 55 {
                let size = 1 + if rand(10) < 8 { rand(2048) } else { rand(32 * 1024) } as usize;
                let tag = (i % 251) as u8 + 1;
                live.push((vec![tag; size].into_boxed_slice(), tag));
            } else {
                let (b, tag) = live.swap_remove(rand(live.len() as u64) as usize);
                boxes_ok &= b.iter().all(|&c| c == tag);
            }
        }
        boxes_ok &= live.iter().all(|(b, tag)| b.iter().all(|c| c == tag));
        let ok = sum == 99_999 * 100_000 / 2 && text.len() == 8890 && map_ok && boxes_ok;
        drop((v, text, map, live));
        let st = ulib::heap::stats();
        println!(
            "hello: heap: pass {}: {}; {} bytes in use, {} KiB from the kernel, peak {} KiB, {} allocations, {} frees",
            pass,
            if ok { "all there" } else { "WRONG" },
            st.in_use,
            st.from_system >> 10,
            st.peak >> 10,
            st.allocs,
            st.frees
        );
    }
}

const RNG_MAX_READS: usize = 256;

fn rng(h: u64, n: usize, at: u64, ms: u64) {
    sleep((at * 1_000_000).saturating_sub(now_ns()) / 1_000_000);
    let mut got = [0u32; RNG_MAX_READS];
    for g in got[..n].iter_mut() {
        let mut b = [0u8; MSG_DATA];
        match proto::rng::read(h, 16, &mut b) {
            Ok(16) => {}
            r => {
                println!("hello: rng: {} ({} bytes)", proto::outcome(&r), r.unwrap_or(0));
                exit_with(1);
            }
        }
        *g = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    }
    sleep(ms);
    print!("hello: rng:");
    for g in &got[..n] {
        print!(" {:08x}", g);
    }
    println!();
}

fn handles() {
    print!("hello: my handles:");
    for h in 1..MAX_HANDLES as u64 {
        let mut hi = HandleInfo::default();
        if is_err(handle_info(h, &mut hi)) {
            continue;
        }
        let n = hi.protocol.iter().position(|&c| c == 0).unwrap_or(16);
        let proto = core::str::from_utf8(&hi.protocol[..n]).unwrap_or("?");
        let name = if hi.name == 0 { "-" } else { handle_name_str(&hi.name) };
        print!(" {}:{}={} {}", h, name, handle_kind_name(hi.kind), proto);
    }
    println!();
}

fn lookup(name: &str, text: &str) {
    let (h, p) = match proto::names::lookup(handle("names"), name) {
        Ok(x) => x,
        Err(e) => return println!("hello: lookup '{}': {}", name, e.name()),
    };
    let pipe = PROTOCOLS.get(p as usize).is_some_and(|p| p.name == "pipe");
    let mut line = [0u8; MSG_DATA];
    let n = text.len().min(MSG_DATA - 1);
    line[..n].copy_from_slice(&text.as_bytes()[..n]);
    line[n] = b'\n';
    let r = if pipe {
        // Wire it to my console, then stream the line through it.
        use proto::pipe;
        pipe::connect(h, console::handle(), b"").and_then(|()| pipe::open(h)).and_then(|()| {
            let r = pipe::data(h, &line[..n + 1]);
            let e = pipe::end(h);
            r.and(e)
        })
    } else {
        proto::console::write(h, &line[..n + 1])
    };
    if let Err(e) = r {
        println!("hello: '{}': {}", name, e.name());
    }
    handle_close(h);
}

fn shm<'a>(mut words: impl Iterator<Item = &'a str>) {
    let how = words.next();
    let h = handle("arg1");
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
        return println!("hello: shm: no memory handle in slot {}", h);
    }
    let mut num = || words.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    match how {
        Some("part") => return shm_part(h, hi.badge, num(), num()),
        Some("hold") => return shm_hold(h, hi.badge, num()),
        _ => {}
    }
    let va = mem_map(h);
    if is_err(va) {
        return println!("hello: shm: map: {}", err_name(va));
    }
    let pages = hi.badge;
    let words = pages * 512;
    let p = va as *mut u64;
    let bad = (0..words).filter(|&i| unsafe { p.add(i as usize).read_volatile() } != mem_pattern(pages, i)).count();
    let rw = if hi.rights & R_MEM_WRITE != 0 { "writable" } else { "read-only" };
    println!("hello: shm: {} pages, {}, {} words differ from the pattern", pages, rw, bad);
    if how == Some("unmap") {
        println!("hello: shm: unmap {}", err_name(mem_unmap(va)));
        let w = unsafe { p.read_volatile() };
        println!("hello: shm: read {:#x} after unmapping it", w);
    } else if how == Some("write") {
        for n in 0..pages as usize {
            unsafe { p.add(n * 512 + 1).write_volatile(0xC0FF_EE00 + n as u64) };
        }
        println!("hello: shm: marked {} pages", pages);
    } else {
        println!("hello: shm: writing to it");
        unsafe { p.write_volatile(0) };
        println!("hello: shm: wrote to it");
    }
}

/// Words of `pages` (of an object of `size`) from page `first` at `va`
/// that differ from glaze's pattern.
fn pattern_errors(va: u64, size: u64, first: u64, pages: u64) -> usize {
    let p = va as *const u64;
    (0..pages * 512).filter(|&i| unsafe { p.add(i as usize).read_volatile() } != mem_pattern(size, first * 512 + i)).count()
}

/// See `shm part` in the list at the top.
fn shm_part(h: u64, size: u64, first: u64, pages: u64) {
    for (f, n) in [(size, 1), (0, size + 1), (size - 1, 2), (first, u64::MAX)] {
        println!("hello: shm: pages {}+{}: {}", f, n, err_name(mem_map_part(h, f, n)));
    }
    let va = mem_map_part(h, first, pages);
    if is_err(va) {
        return println!("hello: shm: map: {}", err_name(va));
    }
    let pages = if pages == 0 { size - first } else { pages };
    let bad = pattern_errors(va, size, first, pages);
    println!("hello: shm: pages {}..{} of {} at {:#x}, {} words differ from the pattern", first, first + pages, size, va, bad);
    let after = va + pages * 4096;
    println!("hello: shm: reading {:#x}, after them", after);
    let w = unsafe { (after as *const u64).read_volatile() };
    println!("hello: shm: read {:#x} there", w);
}

/// See `shm hold` in the list at the top. Quiet until it wakes, so its
/// output doesn't land in the middle of glaze's next command.
fn shm_hold(h: u64, size: u64, ms: u64) {
    let va = mem_map(h);
    if is_err(va) {
        return println!("hello: shm: map: {}", err_name(va));
    }
    let bad = pattern_errors(va, size, 0, size);
    sleep(ms);
    let mut hi = HandleInfo::default();
    handle_info(h, &mut hi);
    let state = if hi.state == MEM_REVOKED { "revoked" } else { "still mine" };
    println!("hello: shm: {} pages, {} words differed; my handle is {}", size, bad, state);
    println!("hello: shm: map {}, dup {}", err_name(mem_map(h)), err_name(handle_dup(h, R_GRANT)));
    let w = unsafe { (va as *const u64).read_volatile() };
    println!("hello: shm: read {:#x} from my mapping", w);
}

/// See `fpu` in the list at the top.
fn fpu(seed: u64, rounds: u64, spins: u64) {
    use core::arch::asm;
    let (mut mxcsr, mut fcw) = (0u32, 0u16);
    unsafe {
        asm!("stmxcsr [{}]", in(reg) &mut mxcsr, options(nostack));
        asm!("fnstcw [{}]", in(reg) &mut fcw, options(nostack));
    }
    println!("hello: fpu: started with MXCSR {:#x}, FCW {:#x}", mxcsr, fcw);
    // The compiler's own floating point, in SSE instructions.
    let zeta2: f64 = (1..=100_000).map(|k| 1.0 / (k as f64 * k as f64)).sum();
    let third = core::hint::black_box(2.0f32) / core::hint::black_box(3.0f32);
    println!("hello: fpu: sum of 1/k^2 = {:.6}, 2/3 = {:.6}", zeta2, third);

    #[allow(unused_unsafe)]
    let ecx = unsafe { core::arch::x86_64::__cpuid(1).ecx };
    // AVX, and the kernel turned it on: OSXSAVE, and XCR0 has SSE and AVX.
    let avx = ecx & (1 << 28) != 0 && ecx & (1 << 27) != 0 && {
        let lo: u32;
        unsafe { asm!("xgetbv", in("ecx") 0, out("eax") lo, out("edx") _, options(nomem, nostack)) };
        lo & 6 == 6
    };
    // 16 registers of 32 bytes (AVX) or 16 (SSE).
    let n = if avx { 64 } else { 32 };
    let mut want = [0u64; 64];
    for (i, w) in want.iter_mut().enumerate() {
        *w = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(i as u64).rotate_left(i as u32);
    }
    // Round toward zero with every exception masked; x87: round down, to
    // 53 bits.
    let (my_mxcsr, my_fcw) = (0x7F80u32, 0x067Fu16);
    unsafe {
        asm!("ldmxcsr [{}]", in(reg) &my_mxcsr, options(nostack));
        asm!("fldcw [{}]", in(reg) &my_fcw, options(nostack));
    }
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let (tsc_hz, mut preempted) = (si.tsc_hz, 0);
    for r in 0..rounds {
        let mut got = [0u64; 64];
        let (sys, arg) = if r % 2 == 1 { (SYS_SLEEP, 1) } else { (SYS_YIELD, 0) };
        let gap = unsafe { fpu_round(avx, &want, &mut got, spins, sys, arg) };
        if gap > tsc_hz / 500 {
            preempted += 1; // off the CPU for over 2 ms in a loop with no system calls
        }
        let (mut m, mut c) = (0u32, 0u16);
        unsafe {
            asm!("stmxcsr [{}]", in(reg) &mut m, options(nostack));
            asm!("fnstcw [{}]", in(reg) &mut c, options(nostack));
        }
        if let Some(i) = (0..n).find(|&i| got[i] != want[i]) {
            println!("hello: fpu: round {}: register {} changed: {:#x}, not {:#x}", r, i * 16 / n, got[i], want[i]);
            return;
        }
        if (m, c) != (my_mxcsr, my_fcw) {
            println!("hello: fpu: round {}: MXCSR {:#x}, FCW {:#x}, not {:#x}, {:#x}", r, m, c, my_mxcsr, my_fcw);
            return;
        }
    }
    let regs = if avx { "ymm0-15" } else { "xmm0-15" };
    println!("hello: fpu: {} rounds, {}, MXCSR and FCW kept; preempted mid-spin in {}", rounds, regs, preempted);
}

/// Load the registers from `want`, spin, make system call `sys`, and store
/// them to `got`: all in one block, so the compiler doesn't touch them. The
/// spin reads the TSC on each pass; returns the longest gap between two
/// reads, in TSC cycles (a long one: the task was preempted there).
unsafe fn fpu_round(avx: bool, want: &[u64; 64], got: &mut [u64; 64], spins: u64, sys: u64, arg: u64) -> u64 {
    use core::arch::asm;
    let gap: u64;
    unsafe {
        if avx {
            asm!(
                "vmovdqu ymm0, [{w} + 0]",
                "vmovdqu ymm1, [{w} + 32]",
                "vmovdqu ymm2, [{w} + 64]",
                "vmovdqu ymm3, [{w} + 96]",
                "vmovdqu ymm4, [{w} + 128]",
                "vmovdqu ymm5, [{w} + 160]",
                "vmovdqu ymm6, [{w} + 192]",
                "vmovdqu ymm7, [{w} + 224]",
                "vmovdqu ymm8, [{w} + 256]",
                "vmovdqu ymm9, [{w} + 288]",
                "vmovdqu ymm10, [{w} + 320]",
                "vmovdqu ymm11, [{w} + 352]",
                "vmovdqu ymm12, [{w} + 384]",
                "vmovdqu ymm13, [{w} + 416]",
                "vmovdqu ymm14, [{w} + 448]",
                "vmovdqu ymm15, [{w} + 480]",
                "rdtsc", "shl rdx, 32", "or rax, rdx", "mov {prev}, rax", "xor {gap}, {gap}",
                "2:", "rdtsc", "shl rdx, 32", "or rax, rdx", "mov {t}, rax", "sub {t}, {prev}", "mov {prev}, rax",
                "cmp {t}, {gap}", "cmova {gap}, {t}", "dec {n}", "jnz 2b",
                "mov rax, {sys}", "xor edx, edx",
                "syscall",
                "vmovdqu [{g} + 0], ymm0",
                "vmovdqu [{g} + 32], ymm1",
                "vmovdqu [{g} + 64], ymm2",
                "vmovdqu [{g} + 96], ymm3",
                "vmovdqu [{g} + 128], ymm4",
                "vmovdqu [{g} + 160], ymm5",
                "vmovdqu [{g} + 192], ymm6",
                "vmovdqu [{g} + 224], ymm7",
                "vmovdqu [{g} + 256], ymm8",
                "vmovdqu [{g} + 288], ymm9",
                "vmovdqu [{g} + 320], ymm10",
                "vmovdqu [{g} + 352], ymm11",
                "vmovdqu [{g} + 384], ymm12",
                "vmovdqu [{g} + 416], ymm13",
                "vmovdqu [{g} + 448], ymm14",
                "vmovdqu [{g} + 480], ymm15",
                w = in(reg) want.as_ptr(), g = in(reg) got.as_mut_ptr(), n = inout(reg) spins => _,
                sys = in(reg) sys, prev = out(reg) _, t = out(reg) _, gap = out(reg) gap,
                out("rax") _, in("rdi") arg, in("rsi") 0u64, out("rdx") _,
                out("rcx") _, out("r11") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
                out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
                out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
                options(nostack),
            )
        } else {
            asm!(
                "movdqu xmm0, [{w} + 0]",
                "movdqu xmm1, [{w} + 16]",
                "movdqu xmm2, [{w} + 32]",
                "movdqu xmm3, [{w} + 48]",
                "movdqu xmm4, [{w} + 64]",
                "movdqu xmm5, [{w} + 80]",
                "movdqu xmm6, [{w} + 96]",
                "movdqu xmm7, [{w} + 112]",
                "movdqu xmm8, [{w} + 128]",
                "movdqu xmm9, [{w} + 144]",
                "movdqu xmm10, [{w} + 160]",
                "movdqu xmm11, [{w} + 176]",
                "movdqu xmm12, [{w} + 192]",
                "movdqu xmm13, [{w} + 208]",
                "movdqu xmm14, [{w} + 224]",
                "movdqu xmm15, [{w} + 240]",
                "rdtsc", "shl rdx, 32", "or rax, rdx", "mov {prev}, rax", "xor {gap}, {gap}",
                "2:", "rdtsc", "shl rdx, 32", "or rax, rdx", "mov {t}, rax", "sub {t}, {prev}", "mov {prev}, rax",
                "cmp {t}, {gap}", "cmova {gap}, {t}", "dec {n}", "jnz 2b",
                "mov rax, {sys}", "xor edx, edx",
                "syscall",
                "movdqu [{g} + 0], xmm0",
                "movdqu [{g} + 16], xmm1",
                "movdqu [{g} + 32], xmm2",
                "movdqu [{g} + 48], xmm3",
                "movdqu [{g} + 64], xmm4",
                "movdqu [{g} + 80], xmm5",
                "movdqu [{g} + 96], xmm6",
                "movdqu [{g} + 112], xmm7",
                "movdqu [{g} + 128], xmm8",
                "movdqu [{g} + 144], xmm9",
                "movdqu [{g} + 160], xmm10",
                "movdqu [{g} + 176], xmm11",
                "movdqu [{g} + 192], xmm12",
                "movdqu [{g} + 208], xmm13",
                "movdqu [{g} + 224], xmm14",
                "movdqu [{g} + 240], xmm15",
                w = in(reg) want.as_ptr(), g = in(reg) got.as_mut_ptr(), n = inout(reg) spins => _,
                sys = in(reg) sys, prev = out(reg) _, t = out(reg) _, gap = out(reg) gap,
                out("rax") _, in("rdi") arg, in("rsi") 0u64, out("rdx") _,
                out("rcx") _, out("r11") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _,
                out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
                out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
                options(nostack),
            )
        }
    }
    gap
}

/// `fill` (with `-s` and the root as `arg1`): spawn `hello forever` from
/// /bin/hello.kx until the kernel refuses, say how many and why, then end
/// them all. The task slots, filled.
fn fill() {
    let mut image = ulib::alloc::vec![0u8; SPAWN_MAX_IMAGE as usize];
    let len = match files::read(handle("arg1"), "bin/hello.kx", &mut image) {
        Ok(n) => n,
        Err(e) => return println!("hello: fill: {}", err_name(e)),
    };
    let mut tasks = ulib::alloc::vec::Vec::new();
    let why = loop {
        let a = spawn_args(&image[..len], "hello", b"forever");
        let h = spawn(&a);
        if is_err(h) {
            break h;
        }
        tasks.push(h);
    };
    println!("hello: fill: spawned {}, then {}", tasks.len(), err_name(why));
    for h in tasks {
        task_kill(h);
        handle_close(h);
    }
}

/// `eat`: memory up to my limit. A 64-page memory object, then heap 16
/// pages at a time until the kernel refuses; the object closed, heap again
/// (its pages are mine again); then an object, refused.
fn eat() {
    let me = || {
        let mut t = TaskInfo::default();
        task_info(TASK_SELF, &mut t);
        t
    };
    let start = me().mem_pages;
    let obj = mem_create(64);
    if is_err(obj) {
        return println!("hello: eat: {}", err_name(obj));
    }
    let heap = |n: &mut u64| loop {
        let r = mem_alloc(16);
        if is_err(r) {
            break r;
        }
        *n += 16;
    };
    let (mut a, mut b) = (0, 0);
    let why = heap(&mut a);
    handle_close(obj);
    let why2 = heap(&mut b);
    let last = mem_create(16); // less than 16 pages are left
    let t = me();
    println!(
        "hello: eat: from {} pages, a 64-page object, then {} of heap, then {}; the object closed, {} more, then {}; mem_create: {}; {} of {} pages",
        start,
        a,
        err_name(why),
        b,
        err_name(why2),
        err_name(last),
        t.mem_pages,
        t.mem_limit
    );
}

/// `tight <pages>` (with `-s` and the root as `arg1`): spawn `hello limit`
/// with at most `pages` of memory, my console its, and wait for it.
fn tight(pages: u64) {
    let mut image = ulib::alloc::vec![0u8; SPAWN_MAX_IMAGE as usize];
    let len = match files::read(handle("arg1"), "bin/hello.kx", &mut image) {
        Ok(n) => n,
        Err(e) => return println!("hello: tight: {}", err_name(e)),
    };
    let mut a = spawn_args(&image[..len], "hello", b"limit");
    a.mem_pages = pages;
    let out = handle_dup(console::output(), R_CALL | R_GRANT);
    a.handles[0] = out as u32;
    a.names[0] = handle_name("console");
    let h = spawn(&a);
    handle_close(out);
    if is_err(h) {
        return println!("hello: tight {}: {}", pages, err_name(h));
    }
    task_wait(h, TIMEOUT_NEVER);
    handle_close(h);
}

/// `threads`: four threads churn the heap at once (each checks its own
/// blocks), two threads answer calls the first thread makes on an
/// endpoint of this task, and one sleeps while the first runs; then the
/// heap is back where it was. With an argument:
///
/// - `crash`: a thread faults (the task ends);
/// - `exit`: a thread calls `exit(7)` (the task ends with 7);
/// - `overflow`: a thread runs off its stack (into the guard: a fault);
/// - `kill`: kill a thread blocked in `recv` and one spinning; the task
///   goes on, and starts another;
/// - `many`: start threads until the kernel refuses, then end them;
/// - `big`: ask for too big a stack, then 1 MiB (over a 1 MiB limit);
/// - `hold`: three threads sleep, and so do I, until killed;
/// - `restart` (with `-r`): the first instance starts two threads, one of
///   which crashes it; the next starts three that check their stacks.
fn threads(arg: Option<&str>) {
    use core::sync::atomic::{AtomicU64, Ordering};
    use ulib::alloc::sync::Arc;
    use ulib::alloc::vec::Vec;
    use ulib::thread;
    match arg {
        None => {}
        Some("crash") => {
            let _t = thread::spawn(4, || {
                sleep(20);
                unsafe { core::ptr::read_volatile(0x10 as *const u8) }
            });
            sleep(TIMEOUT_NEVER);
        }
        Some("exit") => {
            let _t = thread::spawn(4, || {
                sleep(20);
                exit_with(7)
            });
            sleep(TIMEOUT_NEVER);
        }
        Some("overflow") => {
            fn deep(n: u64) -> u64 {
                let pad = [n; 64];
                core::hint::black_box(&pad);
                if n == 0 { 0 } else { deep(n - 1) + pad[3] }
            }
            let t = thread::spawn(4, || deep(1 << 20) as u8).unwrap();
            t.join();
            println!("hello: threads: overflow: still here");
        }
        Some("kill") => {
            let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
            let waiting = thread::spawn(4, move || {
                let mut m = Message::new(0);
                recv(ep, &mut m);
                1
            })
            .unwrap();
            let spinning = thread::spawn(4, || loop {
                core::hint::spin_loop();
            })
            .unwrap();
            sleep(20);
            let (a, b) = (task_kill(waiting.handle()), task_kill(spinning.handle()));
            let (a2, b2) = (waiting.join(), spinning.join());
            let again = thread::spawn(4, || 5).unwrap().join();
            println!(
                "hello: threads: kill: {} {}, joined with {} {}; another ended with {}",
                err_name(a),
                err_name(b),
                a2,
                b2,
                again
            );
        }
        Some("many") => {
            let mut ts = Vec::new();
            let why = loop {
                match thread::spawn(1, || {
                    sleep(TIMEOUT_NEVER);
                    0
                }) {
                    Ok(t) => ts.push(t),
                    Err(e) => break e,
                }
            };
            let n = ts.len();
            let mut killed = 0;
            for t in ts {
                task_kill(t.handle());
                killed += (t.join() == EXIT_KILLED) as usize;
            }
            // Their stacks and slots are free again.
            let mut again = Vec::new();
            while let Ok(t) = thread::spawn(1, || 0) {
                again.push(t);
            }
            let again = again.into_iter().map(|t| t.join()).filter(|&r| r == 0).count();
            println!("hello: threads: many: {}, then {}; {} killed; {} again", n, err_name(why), killed, again);
        }
        Some("big") => {
            let a = thread::spawn(THREAD_STACK_MAX_PAGES + 1, || 0).err().unwrap_or(0);
            let b = thread::spawn(THREAD_STACK_MAX_PAGES, || 0).err().unwrap_or(0);
            println!("hello: threads: big: {}, {}", err_name(a), err_name(b));
        }
        Some("hold") => {
            for _ in 0..3 {
                core::mem::forget(thread::spawn(2, || {
                    sleep(TIMEOUT_NEVER);
                    0
                }));
            }
            println!("hello: threads: holding");
            sleep(TIMEOUT_NEVER);
        }
        Some("restart") => {
            let mut me = TaskInfo::default();
            task_info(TASK_SELF, &mut me);
            if me.restarts == 0 {
                core::mem::forget(thread::spawn(4, || {
                    sleep(TIMEOUT_NEVER);
                    0
                }));
                core::mem::forget(thread::spawn(4, || {
                    sleep(50);
                    unsafe { core::ptr::read_volatile(0x10 as *const u8) }
                }));
                sleep(TIMEOUT_NEVER);
            }
            let mut ts = Vec::new();
            for i in 0..3u64 {
                ts.push(
                    thread::spawn(8, move || {
                        // Fill some of my stack, give the kernel time to
                        // clean up after the last instance, then check it.
                        let mut a = [0u64; 2048];
                        for (j, w) in a.iter_mut().enumerate() {
                            *w = i << 32 | j as u64;
                        }
                        core::hint::black_box(&mut a);
                        sleep(200);
                        let ok = a.iter().enumerate().all(|(j, &w)| w == i << 32 | j as u64);
                        ok as u8
                    })
                    .unwrap(),
                );
            }
            let kept = ts.into_iter().map(|t| t.join()).filter(|&r| r == 1).count();
            println!("hello: threads: restarted {} times; {} threads kept their stacks", me.restarts, kept);
            return;
        }
        Some(other) => return println!("hello: threads: what is '{}'?", other),
    }
    if arg.is_some() {
        return;
    }

    // Four threads use the heap at once. Each keeps a ring of blocks of
    // random sizes, filled with a pattern of its own, and checks each block
    // before freeing it; the first thread waits.
    let before = heap::stats().in_use;
    let checked = Arc::new(AtomicU64::new(0));
    let mut ts = Vec::new();
    for i in 0..4u64 {
        let checked = checked.clone();
        ts.push(
            thread::spawn(16, move || {
                let mut ring: Vec<Vec<u64>> = Vec::new();
                let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ i;
                let mut bad = 0;
                // For 300 ms, preempted many times meanwhile, mostly in
                // the heap (`now_ns` is a system call: not too often).
                let end = now_ns() + 300_000_000;
                let mut n = 0u64;
                while n % 256 != 0 || now_ns() < end {
                    n += 1;
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    // Mostly small blocks, so most of the time goes in the
                    // heap; now and then a few pages.
                    let len = if x % 16 == 0 { (x >> 8) as usize % 1500 + 1 } else { (x >> 8) as usize % 48 + 1 };
                    let tag = i << 48 | (n & 0xFFFF_FFFF) << 16;
                    let v: Vec<u64> = (0..len as u64).map(|j| tag | j).collect();
                    if ring.len() == 32 {
                        let old = ring.remove((x >> 20) as usize % 32);
                        let t = old[0] & !0xFFFF;
                        bad += old.iter().enumerate().filter(|&(j, &w)| w != t | j as u64 || t >> 48 != i).count();
                        checked.fetch_add(1, Ordering::Relaxed);
                    }
                    ring.push(v);
                }
                if bad > 0 { 1 } else { 10 + i as u8 }
            })
            .unwrap(),
        );
    }
    let mut codes = [0u64; 4];
    for (c, t) in codes.iter_mut().zip(ts) {
        *c = t.join();
    }
    let checked = { checked }.load(Ordering::Relaxed); // dropped: the last reference

    // Two threads answer ECHO on an endpoint of mine; I call it.
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    let client = handle_mint(ep, R_CALL, 0);
    let mut servers = Vec::new();
    for _ in 0..2 {
        servers.push(
            thread::spawn(8, move || {
                let mut served = 0u8;
                loop {
                    let mut m = Message::new(0);
                    let r = recv(ep, &mut m);
                    if is_err(r) {
                        return 255;
                    }
                    let end = m.args[0] == u64::MAX; // ECHO's END would need a session
                    m.args[0] = m.args[0].wrapping_add(1);
                    m.label = 0;
                    reply(r, &m);
                    if end {
                        return served;
                    }
                    served += 1;
                }
            })
            .unwrap(),
        );
    }
    let mut answered = 0;
    for n in 0..200u64 {
        let mut m = Message::new(proto::ping::ECHO);
        m.args[0] = n;
        let r = call(client, &mut m);
        if r != 0 {
            println!("hello: threads: call {}: {}", n, err_name(r));
            for t in servers {
                task_kill(t.handle());
            }
            return;
        }
        answered += (m.args[0] == n + 1) as u64;
    }
    let mut served = 0;
    for _ in 0..2 {
        let mut m = Message::new(proto::ping::ECHO);
        m.args[0] = u64::MAX;
        call(client, &mut m);
    }
    for t in servers {
        served += t.join();
    }

    // One sleeps while I count.
    let start = now_ns();
    let sleeper = thread::spawn(4, || {
        sleep(30);
        0
    })
    .unwrap();
    let mut spins = 0u64;
    while task_wait(sleeper.handle(), 0) == E_TIMEOUT {
        spins += 1;
        yield_now();
    }
    let ms = (now_ns() - start) / 1_000_000;
    sleeper.join();
    handle_close(client);
    handle_close(ep);
    let after = heap::stats().in_use;
    println!(
        "hello: threads: joined with {:?}, {} blocks checked; {} of 200 calls answered, {} by the two threads; one slept {} ms while I ran {} times; heap {}",
        codes,
        checked,
        answered,
        served,
        ms,
        spins,
        if after == before { "as it was" } else { "grew" }
    );
}

/// `end`: kill the task behind my handle `arg1`, then wait for it.
fn end_task() {
    let h = handle("arg1");
    let mut hi = HandleInfo::default();
    if h == 0 || handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_TASK {
        println!("hello: end: no task handle called arg1");
        return;
    }
    println!("hello: arg1 is task {}{}", hi.object, if hi.dead != 0 { ", which has ended" } else { "" });
    let r = task_kill(h);
    println!("hello: kill: {}", if is_err(r) { err_name(r) } else { "ok" });
    let status = task_wait(h, 1000);
    match status {
        EXIT_KILLED => println!("hello: task {} was killed", hi.object),
        EXIT_FAULT => println!("hello: task {} was killed by a fault", hi.object),
        s if is_err(s) => println!("hello: wait: {}", err_name(s)),
        s => println!("hello: task {} exited with {}", hi.object, s),
    }
}
