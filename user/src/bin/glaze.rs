//! glaze, the kiln shell. An ordinary unprivileged task: it can only reach the
//! hardware by sending messages to the console server, through the handles
//! the kernel's boot manifest gives it (`handles` lists them).
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

const PROMPT: &str = "\x1b[1;32mkiln\x1b[0m> ";

fn main() {
    let mut me = TaskInfo::default();
    task_info(TASK_SELF, &mut me);
    if me.restarts == 0 {
        banner();
    } else {
        println!(
            "\n\x1b[1;33m[glaze restarted by the kernel, restart #{}]\x1b[0m",
            me.restarts
        );
    }

    let mut line = [0u8; 128];
    loop {
        print!("{}", PROMPT);
        let Some(n) = read_line(&mut line) else { continue };
        let Ok(text) = core::str::from_utf8(&line[..n]) else { continue };
        run(text.trim());
    }
}

fn banner() {
    println!("\x1b[1;36mkiln\x1b[0m - a tiny x86_64 microkernel (UEFI), shell: glaze");
    println!("Type 'help' for a list of commands.\n");
}

/// Read a line with simple editing. Returns None if cancelled with ^C.
fn read_line(line: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    let mut chunk = [0u8; 32];
    loop {
        let n = console::read(&mut chunk);
        let mut echo = console::Writer::console();
        use core::fmt::Write;
        for &c in &chunk[..n] {
            match c {
                b'\n' => {
                    let _ = echo.write_str("\n");
                    echo.flush();
                    return Some(len);
                }
                8 | 0x7F => {
                    if len > 0 {
                        len -= 1;
                        let _ = echo.write_str("\x08 \x08");
                    }
                }
                3 => {
                    let _ = echo.write_str("^C\n");
                    echo.flush();
                    return None;
                }
                12 => {
                    // ^L: clear screen, redraw the prompt and line
                    echo.flush();
                    console::clear();
                    console::write(PROMPT.as_bytes());
                    console::write(&line[..len]);
                }
                0x20..=0x7E if len < line.len() => {
                    line[len] = c;
                    len += 1;
                    let _ = echo.write_char(c as char);
                }
                _ => {}
            }
        }
        echo.flush();
    }
}

fn run(cmdline: &str) {
    let mut parts = cmdline.split_whitespace();
    let Some(cmd) = parts.next() else { return };
    if cmd != "trace" && cmdline.contains('>') {
        redirect(cmdline);
        return;
    }
    if cmd != "trace" && cmdline.contains('|') {
        pipeline(cmdline);
        return;
    }
    match cmd {
        "help" => help(),
        "echo" => {
            let mut first = true;
            for p in parts {
                if !first {
                    print!(" ");
                }
                print!("{}", p);
                first = false;
            }
            println!();
        }
        "clear" => console::clear(),
        "cat" => match parts.next() {
            Some(path) => cat_file(path),
            None => cat(),
        },
        "ls" => ls(parts.next().unwrap_or("")),
        "stat" => stat(parts.next().unwrap_or("")),
        "mkdir" => match parts.next() {
            Some(path) => mkdir(path),
            None => println!("usage: mkdir <path>"),
        },
        "rm" => match parts.next() {
            Some(path) => rm(path),
            None => println!("usage: rm <path>"),
        },
        "cp" => match (parts.next(), parts.next()) {
            (Some(from), Some(to)) => cp(from, to),
            _ => println!("usage: cp <file> <new file>"),
        },
        "cd" => cd(parts.next().unwrap_or("/")),
        "pwd" => pwd(),
        "fs" => fs_cmd(parts),
        "wasm" => wasm(parts),
        "ps" => ps(),
        "run" | "start" => {
            let (restart, rest) = restart_flag(cmdline[cmd.len()..].trim());
            spawn_cmd(rest, if cmd == "run" { Mode::Run } else { Mode::Start }, restart);
        }
        "serve" => {
            let (restart, rest) = restart_flag(cmdline["serve".len()..].trim());
            let mut w = rest.split_whitespace();
            match (w.next(), w.next(), w.next()) {
                (Some(name), Some(proto), Some(prog)) => {
                    let at = prog.as_ptr() as usize - rest.as_ptr() as usize;
                    spawn_cmd(&rest[at..], Mode::Serve(name, proto), restart);
                }
                _ => println!("usage: serve [-r] <name> <protocol> <program> [args]"),
            }
        }
        "jobs" => jobs(),
        "wait" => match parts.next().and_then(|s| s.parse().ok()) {
            Some(j) => wait_job(j, parts.next().and_then(|s| s.parse().ok()).unwrap_or(TIMEOUT_NEVER)),
            None => println!("usage: wait <job> [ms]"),
        },
        "kill" => match parts.next().and_then(|s| s.parse().ok()) {
            Some(j) => kill_job(j),
            None => println!("usage: kill <job>"),
        },
        "names" => match parts.next() {
            Some("get") => match parts.next() {
                Some(name) => match lookup(name) {
                    Ok((h, p)) => println!("names: '{}' ({}) is in slot {}", name, PROTOCOLS[p as usize].name, h),
                    Err(e) => println!("names: '{}': {}", name, err_name(e)),
                },
                None => println!("usage: names get <name>"),
            },
            Some("crash") => {
                let mut m = Message::new(NAMES_CRASH);
                let r = call(handle("names"), &mut m);
                println!("names crash: {}", err_name(r));
            }
            _ => names(),
        },
        "stats" | "uptime" | "mem" => stats(),
        "ping" => ping(parts.next().and_then(|s| s.parse().ok()).unwrap_or(10_000)),
        "crash" => crash(parts.next().unwrap_or("kernel")),
        "pci" => pci(parts),
        "edu" => edu(parts.next()),
        "rng" => rng(parts.next()),
        "time" => time(parts),
        "usb" => usb(parts.next()),
        "nvme" => disk("nvme", handle("disk"), parts),
        "vblk" => disk("vblk", handle("vblk"), parts),
        "acpi" => acpi(parts.next()),
        "sleep" => match parts.next().and_then(|s| s.parse().ok()) {
            Some(ms) => {
                let t0 = now_ns();
                sleep(ms);
                println!("slept {} ms (asked for {})", ms_since(t0), ms);
            }
            None => println!("usage: sleep <ms>"),
        },
        "timeout" => timeouts(),
        "spin" => spin(parts.next().and_then(|s| s.parse().ok()).unwrap_or(100)),
        "handles" => handles(),
        "shm" => shm_cmd(parts),
        "call" => raw(true, parts),
        "dup" => dup(parts),
        "mint" => mint(parts),
        "close" => match parts.next().and_then(slot_arg) {
            Some(h) => {
                let r = handle_close(h);
                println!("close: {}", err_name(r));
            }
            None => println!("usage: close <slot|name>"),
        },
        "send" => raw(false, parts),
        "trace" => trace_cmd(cmdline["trace".len()..].trim()),
        "regs" => regs(parts.next().and_then(|s| s.parse().ok()).unwrap_or(1000)),
        "exit" => {
            // Not 0: init starts glaze restartable, and a restartable task
            // that exits with 0 is done.
            println!("bye (the kernel will restart me)");
            exit_with(1);
        }
        "reboot" => {
            let r = console::reboot();
            println!("reboot failed (error {})", r as i64);
        }
        "poweroff" | "halt" => poweroff(),
        _ => println!("{}: command not found (try 'help')", cmd),
    }
}

/// `cat`: copy typed lines to my output until ^C.
fn cat() {
    console::write(b"(type lines, ^C to end)\n");
    let mut line = [0u8; 128];
    while let Some(n) = read_line(&mut line) {
        let Ok(text) = core::str::from_utf8(&line[..n]) else { continue };
        println!("{}", text);
    }
}

/// `<command> | <filter> [args] | ...`: run a glaze command with its
/// output going through a chain of filter servers, the last of which writes
/// to the console.
///
/// glaze wires the chain from the end: it CONNECTs the last filter to a copy
/// of its console handle without POWER, each earlier filter to a copy of the
/// next filter's handle without WIRE (so no filter can rewire another), and
/// passes each stage its arguments. Then it OPENs the first stage, which
/// opens the rest, points its own output at the first stage, runs the
/// command, and ENDs the stream, which flushes every stage in turn.
fn pipeline(line: &str) {
    let mut segs = line.split('|').map(str::trim);
    let source = segs.next().unwrap_or("");
    let mut stages: [(u64, &str, &str); MAX_STAGES] = [(0, "", ""); MAX_STAGES];
    let mut n = 0;
    // Handles to services the name server gave me, closed at the end.
    let mut looked_up = Looked { h: [0; MAX_STAGES], n: 0 };
    let mut segs = segs.peekable();
    while let Some(seg) = segs.next() {
        let (name, args) = seg.split_once(' ').map_or((seg, ""), |(a, b)| (a, b.trim()));
        if name == "console" && segs.peek().is_none() {
            break; // the console is where a pipeline ends anyway
        }
        if n == MAX_STAGES {
            println!("pipeline: at most {} stages", MAX_STAGES);
            return;
        }
        if stages[..n].iter().any(|s| s.1 == name) {
            println!("pipeline: each filter can appear once (there is one '{}' server)", name);
            return;
        }
        let h = match FILTERS.iter().find(|&&f| f == name) {
            Some(&f) => handle(f),
            // Not one of mine: a pipe service someone registered.
            None => match lookup(name) {
                Ok((h, p)) if PROTOCOLS[p as usize].name == "pipe" => {
                    looked_up.h[looked_up.n] = h;
                    looked_up.n += 1;
                    h
                }
                Ok((h, _)) => {
                    handle_close(h);
                    println!("pipeline: '{}' is not a filter", name);
                    return;
                }
                Err(_) => {
                    println!("pipeline: '{}' is not a filter (there are upper, rev, grep, wc, and pipe services in 'names')", name);
                    return;
                }
            },
        };
        stages[n] = (h, name, args);
        n += 1;
    }
    if source.is_empty() || n == 0 {
        println!("usage: <command> | <filter> [args] [| <filter> ...]");
        return;
    }

    // Wire from the last stage back to the first. The last one writes to my
    // output: the console (without POWER), or a file I redirected to.
    let mut down = output_copy();
    for i in (0..n).rev() {
        let (h, name, args) = stages[i];
        let mut m = Message::new(PIPE_CONNECT);
        m.handles[0] = down as u32;
        m.set_bytes(args.as_bytes());
        let r = call(h, &mut m);
        handle_close(down); // the filter has its own copy now
        let r = if is_err(r) { r } else { m.label };
        if is_err(r) {
            println!("pipeline: connecting {}: {}", name, err_name(r));
            return;
        }
        down = if i > 0 { handle_dup(h, R_CALL | R_GRANT) } else { 0 };
        if is_err(down) {
            println!("pipeline: {}", err_name(down));
            return;
        }
    }

    let first = stages[0];
    let mut m = Message::new(PIPE_OPEN);
    let r = call(first.0, &mut m);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) {
        println!("pipeline: opening {}: {}", first.1, err_name(r));
        end_stream(first.0);
        return;
    }
    let prev = console::set_output(first.0);
    run(source);
    let err = console::output_error();
    console::set_output(prev);
    let end = end_stream(first.0);
    let err = if err != 0 { err } else { end };
    if err != 0 {
        println!("pipeline: {} (state of my {} handle now {})", err_name(err), first.1, handle_state(first.0));
    }
}

const MAX_STAGES: usize = 8;

/// Handles closed when a pipeline is done with them.
struct Looked {
    h: [u64; MAX_STAGES],
    n: usize,
}

