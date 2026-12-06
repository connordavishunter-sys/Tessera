//! glaze, the kiln shell (task 3). An ordinary unprivileged task: it can only reach the
//! hardware by sending messages to the console server.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

const PROMPT: &str = "\x1b[1;32mkiln\x1b[0m> ";

fn main() {
    let mut me = TaskInfo::default();
    task_info(TID_GLAZE, &mut me);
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
        let mut echo = console::Writer::new();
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
                    print!("{}", PROMPT);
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
        "ps" => ps(),
        "stats" | "uptime" | "mem" => stats(),
        "ping" => ping(parts.next().and_then(|s| s.parse().ok()).unwrap_or(10_000)),
        "crash" => crash(parts.next().unwrap_or("kernel")),
        "exit" => {
            println!("bye (the kernel will restart me)");
            exit();
        }
        "reboot" => console::reboot(),
        "poweroff" | "halt" => {
            console::poweroff();
            println!("poweroff failed");
        }
        _ => println!("{}: command not found (try 'help')", cmd),
    }
}

fn help() {
    println!("Commands:");
    println!("  help            this text");
    println!("  echo <text>     print text");
    println!("  clear           clear the screen (also ^L)");
    println!("  ps              list tasks");
    println!("  stats           uptime, memory and IPC counters");
    println!("  ping [n]        time n IPC round trips to the ping server");
    println!("  crash [what]    fault on purpose; the kernel kills and restarts glaze:");
    println!("                    kernel  read kernel memory (default)");
    println!("                    nx      run code on the stack (NX)");
    println!("                    wx      write to my own code (read-only text)");
    println!("  exit            exit glaze (it gets restarted)");
    println!("  reboot          reset the machine");
    println!("  poweroff        power off (QEMU)");
}

fn ps() {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    println!("\x1b[1m TID  NAME        STATE           CPU%  PAGES  RESTARTS\x1b[0m");
    for tid in 0..si.max_tasks {
        let mut t = TaskInfo::default();
        if task_info(tid, &mut t) != 0 || t.state == TASK_FREE {
            continue;
        }
        let len = t.name.iter().position(|&c| c == 0).unwrap_or(16);
        let name = core::str::from_utf8(&t.name[..len]).unwrap_or("?");
        let pct = t.cpu_ticks * 1000 / si.ticks.max(1);
        println!(
            " {:>3}  {:<10}  {:<14} {:>3}.{}  {:>5}  {:>8}",
            tid,
            name,
            task_state_name(t.state),
            pct / 10,
            pct % 10,
            t.user_pages,
            t.restarts
        );
    }
}

fn stats() {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let cs = si.ticks * 100 / si.hz;
    println!("uptime        {}.{:02} s ({} ticks at {} Hz)", cs / 100, cs % 100, si.ticks, si.hz);
    println!(
        "memory        {} KiB free of {} KiB ({} MiB)",
        si.free_frames * 4,
        si.total_frames * 4,
        si.total_frames / 256
    );
    println!("ctx switches  {}", si.ctx_switches);
    println!("ipc messages  {}", si.ipc_messages);
    println!("syscalls      {}", si.syscalls);
}

fn ping(n: u64) {
    let n = n.max(1);
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    let t0 = si.ticks;
    let c0 = rdtsc();
    let mut m = Message::new(0);
    for i in 0..n {
        m.label = i;
        let r = call(TID_PING, &mut m);
        if is_err(r) || m.label != i + 1 {
            println!("ping: bad reply at {} (err {:#x})", i, r);
            return;
        }
    }
    let cycles = rdtsc() - c0;
    sysinfo(&mut si);
    let ms = (si.ticks - t0) * 1000 / si.hz;
    println!(
        "{} round trips to task {} in ~{} ms: {} cycles per call+reply",
        n,
        TID_PING,
        ms,
        cycles / n
    );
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
        _ => println!("crash: unknown kind '{}' (kernel, nx or wx)", what),
    }
}
