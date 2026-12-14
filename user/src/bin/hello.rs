//! hello: a program that isn't a boot task. It lives in the initial
//! ramdisk (`/bin/hello.kx`) and runs only when someone spawns it; it does
//! what its arguments say, to show what a spawned task can and can't do:
//!
//! - (none): say who it is;
//! - `exit <n>`: end with exit status n;
//! - `crash`: fault;
//! - `sleep <ms>`: sleep, then end;
//! - `forever`: sleep until killed; `spin`: run until killed;
//! - `handles`: list the handles it was given;
//! - `power`: try to reboot through its console handle (it has no right to);
//! - `spawn`: try to spawn a task (it has no right to);
//! - `shm [write|unmap]`: map the memory object in slot `H_ARG_NAMES + 1`,
//!   check glaze's pattern in it, then write to it (with `write`: a mark in
//!   the second word of each page; without: anywhere, which faults if the
//!   handle lacks `R_MEM_WRITE`; with `unmap`: unmap it and read it, which
//!   faults);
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
//! - anything else: echo it.
//!
//! What it prints goes to the console handle in slot `H_ARG_CONSOLE`.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

fn main() {
    console::set_output(H_ARG_CONSOLE);
    // My output may be a pipe (`run hello | upper`): it takes text only in
    // a session of my own, which joins the stream my spawner opened.
    let mut hi = HandleInfo::default();
    if handle_info(H_ARG_CONSOLE, &mut hi) == 0 && hi.protocol.starts_with(b"pipe\0") {
        simple(H_ARG_CONSOLE, PIPE_OPEN, &[]);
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
        Some("spin") => loop {
            core::hint::spin_loop();
        },
        Some("probe") => {
            // Say what handle A reaches, close my copy of it, and crash
            // after `ms`: started with -r, the restarts probe A again.
            let (a, ms) = (num(words.next()), num(words.next()));
            let r = call(a, &mut Message::new(PIPE_OPEN));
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
        Some("shm") => shm(words.next()),
        Some("power") => {
            let mut m = Message::new(CON_REBOOT);
            let r = call(H_ARG_CONSOLE, &mut m);
            println!("hello: reboot through my console handle: {}", err_name(r));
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
        Some(_) => println!("hello: {}", args),
    }
}

const RNG_MAX_READS: usize = 256;

fn rng(h: u64, n: usize, at: u64, ms: u64) {
    sleep((at * 1_000_000).saturating_sub(now_ns()) / 1_000_000);
    let mut got = [0u32; RNG_MAX_READS];
    for g in got[..n].iter_mut() {
        let mut m = Message::new(RNG_READ);
        m.args[0] = 16;
        let r = call(h, &mut m);
        if is_err(r) || m.label != 0 || m.len != 16 {
            println!("hello: rng: {} (label {}, {} bytes)", err_name(r), err_name(m.label), m.len);
            exit_with(1);
        }
        *g = u32::from_le_bytes([m.data[0], m.data[1], m.data[2], m.data[3]]);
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
        print!(" {}={} {}", h, handle_kind_name(hi.kind), proto);
    }
    println!();
}

fn lookup(name: &str, text: &str) {
    let mut m = Message::new(NAMES_LOOKUP);
    m.set_bytes(name.as_bytes());
    let r = call(H_ARG_NAMES, &mut m);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) {
        println!("hello: lookup '{}': {}", name, err_name(r));
        return;
    }
    let h = m.handles[0] as u64;
    let pipe = PROTOCOLS.get(m.args[0] as usize).is_some_and(|p| p.name == "pipe");
    let mut line = [0u8; MSG_DATA];
    let n = text.len().min(MSG_DATA - 1);
    line[..n].copy_from_slice(&text.as_bytes()[..n]);
    line[n] = b'\n';
    let r = if pipe {
        // Wire it to my console, then stream the line through it.
        let mut m = Message::new(PIPE_CONNECT);
        m.handles[0] = H_ARG_CONSOLE as u32;
        let r = call(h, &mut m);
        let mut r = if is_err(r) { r } else { m.label };
        if !is_err(r) {
            r = simple(h, PIPE_OPEN, &[]);
        }
        if !is_err(r) {
            r = simple(h, PIPE_DATA, &line[..n + 1]);
            let e = simple(h, PIPE_END, &[]);
            if !is_err(r) {
                r = e;
            }
        }
        r
    } else {
        simple(h, CON_WRITE, &line[..n + 1])
    };
    if is_err(r) {
        println!("hello: '{}': {}", name, err_name(r));
    }
    handle_close(h);
}

fn simple(h: u64, label: u64, data: &[u8]) -> u64 {
    let mut m = Message::new(label);
    m.set_bytes(data);
    let r = call(h, &mut m);
    if is_err(r) { r } else { m.label }
}

fn shm(how: Option<&str>) {
    let h = H_ARG_NAMES + 1;
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
        return println!("hello: shm: no memory handle in slot {}", h);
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