impl Drop for Looked {
    fn drop(&mut self) {
        for &h in &self.h[..self.n] {
            handle_close(h);
        }
    }
}

/// A copy of my output handle to give another task, able to take WRITE
/// and nothing more: the console without POWER, a pipe without WIRE (no
/// rewiring my pipeline), or a file with the fs WRITE right (APPEND needs
/// it). Those are all bit 8, so it goes by the handle's protocol.
fn output_copy() -> u64 {
    let out = console::output();
    let mut hi = HandleInfo::default();
    handle_info(out, &mut hi);
    let file = hi.protocol.starts_with(b"fs\0");
    handle_dup(out, R_CALL | R_GRANT | if file { R_FS_WRITE } else { 0 })
}

/// END the stream through `h`; returns the first error.
fn end_stream(h: u64) -> u64 {
    let mut m = Message::new(PIPE_END);
    let r = call(h, &mut m);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) { r } else { 0 }
}

fn help() {
    println!("Commands:");
    println!("  help            this text");
    println!("  echo <text>     print text");
    println!("  clear           clear the screen (also ^L)");
    println!("  cat             print the lines I type, until ^C (a keyboard source for pipelines)");
    println!("  wasm [list]     the WebAssembly modules I carry");
    println!("  wasm run <module>[.<function>] [args...] [fuel=n]  send one to the wasm server and run it");
    println!("  wasm load       paste a module as base64 (tools/wat2wasm.py --base64), end with an empty line");
    println!("  wasm call [<function>] [args...] [fuel=n]  run the module last sent");
    println!("  <cmd> | <filter> [| <filter>...]  pipe a command's output through filter servers:");
    println!("                    upper, rev (each line), grep <text>, wc; ends at the console");
    println!("  <cmd> > <file>  write a command's output to a file (>> appends); works after pipes too");
    println!("  ls [path]       list a directory (paths without / start at the current one)");
    println!("  cat <path>      print a file");
    println!("  stat <path>     a file's or directory's kind, size and inode number");
    println!("  mkdir <path>    make a directory");
    println!("  rm <path>       remove a file or an empty directory");
    println!("  cp <file> <to>  copy a file (between volumes too: cp /bin/hello.kx /disk/hello.kx)");
    println!("  cd [path]       change directory: a handle to it; there is no .., so cd / goes back");
    println!("  cd +<h>         use a directory handle I hold (say a read-only copy made with dup)");
    println!("  pwd             the current directory");
    println!("  fs [disk] [compact|crash|churn <file> <n>|fill <file> <KiB>]  the volume's report;");
    println!("                  clean its log; crash the fs server (it mounts again); overwrite a file");
    println!("                  n times; write a file of that size and read it back;");
    println!("                  with disk, the disk's volume (/disk), which survives a reboot");
    println!("  ps              list tasks (PRIV: d driver, p PCI, a ACPI, s may spawn)");
    println!("  run [-r] [+h...] <prog> [args]  spawn /bin/<prog>.kx (or a path) and wait for it");
    println!("                  to end; it gets my output and the name server, and my handle h for");
    println!("                  each +h; with -r the kernel restarts it if it crashes (all three)");
    println!("  start [+h...] <prog> [args]  the same, without waiting: it becomes a job");
    println!("  serve <name> <protocol> <prog> [args]  start it as a service: on an endpoint of");
    println!("                  its own, registered with the name server (it dies with the job)");
    println!("  jobs            my jobs; wait <job> [ms] waits for one, kill <job> ends one");
    println!("  names [crash]   the services registered with the name server; or crash it");
    println!("  names get <name>  look a service up: a handle to it in my table");
    println!("  stats           uptime, memory and IPC counters");
    println!("  ping [n]        time n IPC round trips to the ping server");
    println!("  sleep <ms>      sleep, and show how long it took");
    println!("  timeout         try IPC timeouts: recv, a call nobody answers, a poll");
    println!("  spin [ms]       busy-loop, then show timer interrupts and context switches meanwhile");
    println!("  handles         list my handles: name, kind, badge, endpoint, protocol state, rights");
    println!("  call <h> <label> [ms]  call through handle h with any label (name or number)");
    println!("  send <h> <label>       the same as a one-way send");
    println!("                         (both also take =n for args[0], +h to pass a handle, and text)");
    println!("  dup <h> <rights>       copy a client handle with fewer rights");
    println!("  mint <h> <badge> <rights>  make a client handle for the endpoint I own in h");
    println!("  close <h>              free a handle (h: a slot, or a name 'handles' shows)");
    println!("  trace <command>        run a command and show the IPC it caused (console, ping, filters)");
    println!("  trace on|off [<server>|<h>]  trace in the background; trace show prints what came in");
    println!("  regs [n]        check that n system calls preserve every register but rax/rcx/r11");
    println!("  pci             list the PCI devices, their memory BARs and who claimed them");
    println!("  pci claim <n>   try to claim device n (I'm not a PCI task: refused)");
    println!("  edu [crash]     run the edu driver's self-test (QEMU -device edu), or crash it");
    println!("  rng [n|test|crash]  n random bytes (default 32) from the virtio entropy driver,");
    println!("                  its self-test, or crash it (QEMU -device virtio-rng-pci)");
    println!("  time [<when>]   the time now, or the date of <when>: seconds since 1970 (any i64)");
    println!("                  or YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD], which it shows as seconds");
    println!("  time set <when>  set the clock (500 BC, say); time crash: crash the time service");
    println!("  usb [poke]      the USB controllers and devices the xhci driver found;");
    println!("                  poke: the driver writes its MSI-X table (it should die and restart)");
    println!("  nvme            the NVMe disk: controller, namespace, partitions, free space");
    println!("  nvme read <lba> show a block of the disk (the driver only reads)");
    println!("  nvme sum <lba> <n>  checksum n blocks (FNV-1a), and how long reading them took");
    println!("  nvme crash      crash the NVMe driver (the kernel resets it, it starts again)");
    println!("  vblk [...]      the virtio disk, as nvme: read, sum and crash too");
    println!("  acpi [check]    power: S5, power button, embedded controller, lid, AC, batteries;");
    println!("                  check: what the kernel refuses the ACPI server");
    println!("  crash [what]    fault on purpose; the kernel kills and restarts glaze:");
    println!("                    kernel  read kernel memory (default)");
    println!("                    nx      run code on the stack (NX)");
    println!("                    wx      write to my own code (read-only text)");
    println!("                    rodata  run read-only data (NX)");
    println!("                    data    run writable data (NX)");
    println!("                    int80   use the removed int 0x80 syscall gate");
    println!("  exit            exit glaze (it gets restarted)");
    println!("  reboot          reset the machine");
    println!("  poweroff        power off (through the ACPI server)");
}

fn ps() {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    println!("\x1b[1m TID  NAME        STATE           CPU%  PAGES  RESTARTS  PRIV  BASE\x1b[0m");
    for tid in 0..si.max_tasks {
        let mut t = TaskInfo::default();
        if task_info(tid, &mut t) != 0 || t.state == TASK_FREE {
            continue;
        }
        let len = t.name.iter().position(|&c| c == 0).unwrap_or(16);
        let name = core::str::from_utf8(&t.name[..len]).unwrap_or("?");
        let pct = t.cpu_ns * 1000 / si.uptime_ns.max(1);
        let mut privs = [b'-'; 4];
        for (i, (bit, c)) in PRIV_LETTERS.iter().enumerate() {
            if t.privileges & bit != 0 {
                privs[i] = *c as u8;
            }
        }
        println!(
            " {:>3}  {:<10}  {:<14} {:>3}.{}  {:>5}  {:>8}  {}  {:#x}",
            tid,
            name,
            task_state_name(t.state),
            pct / 10,
            pct % 10,
            t.user_pages,
            t.restarts,
            core::str::from_utf8(&privs).unwrap_or("?"),
            t.base
        );
    }
}

fn stats() {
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

fn ping(n: u64) {
    let n = n.max(1);
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let t0 = si.uptime_ns;
    let c0 = rdtsc();
    let mut m = Message::new(0);
    let h = handle("ping");
    for i in 0..n {
        m.label = PING_ECHO;
        m.args[0] = i;
        let r = call(h, &mut m);
        if is_err(r) || m.label != 0 || m.args[0] != i + 1 {
            println!("ping: bad reply at {} (err {:#x})", i, r);
            return;
        }
    }
    let cycles = rdtsc() - c0;
    sysinfo(&mut si);
    let ms = (si.uptime_ns - t0) / 1_000_000;
    println!(
        "{} round trips to the ping server in ~{} ms: {} cycles per call+reply",
        n,
        ms,
        cycles / n
    );
}

/// Nanoseconds since boot.

/// Whole milliseconds since `t0` (from `now_ns`).
fn ms_since(t0: u64) -> u64 {
    (now_ns() - t0) / 1_000_000
}

/// `spin <ms>`: run flat out in user mode, never blocking, and show how
/// often the kernel took the CPU away meanwhile. With nothing else ready
/// that is never: no tick interrupts the spin. If another task becomes
/// ready (a key arrives for the console), the time-slice timer preempts.
fn spin(ms: u64) {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let (t0, irq0, cs0) = (si.uptime_ns, si.timer_irqs, si.ctx_switches);
    let end = t0 + ms * 1_000_000;
    while now_ns() < end {}
    sysinfo(&mut si);
    println!(
        "spun {} ms: timer irqs +{}, context switches +{}",
        (si.uptime_ns - t0) / 1_000_000,
        si.timer_irqs - irq0,
        si.ctx_switches - cs0
    );
}

fn timeouts() {
    let mut m = Message::new(0);
    let show = |what: &str, r: u64, t0: u64| {
        let res = if r == E_TIMEOUT { "timed out" } else if is_err(r) { "failed" } else { "returned" };
        println!("{:<40} {} after {} ms (result {:#x})", what, res, ms_since(t0), r);
    };

    // Let any alarm still set from printing the command line go off first,
    // so this timeout is the only thing the timer is set for (nothing
    // printed in between): it must be enough on its own.
    sleep(20);
    // Nobody holds a handle to glaze's endpoint, so nothing ever arrives.
    let t0 = now_ns();
    let r = recv_timeout(service(), &mut m, 50);
    show("recv on my endpoint, 50 ms timeout:", r, t0);

    // The ping server takes DROP messages and never replies.
    m.label = PING_DROP;
    let t0 = now_ns();
    let r = call_timeout(handle("ping"), &mut m, 100);
    show("call with no reply, 100 ms timeout:", r, t0);

    let t0 = now_ns();
    let r = recv_timeout(service(), &mut m, 0);
    show("recv poll (0 ms):", r, t0);

    // The server is fine afterwards; its dropped call doesn't linger.
    m.label = PING_ECHO;
    m.args[0] = 41;
    let r = call_timeout(handle("ping"), &mut m, 1000);
    println!("ping server still answers: {}", if r == 0 && m.args[0] == 42 { "yes" } else { "no" });

    // The dropped call was delivered but never answered, so the kernel no
    // longer knows the handle's protocol state. RESET puts it back to idle.
    println!("ping handle after the dropped call: {}", handle_state(handle("ping")));
    m.label = PING_RESET;
    call(handle("ping"), &mut m);
    println!("ping handle after RESET: {}", handle_state(handle("ping")));
}

/// The protocol a handle speaks, by name.
fn handle_protocol(hi: &HandleInfo) -> Option<&'static Protocol> {
    let n = hi.protocol.iter().position(|&c| c == 0).unwrap_or(16);
    protocol(core::str::from_utf8(&hi.protocol[..n]).ok()?)
}

/// The protocol state of client handle `h`, by name.
fn handle_state(h: u64) -> &'static str {
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) == 0 && hi.kind == HANDLE_MEMORY && hi.state == MEM_REVOKED {
        return "revoked";
    }
    if handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_CLIENT {
        return "-";
    }
    handle_protocol(&hi).map_or("?", |p| p.state_name(hi.state))
}

/// `call <h> <label> [ms] [=arg] [+h ...] [text]` / `send ...`: send
/// any label, by name or number, through one of my handles, with `args[0]`,
/// up to two handles (`+h`) and some text, and show what the kernel and
/// the server made of it.
fn raw(is_call: bool, mut args: core::str::SplitWhitespace) {
    let op = if is_call { "call" } else { "send" };
    // The handle as it was given (a slot or a name), to show.
    let (Some(given), Some(label)) = (args.next(), args.next()) else {
        println!("usage: {} <h> <label> [timeout ms] [=arg ...] [+h ...] [text]", op);
        return;
    };
    let Some(h) = slot_arg(given) else {
        println!("{}: no handle '{}'", op, given);
        return;
    };
    let mut ms = 1000;
    let mut arg = [0u64; 4];
    let mut nargs = 0;
    let mut pass = [0u32; 2];
    let mut npass = 0;
    let mut text = [0u8; MSG_DATA];
    let mut ntext = 0;
    for a in args {
        if let Some(slot) = a.strip_prefix('+').and_then(slot_arg) {
            if npass == 2 {
                println!("{}: at most two handles per message", op);
                return;
            }
            pass[npass] = slot as u32;
            npass += 1;
        } else if let Some(n) = a.strip_prefix('=').and_then(|s| s.parse().ok()) {
            if nargs == 4 {
                println!("{}: at most four arguments", op);
                return;
            }
            arg[nargs] = n;
            nargs += 1;
        } else if let (Ok(n), 0) = (a.parse(), ntext) {
            ms = n;
        } else {
            for &b in if ntext > 0 { b" ".as_slice() } else { b"".as_slice() }.iter().chain(a.as_bytes()) {
                if ntext < MSG_DATA {
                    text[ntext] = b;
                    ntext += 1;
                }
            }
        }
    }
    let mut hi = HandleInfo::default();
    if handle_info(h, &mut hi) != 0 {
        println!("{}: no handle in slot {}", op, h);
        return;
    }
    let proto = handle_protocol(&hi);
    let Some(l) = label.parse().ok().or_else(|| proto.and_then(|p| p.label(label))) else {
        println!("{}: unknown label '{}'", op, label);
        return;
    };
    let name = proto.and_then(|p| p.label_name(l)).unwrap_or("?");
    let mut m = Message::new(l);
    m.handles = pass;
    m.args = arg;
    m.set_bytes(&text[..ntext]);
    let r = if is_call { call_timeout(h, &mut m, ms) } else { send_timeout(h, &m, ms) };
    let res = if r == 0 && is_call { m.label } else { r };
    println!("{} {} {} ({}): {} ({:#x}), state now {}", op, given, name, l, err_name(res), res, handle_state(h));
    if r == 0 && is_call && m.args[0] != 0 {
        println!("reply args[0] = {}", m.args[0]);
    }
    // Handles the reply carried are in my table now (close them when done).
    for h in m.handles.iter().filter(|&&h| r == 0 && is_call && h != 0) {
        println!("reply handle in slot {h}");
    }
}

/// A handle argument: a slot number, or the name of one of my handles
/// (`handles` shows them).
fn slot_arg(s: &str) -> Option<u64> {
    s.parse().ok().or_else(|| match handle(s) {
        0 => None,
        h => Some(h),
    })
}

fn show_new(op: &str, r: u64) {
    if is_err(r) {
        println!("{}: {} ({:#x})", op, err_name(r), r);
    } else {
        println!("{}: new handle in slot {}", op, r);
    }
}

/// `dup <h> <rights...>`: copy a client handle with fewer rights.
fn dup(mut args: core::str::SplitWhitespace) {
    let Some(h) = args.next().and_then(slot_arg) else {
        println!("usage: dup <h> <rights...|none>");
        return;
    };
    let Some(rights) = parse_rights(args) else {
        println!("dup: rights are send, call, grant, trace, POWER, WIRE, WRITE, REVOKE or none");
        return;
    };
    show_new("dup", handle_dup(h, rights));
}

/// `mint <owner h> <badge> <rights...>`: a badge is a number or up to 8
/// characters of text.
fn mint(mut args: core::str::SplitWhitespace) {
    let (Some(h), Some(b)) = (args.next().and_then(slot_arg), args.next()) else {
        println!("usage: mint <owner h> <badge> <rights...|none>");
        return;
    };
    let badge = b.parse().unwrap_or_else(|_| {
        let mut bytes = [0u8; 8];
        let n = b.len().min(8);
        bytes[..n].copy_from_slice(&b.as_bytes()[..n]);
        u64::from_le_bytes(bytes)
    });
    let Some(rights) = parse_rights(args) else {
        println!("mint: rights are send, call, grant, trace, POWER, WIRE or none");
        return;
    };
    show_new("mint", handle_mint(h, rights, badge));
}

/// Print a badge as text if it is printable ASCII ('glaze'), else as hex.
fn show_badge(b: u64) {
    let bytes = b.to_le_bytes();
    let n = bytes.iter().position(|&c| c == 0).unwrap_or(8);
    if n > 0 && bytes[n..].iter().all(|&c| c == 0) && bytes[..n].iter().all(|c| c.is_ascii_graphic()) {
        let s = core::str::from_utf8(&bytes[..n]).unwrap_or("?");
        print!("'{}'", s);
        for _ in n..8 {
            print!(" ");
        }
    } else {
        print!("{:#010x}", b);
    }
}

fn handles() {
    println!("SLOT  NAME      KIND    BADGE       ENDPOINT  STATE      EPOCH  RIGHTS");
    for h in 1..MAX_HANDLES as u64 {
        let mut hi = HandleInfo::default();
        if handle_info(h, &mut hi) != 0 {
            continue;
        }
        let name = if hi.name == 0 { "-" } else { handle_name_str(&hi.name) };
        print!("{:>4}  {:<8}  {:<6}  ", h, name, handle_kind_name(hi.kind));
        show_badge(hi.badge);
        let n = hi.protocol.iter().position(|&c| c == 0).unwrap_or(16);
        let proto = core::str::from_utf8(&hi.protocol[..n]).unwrap_or("?");
        print!("  {:<8}  {:<9}  ", proto, handle_state(h));
        if hi.kind == HANDLE_REPLY {
            print!("{:<5} ", "-");
        } else {
            print!("{:<5} ", hi.epoch);
        }
        for (bit, name) in RIGHT_NAMES {
            if hi.rights & bit != 0 {
                print!(" {}", name);
            }
        }
        for (p, bit, name) in PROTOCOL_RIGHTS {
            if p == proto && hi.rights & bit != 0 {
                print!(" {}", name);
            }
        }
        if hi.kind == HANDLE_MEMORY && hi.rights & R_MEM_WRITE != 0 {
            print!(" WRITE");
        }
        if hi.kind == HANDLE_MEMORY && hi.rights & R_MEM_REVOKE != 0 {
            print!(" REVOKE");
        }
        println!();
    }
}

/// Fill every general-purpose register (except rsp, and rax/rcx/r11, which
/// `syscall` uses) with a pattern, make a system call, and compare.
fn regs(n: u64) {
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

fn crash(what: &str) {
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

// ---------------------------------------------------------------------------
// trace: show the IPC the kernel records on the endpoints glaze may trace
// ---------------------------------------------------------------------------

/// The handles glaze traces through, and each one's read cursor.
const NT: usize = 14;
/// Each one's handle name, and the name it is shown and picked by.
const TRACED: [(&str, &str); NT] = [
    ("console", "console"),
    ("ping", "ping"),
    ("upper", "upper"),
    ("rev", "rev"),
    ("grep", "grep"),
    ("wc", "wc"),
    ("wasm", "wasm"),
    ("fs", "fs"),
    ("block", "ramdisk"),
    ("disk", "nvme"),
    ("diskfs", "diskfs"),
    ("rng", "rng"),
    ("time", "time"),
    ("vblk", "vblk"),
];

/// `TRACED` with my handle to each.
fn traced() -> [(u64, &'static str); NT] {
    TRACED.map(|(h, name)| (handle(h), name))
}
static CURSORS: [core::sync::atomic::AtomicU64; NT] = [const { core::sync::atomic::AtomicU64::new(0) }; NT];

fn cursor(i: usize) -> &'static core::sync::atomic::AtomicU64 {
    &CURSORS[i]
}

/// Turn tracing on or off for the endpoints picked by `which` (all of them
/// for ""). Returns which ones were on before.
fn set_tracing(which: &str, on: bool) -> [bool; NT] {
    let mut was = [false; NT];
    for (i, &(h, name)) in traced().iter().enumerate() {
        if which.is_empty() || which == name {
            let r = trace(h, on);
            if is_err(r) {
                println!("trace {}: {}", name, err_name(r));
            }
            was[i] = r == 1;
        }
    }
    was
}

fn trace_cmd(rest: &str) {
    let (word, arg) = rest.split_once(' ').map_or((rest, ""), |(w, a)| (w, a.trim()));
    match word {
        "" => println!("usage: trace <command> | trace on|off [<server>|<slot>] | trace show"),
        "on" | "off" => {
            if let Ok(slot) = arg.parse::<u64>() {
                // Any handle of mine: the kernel decides (R_TRACE).
                let r = trace(slot, word == "on");
                println!("trace {} {}: {}", word, slot, if is_err(r) { err_name(r) } else { "ok" });
                return;
            }
            if !arg.is_empty() && !TRACED.iter().any(|&(_, n)| n == arg) {
                println!("trace: I can trace console, ping, upper, rev, grep, wc and wasm (or give a handle slot)");
                return;
            }
            if word == "on" {
                // Show only what happens from now on.
                for (i, &(h, name)) in traced().iter().enumerate() {
                    if arg.is_empty() || arg == name {
                        let mut tr = TraceRead::new();
                        trace_read(h, u64::MAX, &mut tr);
                        cursor(i).store(tr.next, core::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            set_tracing(arg, word == "on");
        }
        "show" => show_trace(),
        _ => {
            for (i, &(h, _)) in traced().iter().enumerate() {
                let mut tr = TraceRead::new();
                trace_read(h, u64::MAX, &mut tr);
                cursor(i).store(tr.next, core::sync::atomic::Ordering::Relaxed);
            }
            let was = set_tracing("", true);
            run(rest);
            for (i, &(h, _)) in traced().iter().enumerate() {
                trace(h, was[i]);
            }
            show_trace();
        }
    }
}

/// Events read from one endpoint, a batch at a time.
struct Source {
    h: u64,
    i: usize,
    proto: Option<&'static Protocol>,
    batch: TraceRead,
    pos: usize,
    lost: u64,
}

impl Source {
    fn peek(&mut self) -> Option<TraceEvent> {
        if self.pos == self.batch.count as usize {
            let c = cursor(self.i);
            let at = c.load(core::sync::atomic::Ordering::Relaxed);
            if is_err(trace_read(self.h, at, &mut self.batch)) {
                self.batch.count = 0;
                return None;
            }
            self.lost += self.batch.lost;
            c.store(self.batch.next, core::sync::atomic::Ordering::Relaxed);
            self.pos = 0;
            if self.batch.count == 0 {
                return None;
            }
        }
        Some(self.batch.events[self.pos])
    }
}

fn pci<'a>(mut parts: impl Iterator<Item = &'a str>) {
    use abi::pci::*;
    if parts.next() == Some("claim") {
        let n = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        println!("pci claim {}: {}", n, err_name(pci_claim(n)));
        return;
    }
    let mut info = PciInfo::default();
    let mut i = 0;
    while pci_info(i, &mut info) == 0 {
        let b = info.bdf;
        print!(
            "{:2} {:02x}:{:02x}.{} {:04x}:{:04x} {}",
            i,
            b >> 8,
            (b >> 3) & 31,
            b & 7,
            info.vendor,
            info.device,
            Describe(info.vendor, info.class, info.subclass, info.progif)
        );
        for (n, bar) in info.bars.iter().enumerate().filter(|(_, b)| b.kind == BAR_MEM) {
            let (size, unit) = if bar.size >= 1 << 20 { (bar.size >> 20, "M") } else { (bar.size.div_ceil(1024), "K") };
            print!("  bar{} {:#x} {}{}", n, bar.base, size, unit);
        }
        if info.msix != 0 {
            print!("  MSI-X");
        }
        if info.msi != 0 {
            print!("  MSI");
        }
        if info.owner != 0 {
            print!("  [{}]", name_str(&task_name(info.owner as u8)));
        }
        println!();
        i += 1;
    }
    println!("{} devices", i);
}

/// Power off through the ACPI server (the firmware's \_S5); if it can't,
/// through the console and the kernel, which know only QEMU's sleep type.
fn poweroff() {
    let mut m = Message::new(ACPI_POWEROFF);
    let r = call_timeout(handle("acpi"), &mut m, 5000);
    let why = if is_err(r) { r } else { m.label };
    println!("poweroff: the ACPI server couldn't ({}), asking the kernel", err_name(why));
    let r = console::poweroff();
    if r == E_UNSUPPORTED {
        println!("poweroff failed: the kernel knows only QEMU's sleep type");
    } else {
        println!("poweroff failed (error {})", r as i64);
    }
}

fn acpi(what: Option<&str>) {
    if what == Some("check") {
        let mut m = Message::new(ACPI_CHECK);
        let r = call_timeout(handle("acpi"), &mut m, 5000);
        if is_err(r) {
            println!("acpi check: {}", err_name(r));
        } else {
            println!("{}{}", core::str::from_utf8(m.bytes()).unwrap_or("?"), if m.label == 0 { "" } else { " (FAILED)" });
        }
        return;
    }
    for n in 0.. {
        let mut m = Message::new(ACPI_LIST);
        m.args[0] = n;
        let r = call_timeout(handle("acpi"), &mut m, 5000);
        if is_err(r) {
            println!("acpi: {}", err_name(r));
            return;
        }
        if m.label != 0 {
            return;
        }
        println!("{}", core::str::from_utf8(m.bytes()).unwrap_or("?"));
    }
}

fn usb(what: Option<&str>) {
    if what == Some("poke") {
        let mut m = Message::new(USB_POKE);
        println!("usb poke: {}", err_name(call_timeout(handle("usb"), &mut m, 10_000)));
        return;
    }
    for n in 0.. {
        let mut m = Message::new(USB_LIST);
        m.args[0] = n;
        let r = call_timeout(handle("usb"), &mut m, 5000);
        if is_err(r) {
            println!("usb: {}", err_name(r));
            return;
        }
        if m.label != 0 {
            if n == 0 {
                println!("usb: no xHCI controllers");
            }
            return;
        }
        println!("{}", core::str::from_utf8(m.bytes()).unwrap_or("?"));
    }
}

/// `nvme` and `vblk`: a disk driver (`PROTO_DISK`), called `name`, through
/// handle `h`.
fn disk<'a>(name: &str, h: u64, mut parts: impl Iterator<Item = &'a str>) {
    match parts.next() {
        None => {
            for n in 0.. {
                let mut m = Message::new(DISK_LIST);
                m.args[0] = n;
                let r = call_timeout(h, &mut m, 5000);
                if is_err(r) {
                    println!("{}: {}", name, err_name(r));
                    return;
                }
                if m.label != 0 {
                    return;
                }
                println!("{}", core::str::from_utf8(m.bytes()).unwrap_or("?"));
            }
        }
        Some("crash") => {
            let mut m = Message::new(DISK_CRASH);
            println!("{} crash: {}", name, err_name(call_timeout(h, &mut m, 10_000)));
        }
        Some("read") => {
            let Some(lba) = parts.next().and_then(|s| s.parse::<u64>().ok()) else {
                println!("usage: {} read <lba>", name);
                return;
            };
            // Ask for nothing first: the reply says the block size.
            let read = |at: u64, len: usize, m: &mut Message| {
                *m = Message::new(DISK_READ);
                m.args[0] = at;
                m.args[1] = len as u64;
                let r = call_timeout(h, m, 5000);
                if is_err(r) { r } else { m.label }
            };
            let mut m = Message::new(0);
            let r = read(0, 0, &mut m);
            if is_err(r) {
                println!("{} read {}: {}", name, lba, err_name(r));
                return;
            }
            let bs = m.args[0];
            // The block in message-sized pieces; at most 512 bytes shown.
            let size = bs.min(512) as usize;
            if bs > 512 {
                println!("{} read {}: blocks are {} bytes; the first 512:", name, lba, bs);
            }
            let mut block = [0u8; 512];
            let mut got = 0;
            while got < size {
                let r = read(lba.saturating_mul(bs) + got as u64, size - got, &mut m);
                if is_err(r) || m.len == 0 {
                    println!("{} read {}: {}", name, lba, err_name(r));
                    return;
                }
                let b = m.bytes();
                block[got..got + b.len()].copy_from_slice(b);
                got += b.len();
            }
            for row in 0..got.div_ceil(16) {
                let line = &block[row * 16..(row * 16 + 16).min(got)];
                let mut hex = [b' '; 48];
                let mut text = [b' '; 16];
                for (i, &c) in line.iter().enumerate() {
                    const H: &[u8; 16] = b"0123456789abcdef";
                    hex[i * 3] = H[(c >> 4) as usize];
                    hex[i * 3 + 1] = H[(c & 15) as usize];
                    text[i] = if (0x20..0x7F).contains(&c) { c } else { b'.' };
                }
                println!(
                    "{:04x}  {}  {}",
                    row * 16,
                    core::str::from_utf8(&hex).unwrap_or(""),
                    core::str::from_utf8(&text[..line.len()]).unwrap_or("")
                );
            }
        }
        Some("sum") => {
            let (Some(lba), Some(n)) = (parts.next().and_then(|s| s.parse::<u64>().ok()), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} sum <lba> <blocks>", name);
                return;
            };
            // FNV-1a over the blocks' bytes, read in message-sized pieces.
            let mut m = Message::new(DISK_READ);
            let r = call_timeout(h, &mut m, 5000);
            let r = if is_err(r) { r } else { m.label };
            if is_err(r) {
                println!("{} sum: {}", name, err_name(r));
                return;
            }
            let bs = m.args[0];
            let (mut at, end) = (lba.saturating_mul(bs), lba.saturating_add(n).saturating_mul(bs));
            let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
            let t0 = now_ns();
            while at < end {
                let mut m = Message::new(DISK_READ);
                m.args[0] = at;
                m.args[1] = (end - at) as u64;
                let r = call_timeout(h, &mut m, 5000);
                let r = if is_err(r) { r } else { m.label };
                if is_err(r) || m.len == 0 {
                    println!("{} sum: block {}: {}", name, at / bs, err_name(r));
                    return;
                }
                for &b in m.bytes() {
                    sum = (sum ^ b as u64).wrapping_mul(0x100_0000_01b3);
                }
                at += m.len;
            }
            println!("{} sum: {} blocks from {}: fnv1a {:016x} in {} ms", name, n, lba, sum, ms_since(t0));
        }
        Some(_) => println!("usage: {} [read <lba> | sum <lba> <blocks> | crash]", name),
    }
}

fn edu(what: Option<&str>) {
    let mut m = Message::new(if what == Some("crash") { EDU_CRASH } else { EDU_TEST });
    let r = call_timeout(handle("edu"), &mut m, 10_000);
    if what == Some("crash") {
        println!("edu crash: {}", err_name(r));
        return;
    }
    if is_err(r) {
        println!("edu: {}", err_name(r));
        return;
    }
    let text = core::str::from_utf8(m.bytes()).unwrap_or("?");
    if m.label == 0 {
        println!("edu: ok: {}", text);
    } else {
        println!("edu: {}: {}", err_name(m.label), text);
    }
}

fn rng(what: Option<&str>) {
    let (label, n) = match what {
        Some("test") => (RNG_TEST, 0),
        Some("crash") => (RNG_CRASH, 0),
        None => (RNG_READ, 32),
        Some(w) => match w.parse::<u64>() {
            Ok(n) => (RNG_READ, n),
            Err(_) => return println!("usage: rng [n|test|crash]"),
        },
    };
    let mut m = Message::new(label);
    m.args[0] = n;
    let r = call_timeout(handle("rng"), &mut m, 10_000);
    let what = what.unwrap_or("32");
    if is_err(r) {
        return println!("rng {}: {}", what, err_name(r));
    }
    if m.label != 0 {
        let text = core::str::from_utf8(m.bytes()).unwrap_or("?");
        return println!("rng {}: {}{}{}", what, err_name(m.label), if text.is_empty() { "" } else { ": " }, text);
    }
    if label == RNG_TEST {
        return println!("rng: ok: {}", core::str::from_utf8(m.bytes()).unwrap_or("?"));
    }
    print!("rng: {} bytes:", m.bytes().len());
    for b in m.bytes() {
        print!(" {:02x}", b);
    }
    println!();
}

/// The time service: NOW, FORMAT, PARSE, SET (glaze's handle has the SET
/// right) or CRASH.
fn time<'a>(parts: impl Iterator<Item = &'a str>) {
    // The words, joined by single spaces.
    let mut text = [0u8; MSG_DATA];
    let mut len = 0;
    for w in parts {
        for b in (if len > 0 { " " } else { "" }).bytes().chain(w.bytes()) {
            if len == MSG_DATA {
                return println!("time: too long");
            }
            text[len] = b;
            len += 1;
        }
    }
    let text = core::str::from_utf8(&text[..len]).unwrap_or("");
    let ask = |label: u64, args: u64, data: &str, m: &mut Message| -> bool {
        *m = Message::new(label);
        m.args[0] = args;
        m.set_bytes(data.as_bytes());
        let r = call_timeout(handle("time"), m, 5_000);
        let r = if is_err(r) { r } else { m.label };
        if is_err(r) {
            let why = core::str::from_utf8(m.bytes()).unwrap_or("");
            let why = if r == m.label && !why.is_empty() { why } else { err_name(r) };
            println!("time: {}", why);
        }
        !is_err(r)
    };
    let mut m = Message::new(0);
    if text == "crash" {
        if ask(TIME_CRASH, 0, "", &mut m) {
            println!("time: it didn't crash");
        }
        return;
    }
    let (set, when) = match text.strip_prefix("set") {
        Some(w) if w.is_empty() || w.starts_with(' ') => (true, w.trim_start()),
        _ => (false, text),
    };
    let secs = if when.is_empty() {
        None
    } else if let Ok(n) = when.parse::<i64>() {
        Some(n)
    } else if ask(TIME_PARSE, 0, when, &mut m) {
        Some(m.args[0] as i64)
    } else {
        return;
    };
    match (set, secs) {
        (true, None) => println!("usage: time set <seconds since 1970 | YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD]>"),
        (true, Some(t)) => {
            if ask(TIME_SET, t as u64, "", &mut m) {
                println!("time: set to {} ({})", core::str::from_utf8(m.bytes()).unwrap_or("?"), m.args[0] as i64);
            }
        }
        (false, Some(t)) => {
            if ask(TIME_FORMAT, t as u64, "", &mut m) {
                println!("{}: {}", t, core::str::from_utf8(m.bytes()).unwrap_or("?"));
            }
        }
        (false, None) => {
            if ask(TIME_NOW, 0, "", &mut m) {
                let from = match m.args[2] {
                    TIME_FROM_RTC => "from the CMOS clock",
                    TIME_FROM_SET => "as set",
                    _ => "no clock: counted from 1970 at boot",
                };
                println!("{} ({}, {})", core::str::from_utf8(m.bytes()).unwrap_or("?"), m.args[0] as i64, from);
            }
        }
    }
}

fn task_name(tid: u8) -> [u8; 16] {
    let mut t = TaskInfo::default();
    task_info(tid as u64, &mut t);
    t.name
}

fn name_str(n: &[u8; 16]) -> &str {
    let len = n.iter().position(|&c| c == 0).unwrap_or(16);
    core::str::from_utf8(&n[..len]).unwrap_or("?")
}

/// Print the trace events that came in since the last time, from all the
/// endpoints glaze traces, in order. Tracing is paused meanwhile, so the
/// printing doesn't trace itself.
fn show_trace() {
    let was = set_tracing("", false);
    let mut src: [Source; NT] = core::array::from_fn(|i| {
        let mut hi = HandleInfo::default();
        let h = handle(TRACED[i].0);
        handle_info(h, &mut hi);
        Source { h, i, proto: handle_protocol(&hi), batch: TraceRead::new(), pos: 0, lost: 0 }
    });
    // Calls in flight, to show what a reply answers and how long it took:
    // (client, call number, label, time).
    let mut calls = [(0u8, 0u64, 0u64, 0u64); 16];
    let mut ncalls = 0;
    let mut t0 = None;
    let mut n = 0;
    loop {
        // The source whose next event is the oldest.
        let mut next: Option<(usize, u64)> = None;
        for (i, s) in src.iter_mut().enumerate() {
            if let Some(ev) = s.peek()
                && next.is_none_or(|(_, seq)| ev.seq < seq)
            {
                next = Some((i, ev.seq));
            }
        }
        let Some((i, _)) = next else { break };
        let ev = src[i].batch.events[src[i].pos];
        src[i].pos += 1;
        let start = *t0.get_or_insert(ev.time_ns);
        if ev.kind == TR_CALL {
            calls[ncalls % calls.len()] = (ev.client, ev.call, ev.label, ev.time_ns);
            ncalls += 1;
        }
        let call = calls.iter().find(|c| c.0 == ev.client && c.1 == ev.call && ev.call != 0).copied();
        print_event(&ev, src[i].proto, TRACED[i].1, ev.time_ns - start, call.map(|c| (c.2, c.3)));
        n += 1;
    }
    // Each source counts the same overwritten events; report them once.
    let lost = src.iter().map(|s| s.lost).max().unwrap_or(0);
    if n == 0 {
        println!("(no IPC traced)");
    }
    if lost > 0 {
        println!("({} events were overwritten before they were shown: the kernel keeps the last {})", lost, TRACE_RING);
    }
    for (i, &(h, _)) in traced().iter().enumerate() {
        if was[i] {
            trace(h, true);
        }
    }
}

fn print_event(ev: &TraceEvent, proto: Option<&'static Protocol>, ep: &str, dt: u64, call: Option<(u64, u64)>) {
    let label = |l: u64| proto.and_then(|p| p.label_name(l)).unwrap_or("?");
    let state = |s: u8| proto.map_or("?", |p| p.state_name(s as u64));
    let multi = proto.is_some_and(|p| p.states.len() > 1);
    let (client, server) = (task_name(ev.client), task_name(ev.server));
    let (client, server) = (name_str(&client), name_str(&server));
    print!("{:>4}.{:03} ms  ", dt / 1_000_000, dt / 1000 % 1000);
    match ev.kind {
        TR_CALL | TR_SEND => {
            print!("{:<8} {:<7} {} {}", client, trace_kind_name(ev.kind), ep, label(ev.label));
            if ev.arg0 != 0 {
                print!(" ={}", ev.arg0);
            }
            if multi && ev.before != ev.after {
                print!("  [{} -> {}]", state(ev.before), state(ev.after));
            } else if multi {
                print!("  [{}]", state(ev.before));
            }
        }
        TR_REJECT => {
            print!("{:<8} REJECT  {} {}: {}", client, ep, label(ev.label), err_name(ev.result));
            if multi {
                print!(" in state {}", state(ev.before));
            }
        }
        TR_DELIVER => {
            print!("{:<8} took    {} from {}", server, label(ev.label), client);
            if ev.replays > 0 {
                print!(" (replay {})", ev.replays);
            }
        }
        TR_REPLY => {
            let what = call.map_or("?", |c| label(c.0));
            let res = if is_err(ev.label) { err_name(ev.label) } else { "ok" };
            print!("{:<8} reply   {} -> {}", server, what, res);
            if ev.arg0 != 0 {
                print!(" ={}", ev.arg0);
            }
            print!(" to {}", client);
            if let Some((_, t)) = call {
                print!("  ({} us)", (ev.time_ns - t) / 1000);
            }
        }
        TR_FAIL => {
            print!("{:<8} FAIL    {} {}: {}", client, ep, label(ev.label), err_name(ev.result));
            if multi {
                print!(", state now {}", state(ev.after));
            }
        }
        TR_REPLAY => {
            print!("{:<8} replay  {} from {} to the restarted {}", "kiln", label(ev.label), client, server);
        }
        TR_LATE => {
            print!("{:<8} late    reply to {}, who stopped waiting: dropped", server, client);
        }
        TR_IRQ => print!("{:<8} irq     {} -> {}", "kiln", ev.label, server),
        _ => print!("? event {}", ev.kind),
    }
    println!();
}

// ---------------------------------------------------------------------------
// wasm: run WebAssembly modules in the wasm runtime server
// ---------------------------------------------------------------------------

/// Modules glaze carries (assembled from user/wasm/*.wat by tools/wat2wasm.py).
const WASM_MODULES: [(&str, &[u8], &str); 5] = [
    ("hello", include_bytes!("../../wasm/hello.wasm"), "prints a greeting"),
    ("fib", include_bytes!("../../wasm/fib.wasm"), "fib <n>: the n-th Fibonacci number, recursively"),
    ("primes", include_bytes!("../../wasm/primes.wasm"), "primes [n]: prints the primes below n, returns the count"),
    ("traps", include_bytes!("../../wasm/traps.wasm"), "oob, unreachable, div0, spin, deep, grow: ways to fail"),
    ("ops", include_bytes!("../../wasm/ops.wasm"), "374 integer operations checked against V8's answers (0: all match)"),
];

fn wasm(mut args: core::str::SplitWhitespace) {
    match args.next() {
        None | Some("list") => {
            for (name, bytes, what) in WASM_MODULES {
                println!("  {:<7} {:>4} bytes  {}", name, bytes.len(), what);
            }
        }
        Some("run") => {
            let Some(target) = args.next() else {
                println!("usage: wasm run <module>[.<function>] [args...] [fuel=n]");
                return;
            };
            let (module, func) = target.split_once('.').unwrap_or((target, ""));
            let Some(&(_, bytes, _)) = WASM_MODULES.iter().find(|m| m.0 == module) else {
                println!("wasm: no module '{}' (try 'wasm list')", module);
                return;
            };
            if wasm_send(bytes) {
                wasm_call(func, args);
            }
        }
        Some("load") => wasm_load(),
        Some("call") => {
            let mut rest = args.clone();
            let func = match rest.next() {
                Some(f) if f.parse::<i64>().is_err() && !f.starts_with("fuel=") => {
                    args.next();
                    f
                }
                _ => "",
            };
            wasm_call(func, args);
        }
        Some(other) => println!("wasm: unknown subcommand '{}' (list, run, load, call)", other),
    }
}

fn wasm_simple(label: u64, data: &[u8]) -> (u64, Message) {
    let mut m = Message::new(label);
    m.set_bytes(data);
    let r = call(handle("wasm"), &mut m);
    (if is_err(r) { r } else { m.label }, m)
}

/// Send a module to the wasm server: BEGIN, then CHUNKs.
fn wasm_send(bytes: &[u8]) -> bool {
    let (r, _) = wasm_simple(WASM_BEGIN, &[]);
    if is_err(r) {
        println!("wasm: BEGIN: {}", err_name(r));
        return false;
    }
    for chunk in bytes.chunks(MSG_DATA) {
        let (r, m) = wasm_simple(WASM_CHUNK, chunk);
        if is_err(r) {
            println!("wasm: {}: {}", err_name(r), core::str::from_utf8(m.bytes()).unwrap_or("?"));
            return false;
        }
    }
    true
}

/// RUN `func` (empty: main) of the module the server has, with integer
/// arguments and `fuel=n`. What the module prints goes to my output (so a
/// module can feed a pipeline); the result goes to the console.
fn wasm_call(func: &str, args: core::str::SplitWhitespace) {
    let mut m = Message::new(WASM_RUN);
    let mut n = 0;
    for a in args {
        if let Some(f) = a.strip_prefix("fuel=").and_then(|f| f.parse().ok()) {
            m.args[0] = f;
        } else if let Ok(v) = a.parse::<i64>() {
            if n == 3 {
                println!("wasm: at most three arguments");
                return;
            }
            m.args[1 + n] = v as u64;
            n += 1;
        } else {
            println!("wasm: '{}' is not a number", a);
            return;
        }
    }
    m.set_bytes(func.as_bytes());
    // The server gets a copy of my output handle without POWER or WIRE: it
    // may only write.
    let out = output_copy();
    if !is_err(out) {
        m.handles[0] = out as u32;
    }
    let r = call(handle("wasm"), &mut m);
    if !is_err(out) {
        handle_close(out);
    }
    let r = if is_err(r) { r } else { m.label };
    let name = if func.is_empty() { "main" } else { func };
    let mut w = console::Writer::console();
    use core::fmt::Write;
    if is_err(r) {
        let _ = writeln!(w, "wasm: {}: {} ({})", name, core::str::from_utf8(m.bytes()).unwrap_or("?"), err_name(r));
    } else if m.args[2] != 0 {
        let v = if m.args[3] == 0x7F { m.args[0] as u32 as i32 as i64 } else { m.args[0] as i64 };
        let _ = writeln!(w, "wasm: {} returned {} ({} instructions)", name, v, m.args[1]);
    } else {
        let _ = writeln!(w, "wasm: {} done ({} instructions)", name, m.args[1]);
    }
    w.flush();
}

/// `wasm load`: read a module as base64 from the console, up to an empty
/// line, and send it to the wasm server as it comes.
fn wasm_load() {
    console::write(b"(paste the module as base64, then an empty line; ^C cancels)\n");
    let (r, _) = wasm_simple(WASM_BEGIN, &[]);
    if is_err(r) {
        println!("wasm: BEGIN: {}", err_name(r));
        return;
    }
    let mut chunk = Message::new(WASM_CHUNK);
    let (mut acc, mut nbits, mut total) = (0u32, 0, 0usize);
    let mut last_newline = true;
    let mut buf = [0u8; 32];
    let mut failed = false;
    'read: loop {
        let n = console::read(&mut buf);
        for &c in &buf[..n] {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'\n' if last_newline => break 'read,
                b'\n' => {
                    last_newline = true;
                    continue;
                }
                3 => {
                    console::write(b"^C\n");
                    return;
                }
                _ => continue, // '=' padding, spaces
            };
            last_newline = false;
            acc = acc << 6 | v as u32;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                total += 1;
                if failed {
                    continue; // read the rest of the paste, but send nothing
                }
                chunk.data[chunk.len as usize] = (acc >> nbits) as u8;
                chunk.len += 1;
                if chunk.len as usize == MSG_DATA {
                    failed = !wasm_chunk(&mut chunk);
                }
            }
        }
    }
    if chunk.len > 0 && !failed {
        failed = !wasm_chunk(&mut chunk);
    }
    if !failed {
        println!("wasm: sent {} bytes; 'wasm call [function] [args]' runs it", total);
    }
}

fn wasm_chunk(chunk: &mut Message) -> bool {
    let r = call(handle("wasm"), chunk);
    let r = if is_err(r) { r } else { chunk.label };
    if is_err(r) {
        println!("wasm: {}: {}", err_name(r), core::str::from_utf8(chunk.bytes()).unwrap_or("?"));
    }
    *chunk = Message::new(WASM_CHUNK);
    !is_err(r)
}

// ---------------------------------------------------------------------------
// Files: the fs server, through handles. My root directory handle is `fs`;
// the current directory is another directory handle (or `fs` itself).
// /disk is the disk fs's root, `diskfs`: a second volume, a second server.
// ---------------------------------------------------------------------------

/// The current directory's handle, and whether `cd` opened it (and so
/// closes it when it moves on) or it is one I hold anyway.
/// 0 until `cd` first moves: the root directory (`fs`).
static CWD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static CWD_OPENED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Its path, for `pwd` (the fs server keeps none: a handle is all there is).
static mut CWD_PATH: ([u8; 128], usize) = ([0; 128], 0);

const FS_MS: u64 = 10_000;

fn cwd() -> u64 {
    match CWD.load(core::sync::atomic::Ordering::Relaxed) {
        0 => handle("fs"),
        h => h,
    }
}

/// Which handle a path starts from, and the rest of it: `/disk/x` from the
/// disk volume's root, `/x` from the root, `x` from the current directory.
/// Trailing slashes are dropped.
fn resolve(path: &str) -> (u64, &str) {
    match path.strip_prefix('/') {
        Some(rest) => {
            let rest = rest.trim_matches('/');
            match rest.strip_prefix("disk") {
                Some(r) if r.is_empty() || r.starts_with('/') => (handle("diskfs"), r.trim_start_matches('/')),
                _ => (handle("fs"), rest),
            }
        }
        None => (cwd(), path.trim_end_matches('/')),
    }
}

/// Call the fs through `h`; the reply, or the error.
fn fs_call(h: u64, label: u64, arg: u64, data: &[u8]) -> Result<Message, u64> {
    let mut m = Message::new(label);
    m.args[0] = arg;
    m.set_bytes(data);
    let r = call_timeout(h, &mut m, FS_MS);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) { Err(r) } else { Ok(m) }
}

/// Open `path`: a new handle in my table (close it when done), and STAT's
/// answer.
fn open(path: &str, rw: bool, flags: u64) -> Result<(u64, Message), u64> {
    let (h, rest) = resolve(path);
    let m = fs_call(h, if rw { FS_OPEN_RW } else { FS_OPEN }, flags, rest.as_bytes())?;
    Ok((m.handles[0] as u64, m))
}

fn fs_err(cmd: &str, path: &str, e: u64) {
    println!("{}: {}: {}", cmd, path, err_name(e));
}

/// `cmd > file`, `cmd >> file`: the command's output goes to the file.
fn redirect(line: &str) {
    let at = line.rfind('>').unwrap();
    let append = line[..at].ends_with('>');
    let cmd = line[..if append { at - 1 } else { at }].trim();
    let path = line[at + 1..].trim();
    if cmd.is_empty() || path.is_empty() || path.contains(' ') {
        println!("usage: <command> > <file>  or  <command> >> <file>");
        return;
    }
    let flags = FS_CREATE | if append { 0 } else { FS_TRUNC };
    let (h, _) = match open(path, true, flags) {
        Ok(x) => x,
        Err(e) => return fs_err(">", path, e),
    };
    let prev = console::set_output(h);
    run(cmd);
    let err = console::output_error();
    console::set_output(prev);
    handle_close(h);
    if err != 0 {
        fs_err(">", path, err);
    }
}

fn cat_file(path: &str) {
    let (h, st) = match open(path, false, 0) {
        Ok(x) => x,
        Err(e) => return fs_err("cat", path, e),
    };
    if st.args[0] != abi::fs::KIND_FILE as u64 {
        handle_close(h);
        return fs_err("cat", path, E_INVAL);
    }
    let mut off = 0;
    let mut last = b'\n';
    loop {
        match fs_call(h, FS_READ, off, b"") {
            Ok(m) if m.len == 0 => break,
            Ok(m) => {
                last = m.bytes()[m.bytes().len() - 1];
                // Through my output, so `cat f | upper` and `cat a > b` work.
                let r = console::write_to(console::output(), m.bytes());
                if is_err(r) {
                    break; // the pipeline or file reports it
                }
                off += m.len;
            }
            Err(e) => {
                fs_err("cat", path, e);
                break;
            }
        }
    }
    if last != b'\n' && console::output() == console::handle() {
        println!(); // keep the prompt on a line of its own
    }
    handle_close(h);
}

fn ls(path: &str) {
    let (h, opened) = if path.is_empty() {
        (cwd(), false)
    } else {
        match open(path, false, 0) {
            Ok((h, st)) if st.args[0] == abi::fs::KIND_DIR as u64 => (h, true),
            Ok((h, st)) => {
                println!("{:>8}  {}", st.args[1], path);
                handle_close(h);
                return;
            }
            Err(e) => return fs_err("ls", path, e),
        }
    };
    for i in 0.. {
        match fs_call(h, FS_LIST, i, b"") {
            Ok(m) => {
                let name = core::str::from_utf8(m.bytes()).unwrap_or("?");
                if m.args[0] == abi::fs::KIND_DIR as u64 {
                    println!("{:>8}  {}/", "dir", name);
                } else {
                    println!("{:>8}  {}", m.args[1], name);
                }
            }
            Err(E_NOENT) => break,
            Err(e) => {
                fs_err("ls", path, e);
                break;
            }
        }
    }
    if opened {
        handle_close(h);
    }
}

fn stat(path: &str) {
    let (h, rest) = resolve(path);
    match fs_call(h, FS_OPEN, 0, rest.as_bytes()) {
        Ok(m) => {
            handle_close(m.handles[0] as u64);
            let kind = if m.args[0] == abi::fs::KIND_DIR as u64 { "directory" } else { "file" };
            let unit = if m.args[0] == abi::fs::KIND_DIR as u64 { "entries" } else { "bytes" };
            println!("{}: {}, {} {}, inode {}", if path.is_empty() { "." } else { path }, kind, m.args[1], unit, m.args[2]);
        }
        Err(e) => fs_err("stat", path, e),
    }
}

/// `cp from to`: read one file, write another (made, or emptied first),
/// 256 KiB at a time through a memory object; either may be on either
/// volume.
fn cp(from: &str, to: &str) {
    let bulk = match Bulk::new() {
        Ok(b) => b,
        Err(e) => return println!("cp: no buffer: {}", err_name(e)),
    };
    let (src, st) = match open(from, false, 0) {
        Ok(x) => x,
        Err(e) => return fs_err("cp", from, e),
    };
    if st.args[0] != abi::fs::KIND_FILE as u64 {
        handle_close(src);
        return fs_err("cp", from, E_INVAL);
    }
    let (dst, _) = match open(to, true, FS_CREATE | FS_TRUNC) {
        Ok(x) => x,
        Err(e) => {
            handle_close(src);
            return fs_err("cp", to, e);
        }
    };
    let mut off = 0;
    let r = loop {
        let n = match bulk.call(src, FS_READ_MEM, off, BULK) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err((from, e)),
        };
        if let Err(e) = bulk.call(dst, FS_WRITE_MEM, off, n) {
            break Err((to, e));
        }
        off += n;
    };
    handle_close(src);
    handle_close(dst);
    match r {
        Ok(()) => println!("cp: {} bytes", off),
        Err((path, e)) => fs_err("cp", path, e),
    }
}

fn mkdir(path: &str) {
    match open(path, true, FS_CREATE | FS_DIR) {
        Ok((h, _)) => {
            handle_close(h);
        }
        Err(e) => fs_err("mkdir", path, e),
    }
}

fn rm(path: &str) {
    let (h, rest) = resolve(path);
    if let Err(e) = fs_call(h, FS_UNLINK, 0, rest.as_bytes()) {
        fs_err("rm", path, e);
    }
}

fn set_cwd(h: u64, opened: bool, path: &[u8]) {
    use core::sync::atomic::Ordering::Relaxed;
    let old = CWD.swap(h, Relaxed);
    if CWD_OPENED.swap(opened, Relaxed) && old != h {
        handle_close(old);
    }
    // Only this task's one thread touches it.
    let p = unsafe { &mut *core::ptr::addr_of_mut!(CWD_PATH) };
    let n = path.len().min(p.0.len());
    p.0[..n].copy_from_slice(&path[..n]);
    p.1 = n;
}

fn cwd_path() -> &'static str {
    let p = unsafe { &*core::ptr::addr_of!(CWD_PATH) };
    core::str::from_utf8(&p.0[..p.1]).unwrap_or("?")
}

/// `cd path`: open the directory and make that handle the current one (a
/// writable handle if my current one can write, else read-only). `cd /`
/// goes back to the root; `cd +slot` uses a handle I already hold.
fn cd(path: &str) {
    if path == "/" {
        return set_cwd(handle("fs"), false, b"");
    }
    if let Some(slot) = path.strip_prefix('+').and_then(slot_arg) {
        return match fs_call(slot, FS_STAT, 0, b"") {
            Ok(m) if m.args[0] == abi::fs::KIND_DIR as u64 => {
                let mut label = [0u8; 16];
                let mut w = Buf { b: &mut label, n: 0 };
                let _ = core::fmt::Write::write_fmt(&mut w, format_args!("<slot {}>", slot));
                let n = w.n;
                set_cwd(slot, false, &label[..n]);
            }
            Ok(_) => fs_err("cd", path, E_INVAL),
            Err(e) => fs_err("cd", path, e),
        };
    }
    let mut hi = HandleInfo::default();
    let (from, _) = resolve(path);
    handle_info(from, &mut hi);
    let rw = hi.rights & R_FS_WRITE != 0;
    match open(path, rw, 0) {
        Ok((h, st)) if st.args[0] == abi::fs::KIND_DIR as u64 => {
            // The new path: absolute, or the current one plus this.
            let mut buf = [0u8; 128];
            let mut w = Buf { b: &mut buf, n: 0 };
            let rel = path.trim_matches('/');
            let _ = if path.starts_with('/') {
                core::fmt::Write::write_fmt(&mut w, format_args!("/{}", rel))
            } else {
                core::fmt::Write::write_fmt(&mut w, format_args!("{}/{}", cwd_path(), rel))
            };
            let n = w.n;
            set_cwd(h, true, &buf[..n]);
        }
        Ok((h, _)) => {
            handle_close(h);
            fs_err("cd", path, E_INVAL);
        }
        Err(e) => fs_err("cd", path, e),
    }
}

fn pwd() {
    let p = cwd_path();
    println!("{} (handle {})", if p.is_empty() { "/" } else { p }, cwd());
}

/// A byte buffer to format into.
struct Buf<'a> {
    b: &'a mut [u8],
    n: usize,
}

impl core::fmt::Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let k = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&s.as_bytes()[..k]);
        self.n += k;
        Ok(())
    }
}

fn fs_cmd(mut parts: core::str::SplitWhitespace) {
    let mut sub = parts.next();
    let (root, name) = if sub == Some("disk") {
        sub = parts.next();
        (handle("diskfs"), "fs disk")
    } else {
        (handle("fs"), "fs")
    };
    match sub {
        None => {
            for i in 0.. {
                match fs_call(root, FS_INFO, i, b"") {
                    Ok(m) => println!("{}", core::str::from_utf8(m.bytes()).unwrap_or("?")),
                    Err(E_NOENT) => break,
                    Err(e) => {
                        println!("{}: {}", name, err_name(e));
                        break;
                    }
                }
            }
        }
        Some("compact") => match fs_call(root, FS_COMPACT, 0, b"") {
            Ok(m) => println!("{} compact: cleaned {} segments; {} of {} free", name, m.args[0], m.args[1], m.args[2]),
            Err(e) => println!("{} compact: {}", name, err_name(e)),
        },
        Some("crash") => {
            let r = fs_call(root, FS_CRASH, 0, b"");
            println!("{} crash: {}", name, err_name(r.err().unwrap_or(0)));
        }
        Some("churn") => {
            let (Some(path), Some(n)) = (parts.next(), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} churn <file> <times>", name);
                return;
            };
            let (h, _) = match open(path, true, FS_CREATE) {
                Ok(x) => x,
                Err(e) => return fs_err("fs churn", path, e),
            };
            // Each pass writes a full message at offset 0: a chunk of two
            // blocks a time, the last one's dead, so checkpoints free the
            // segments the log leaves behind.
            let t0 = now_ns();
            let mut line = [b'.'; MSG_DATA];
            for i in 0..n {
                let mut w = Buf { b: &mut line, n: 0 };
                let _ = core::fmt::Write::write_fmt(&mut w, format_args!("pass {:>8} of {:>8}", i + 1, n));
                if let Err(e) = fs_call(h, FS_WRITE, 0, &line) {
                    println!("fs churn: pass {}: {}", i + 1, err_name(e));
                    break;
                }
            }
            handle_close(h);
            println!("fs churn: {} writes in {} ms", n, ms_since(t0));
        }
        Some("fill") => {
            let (Some(path), Some(kib)) = (parts.next(), parts.next().and_then(|s| s.parse::<u64>().ok())) else {
                println!("usage: {} fill <file> <KiB>", name);
                return;
            };
            fill(path, kib * 1024);
        }
        Some(other) => println!("{}: unknown subcommand '{}' (compact, crash, churn, fill)", name, other),
    }
}

/// The byte at `at` of what `fs fill` writes: different in every block.
fn fill_byte(at: u64) -> u8 {
    (at ^ at >> 12 ^ at >> 20) as u8 | 1
}

/// Pages in the buffer big reads and writes go through.
const BULK_PAGES: u64 = 64;
const BULK: u64 = BULK_PAGES * 4096;

/// The buffer for READ_MEM and WRITE_MEM: a memory object, mapped, for
/// one command (so the shared-memory quota stays mine to show).
struct Bulk {
    h: u64,
    va: u64,
}

impl Bulk {
    fn new() -> Result<Bulk, u64> {
        let h = mem_create(BULK_PAGES);
        if is_err(h) {
            return Err(h);
        }
        let va = mem_map(h);
        if is_err(va) {
            handle_close(h);
            return Err(va);
        }
        Ok(Bulk { h, va })
    }

    fn buf(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.va as *mut u8, BULK as usize) }
    }

    /// READ_MEM or WRITE_MEM through `h`: `len` bytes at file offset
    /// `off`, at the start of the buffer; returns the bytes moved.
    fn call(&self, h: u64, label: u64, off: u64, len: u64) -> Result<u64, u64> {
        let mut m = Message::new(label);
        m.args = [off, len, 0, 0];
        m.handles[0] = self.h as u32;
        let r = call_timeout(h, &mut m, FS_MS);
        let r = if is_err(r) { r } else { m.label };
        if is_err(r) { Err(r) } else { Ok(m.args[0]) }
    }
}

impl Drop for Bulk {
    fn drop(&mut self) {
        mem_unmap(self.va);
        handle_close(self.h);
    }
}

/// `fs fill <file> <KiB>`: write a file of that size from scratch, 256
/// KiB a call, then read it all back and check it.
fn fill(path: &str, size: u64) {
    let mut bulk = match Bulk::new() {
        Ok(b) => b,
        Err(e) => return println!("fs fill: no buffer: {}", err_name(e)),
    };
    let (h, _) = match open(path, true, FS_CREATE | FS_TRUNC) {
        Ok(x) => x,
        Err(e) => return fs_err("fs fill", path, e),
    };
    let t0 = now_ns();
    let mut at = 0;
    let mut failed = false;
    while at < size && !failed {
        let n = (size - at).min(BULK);
        for (i, b) in bulk.buf()[..n as usize].iter_mut().enumerate() {
            *b = fill_byte(at + i as u64);
        }
        if let Err(e) = bulk.call(h, FS_WRITE_MEM, at, n) {
            println!("fs fill: {} at byte {}: {}", path, at, err_name(e));
            failed = true;
        }
        at += n;
    }
    let (wrote, t1) = (ms_since(t0), now_ns());
    let mut at = 0;
    while at < size && !failed {
        match bulk.call(h, FS_READ_MEM, at, BULK) {
            Err(e) => println!("fs fill: reading {} at byte {}: {}", path, at, err_name(e)),
            Ok(0) => println!("fs fill: {} ends at byte {}", path, at),
            Ok(n) => match bulk.buf()[..n as usize].iter().enumerate().position(|(i, &b)| b != fill_byte(at + i as u64)) {
                Some(i) => println!("fs fill: {} KiB written, but reading back differs at byte {}", size / 1024, at + i as u64),
                None => {
                    at += n;
                    continue;
                }
            },
        }
        failed = true;
    }
    if !failed {
        println!("fs fill: {} KiB written in {} ms, read back in {} ms: ok", size / 1024, wrote, ms_since(t1));
    }
    handle_close(h);
}

// ---------------------------------------------------------------------------
// Spawning programs: run, start, jobs, wait, kill, names
// ---------------------------------------------------------------------------

/// Largest program `run` loads: the most the kernel spawns.
const IMAGE_MAX: u64 = SPAWN_MAX_IMAGE;
const MAX_JOBS: usize = 16;

#[derive(Clone, Copy, PartialEq)]
enum Mode<'a> {
    Run,
    Start,
    /// A service: its name and protocol.
    Serve(&'a str, &'a str),
}

#[derive(Clone, Copy)]
struct Job {
    /// Task handle (0: free).
    h: u64,
    name: [u8; 16],
}

struct Jobs(core::cell::UnsafeCell<[Job; MAX_JOBS]>, core::cell::UnsafeCell<u64>);
unsafe impl Sync for Jobs {}
static JOBS: Jobs = Jobs(
    core::cell::UnsafeCell::new([Job { h: 0, name: [0; 16] }; MAX_JOBS]),
    core::cell::UnsafeCell::new(0),
);

fn jobs_table() -> &'static mut [Job; MAX_JOBS] {
    unsafe { &mut *JOBS.0.get() }
}

/// Memory to load programs into, allocated the first time.
fn image_buf() -> Option<&'static mut [u8]> {
    let va = unsafe { &mut *JOBS.1.get() };
    if *va == 0 {
        let r = mem_alloc(IMAGE_MAX.div_ceil(4096));
        if is_err(r) {
            println!("run: no memory to load programs into: {}", err_name(r));
            return None;
        }
        *va = r;
    }
    Some(unsafe { core::slice::from_raw_parts_mut(*va as *mut u8, IMAGE_MAX as usize) })
}

/// A leading `-r` (spawn it restartable), and the rest.
fn restart_flag(rest: &str) -> (bool, &str) {
    match rest.strip_prefix("-r") {
        Some(r) if r.is_empty() || r.starts_with(' ') => (true, r.trim_start()),
        _ => (false, rest),
    }
}

/// `run`/`start [-r] [+h...] <prog> [args]`: read the program
/// (`/bin/<prog>.kx`, or a path with a `/`), spawn it with a copy of my
/// output as `console` (so `run x | upper` and `run x > f` work), the name
/// server without the right to register as `names`, and each handle `+h`
/// names (my slot h) as `arg1`, `arg2`, ..., and wait for it to end or keep
/// it as a job. `serve` also gives it
/// an endpoint of its own (`self`) and registers a client handle to it. With `-r`
/// the kernel restarts it when it crashes (`SPAWN_RESTART`).
fn spawn_cmd(mut rest: &str, mode: Mode, restart: bool) {
    let wait = mode == Mode::Run;
    let cmd = match mode {
        Mode::Run => "run",
        Mode::Start => "start",
        Mode::Serve(..) => "serve",
    };
    let mut extra = [0u32; SPAWN_HANDLES - 3];
    let mut n_extra = 0;
    while let Some(r) = rest.strip_prefix('+') {
        let (slot, more) = r.split_once(' ').unwrap_or((r, ""));
        let Some(h) = slot_arg(slot).map(|h| h as u32) else {
            println!("{}: +{}: not a handle slot or name", cmd, slot);
            return;
        };
        if n_extra == extra.len() {
            println!("{}: at most {} handles", cmd, extra.len());
            return;
        }
        extra[n_extra] = h;
        n_extra += 1;
        rest = more.trim_start();
    }
    let (prog, args) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b.trim()));
    if prog.is_empty() {
        println!("usage: {} [-r] [+h...] <program> [args]", cmd);
        return;
    }
    let slot = jobs_table().iter().position(|j| j.h == 0);
    if !wait && slot.is_none() {
        println!("start: no room for another job (kill or wait for one)");
        return;
    }
    let Some(buf) = image_buf() else { return };
    let mut path = PathBuf::new();
    let (dir, file, name) = if prog.contains('/') {
        let (dir, file) = resolve(prog);
        let name = file.rsplit('/').next().unwrap_or(file);
        (dir, file, name.strip_suffix(".kx").unwrap_or(name))
    } else {
        path.push("bin/");
        path.push(prog);
        path.push(".kx");
        (handle("fs"), path.as_str(), prog)
    };
    let len = match files::read(dir, file, buf) {
        Ok(n) => n,
        Err(e) => return println!("{}: {}: {}", cmd, prog, err_name(e)),
    };
    let (svc, mut ep, mut client) = (if let Mode::Serve(n, _) = mode { n } else { name }, 0, 0);
    if let Mode::Serve(sname, proto) = mode {
        let Some(p) = protocol_index(proto) else {
            println!("serve: no protocol '{}'", proto);
            return;
        };
        ep = ep_create(p);
        if is_err(ep) {
            return println!("serve: {}", err_name(ep));
        }
        client = handle_mint(ep, R_CLIENT, BADGE_GLAZE);
        if is_err(client) {
            handle_close(ep);
            return println!("serve: {}", err_name(client));
        }
        if !valid_service_name(sname.as_bytes()) {
            handle_close(ep);
            handle_close(client);
            return println!("serve: '{}' is not a valid name", sname);
        }
    }
    let mut a = spawn_args(&buf[..len], svc, args.as_bytes());
    if restart {
        a.flags |= SPAWN_RESTART;
    }
    let out = output_copy();
    let names = handle_dup(handle("names"), R_CALL | R_GRANT);
    let given = [(ep, "self"), (if is_err(out) { 0 } else { out }, "console"), (if is_err(names) { 0 } else { names }, "names")];
    for (i, (h, name)) in given.into_iter().enumerate() {
        a.handles[i] = h as u32;
        a.names[i] = handle_name(name);
    }
    for (i, &h) in extra[..n_extra].iter().enumerate() {
        // `arg1`, `arg2`, ...
        let mut name = *b"arg\0\0\0\0\0";
        let n = i + 1;
        if n >= 10 {
            name[3] = b'0' + (n / 10) as u8;
            name[4] = b'0' + (n % 10) as u8;
        } else {
            name[3] = b'0' + n as u8;
        }
        a.handles[3 + i] = h;
        a.names[3 + i] = u64::from_le_bytes(name);
    }
    let h = spawn(&a);
    for c in [out, names] {
        if !is_err(c) {
            handle_close(c); // the child has its own copies
        }
    }
    if is_err(h) {
        println!("{}: {}: {}", cmd, prog, err_name(h));
        if ep != 0 {
            handle_close(ep); // still mine: the spawn changed nothing
            handle_close(client);
        }
        return;
    }
    if client != 0 {
        let mut m = Message::new(NAMES_REGISTER);
        m.set_bytes(svc.as_bytes());
        m.handles[0] = client as u32;
        let r = call(handle("names"), &mut m);
        let r = if is_err(r) { r } else { m.label };
        handle_close(client); // the name server has its own copy
        if is_err(r) {
            println!("serve: registering '{}': {}", svc, err_name(r));
        }
    }
    let mut hi = HandleInfo::default();
    handle_info(h, &mut hi);
    if wait {
        let status = task_wait(h, TIMEOUT_NEVER);
        handle_close(h);
        report_end(cmd, name, hi.object, status);
        return;
    }
    let j = slot.unwrap();
    let mut job = Job { h, name: [0; 16] };
    let n = svc.len().min(15);
    job.name[..n].copy_from_slice(&svc.as_bytes()[..n]);
    jobs_table()[j] = job;
    println!("{}: job {}: task {} '{}'", cmd, j + 1, hi.object, svc);
}

fn report_end(cmd: &str, name: &str, tid: u64, status: u64) {
    match status {
        EXIT_FAULT => println!("{}: task {} '{}' was killed by a fault", cmd, tid, name),
        EXIT_KILLED => println!("{}: task {} '{}' was killed", cmd, tid, name),
        s if is_err(s) => println!("{}: task {} '{}': {}", cmd, tid, name, err_name(s)),
        s => println!("{}: task {} '{}' exited with {}", cmd, tid, name, s),
    }
}

fn job(j: u64) -> Option<(usize, Job)> {
    let i = (j as usize).checked_sub(1)?;
    let job = *jobs_table().get(i)?;
    if job.h == 0 {
        println!("no job {}", j);
        return None;
    }
    Some((i, job))
}

fn jobs() {
    let mut any = false;
    for (i, job) in jobs_table().iter().enumerate().filter(|(_, j)| j.h != 0) {
        let mut hi = HandleInfo::default();
        handle_info(job.h, &mut hi);
        let state = if hi.dead == 0 {
            "running"
        } else {
            match hi.exit {
                EXIT_FAULT => "killed by a fault",
                EXIT_KILLED => "killed",
                _ => "exited",
            }
        };
        print!(" {}  task {:>2}  {:<12} {}", i + 1, hi.object, name_str(&job.name), state);
        if hi.dead != 0 && hi.exit < 256 {
            print!(" with {}", hi.exit);
        }
        println!();
        any = true;
    }
    if !any {
        println!("no jobs (start <program> makes one)");
    }
}

/// Wait for job `j` (up to `ms`); once it has ended, it is no longer a job.
fn wait_job(j: u64, ms: u64) {
    wait_job_as("wait", j, ms)
}

fn wait_job_as(cmd: &str, j: u64, ms: u64) {
    let Some((i, job)) = job(j) else { return };
    let mut hi = HandleInfo::default();
    handle_info(job.h, &mut hi);
    let status = task_wait(job.h, ms);
    if status == E_TIMEOUT {
        println!("wait: job {} is still running", j);
        return;
    }
    handle_close(job.h);
    jobs_table()[i].h = 0;
    report_end(cmd, name_str(&job.name), hi.object, status);
}

fn kill_job(j: u64) {
    let Some((_, job)) = job(j) else { return };
    let r = task_kill(job.h);
    if is_err(r) {
        println!("kill: {}", err_name(r));
        return;
    }
    wait_job_as("kill", j, TIMEOUT_NEVER);
}

/// Look `name` up in the name server: a handle to it, and its protocol.
fn lookup(name: &str) -> Result<(u64, u64), u64> {
    let mut m = Message::new(NAMES_LOOKUP);
    m.set_bytes(name.as_bytes());
    let r = call(handle("names"), &mut m);
    let r = if is_err(r) { r } else { m.label };
    if is_err(r) {
        return Err(r);
    }
    Ok((m.handles[0] as u64, m.args[0].min(PROTOCOLS.len() as u64 - 1)))
}

fn names() {
    let mut i = 0;
    loop {
        let mut m = Message::new(NAMES_LIST);
        m.args[0] = i;
        let r = call(handle("names"), &mut m);
        let r = if is_err(r) { r } else { m.label };
        if r == E_NOENT {
            break;
        }
        if is_err(r) {
            println!("names: {}", err_name(r));
            return;
        }
        let proto = PROTOCOLS.get(m.args[1] as usize).map_or("?", |p| p.name);
        println!(" {:<16} {}", core::str::from_utf8(m.bytes()).unwrap_or("?"), proto);
        i += 1;
    }
    if i == 0 {
        println!("names: nothing is registered");
    }
}

/// A short path, built without an allocator.
struct PathBuf {
    buf: [u8; 64],
    len: usize,
}

impl PathBuf {
    fn new() -> Self {
        PathBuf { buf: [0; 64], len: 0 }
    }
    fn push(&mut self, s: &str) {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// `shm maps`: map object `h` (mapped at `va` already, `pages` long) until
/// the kernel refuses. Every mapping must show the same pages, and none may
/// come within `MEM_GUARD` of another (or of `va`).
fn shm_maps(h: u64, va: u64, pages: u64) {
    let mut vas = [0u64; MEM_MAPS];
    let mut n = 0;
    let why = loop {
        if n == vas.len() {
            break 0;
        }
        let r = mem_map(h);
        if is_err(r) {
            break r;
        }
        vas[n] = r;
        n += 1;
    };
    let len = pages * 4096 + MEM_GUARD;
    let mut problems = 0;
    for (i, &a) in vas[..n].iter().enumerate() {
        let near = |b: u64| a < b + len && b < a + len;
        if near(va) || vas[..i].iter().any(|&b| near(b)) {
            println!("shm maps: the mapping at {:#x} is too close to another", a);
            problems += 1;
        }
        // Write through this one, read through the first.
        unsafe { (a as *mut u64).add(1).write_volatile(0x5EED_0000 + i as u64) };
        if unsafe { (va as *const u64).add(1).read_volatile() } != 0x5EED_0000 + i as u64 {
            println!("shm maps: the mapping at {:#x} isn't the same pages", a);
            problems += 1;
        }
    }
    unsafe { (va as *mut u64).add(1).write_volatile(mem_pattern(pages, 1)) };
    let unmapped = vas[..n].iter().filter(|&&a| mem_unmap(a) == 0).count();
    println!(
        "shm maps: {} more, then {}; {} problems; unmapped {}; the highest ended at {:#x}",
        n, err_name(why), problems, unmapped, vas[..n].iter().max().map_or(0, |a| a + pages * 4096)
    );
}

/// The memory object `shm new` made: its handle, address and size.
struct Shm(core::cell::UnsafeCell<(u64, u64, u64)>);
unsafe impl Sync for Shm {}
static SHM: Shm = Shm(core::cell::UnsafeCell::new((0, 0, 0)));

/// `shm new <pages>`: make a memory object, map it and fill it with the
/// pattern `hello shm` checks. `shm show`: the second word of each page
/// (where `hello shm write` leaves a mark). `shm free`: unmap and close it.
/// `shm churn <n>`: make, map, write, unmap and close n objects, and check
/// nothing is left behind.
/// `shm maps`: map the object again until refused, and check the mappings.
/// `shm revoke`: take it back from everyone else.
fn shm_cmd(mut parts: core::str::SplitWhitespace) {
    let m = unsafe { &mut *SHM.0.get() };
    match parts.next() {
        Some("new") => {
            let pages = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            if m.0 != 0 {
                return println!("shm: already have one (shm free first)");
            }
            let h = mem_create(pages);
            if is_err(h) {
                return println!("shm new: {}", err_name(h));
            }
            let va = mem_map(h);
            if is_err(va) {
                handle_close(h);
                return println!("shm new: map: {}", err_name(va));
            }
            let p = va as *mut u64;
            for i in 0..pages * 512 {
                unsafe { p.add(i as usize).write_volatile(mem_pattern(pages, i)) };
            }
            *m = (h, va, pages);
            println!("shm: {} pages in slot {}, mapped at {:#x}", pages, h, va);
        }
        Some("show") if m.0 != 0 => {
            print!("shm:");
            for n in 0..m.2 as usize {
                print!(" {:#x}", unsafe { (m.1 as *const u64).add(n * 512 + 1).read_volatile() });
            }
            println!();
        }
        Some("free") if m.0 != 0 => {
            let u = mem_unmap(m.1);
            let c = handle_close(m.0);
            *m = (0, 0, 0);
            println!("shm free: unmap {}, close {}", err_name(u), err_name(c));
        }
        Some("churn") => {
            let n: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(100);
            let mut before = SysInfo::default();
            sysinfo(&mut before);
            for i in 0..n {
                let pages = 1 + i % 256;
                let h = mem_create(pages);
                if is_err(h) {
                    return println!("shm churn: round {}: {}", i, err_name(h));
                }
                let va = mem_map(h);
                if is_err(va) {
                    handle_close(h);
                    return println!("shm churn: round {}: map: {}", i, err_name(va));
                }
                let p = va as *mut u64;
                let last = pages * 512 - 1;
                unsafe {
                    if p.read_volatile() != 0 || p.add(last as usize).read_volatile() != 0 {
                        println!("shm churn: round {}: a new object was not zeroed", i);
                    }
                    p.write_volatile(i);
                    p.add(last as usize).write_volatile(i);
                }
                // Close first: the mapping keeps the object alive.
                handle_close(h);
                if unsafe { p.read_volatile() } != i {
                    println!("shm churn: round {}: the object went with its handle", i);
                }
                mem_unmap(va);
            }
            let mut after = SysInfo::default();
            sysinfo(&mut after);
            println!(
                "shm churn: {} objects; free frames {} -> {}, objects {} -> {}",
                n, before.free_frames, after.free_frames, before.mem_objects, after.mem_objects
            );
        }
        Some("maps") if m.0 != 0 => shm_maps(m.0, m.1, m.2),
        Some("revoke") if m.0 != 0 => {
            let r = mem_revoke(m.0);
            if is_err(r) {
                println!("shm revoke: {}", err_name(r));
            } else {
                println!("shm revoke: took back {} mapping{}", r, if r == 1 { "" } else { "s" });
            }
        }
        _ => println!("usage: shm new <pages> | show | free | churn <n> | maps | revoke"),
    }
}
