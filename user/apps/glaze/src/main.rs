//! glaze, the kiln shell. An ordinary unprivileged task: it can only reach the
//! hardware by sending messages to the console server, through the handles
//! the kernel's boot manifest gives it (`handles` lists them).
#![no_std]
#![no_main]

mod cmds;
mod fs;
mod line;
mod pipeline;

use cmds::*;
use fs::*;
use line::*;
use pipeline::*;
use ulib::*;
use ulib::proto::fs::Stat;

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
        "ls" => match parts.next() {
            Some("-l") => ls(parts.next().unwrap_or(""), true),
            path => ls(path.unwrap_or(""), false),
        },
        "stat" => stat(parts.next().unwrap_or("")),
        "mkdir" => match parts.next() {
            Some(path) => mkdir(path),
            None => println!("usage: mkdir <path>"),
        },
        "rm" => match parts.next() {
            Some(path) => rm(path),
            None => println!("usage: rm <path>"),
        },
        "mv" => match (parts.next(), parts.next()) {
            (Some(from), Some(to)) => mv(from, to),
            _ => println!("usage: mv <path> <new path>"),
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
        // tpkg with the handles it needs: the network (and the entropy
        // driver, for a CPU without RDRAND), the root, and /disk.
        "tpkg" => {
            let rng = if handle("rng") != 0 { "+rng " } else { "" };
            let line = ulib::alloc::format!("+net {}+fs +diskfs tpkg {}", rng, cmdline["tpkg".len()..].trim());
            spawn_cmd(&line, Mode::Run, Opts { flags: 0, mem_pages: 0 });
        }
        "perms" => perms(parts),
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
                    Err(e) => println!("names: '{}': {}", name, e.name()),
                },
                None => println!("usage: names get <name>"),
            },
            Some("crash") => println!("names crash: {}", proto::outcome(&proto::names::crash(handle("names")))),
            _ => names(),
        },
        "stats" | "uptime" | "mem" => stats(),
        "ping" => ping(parts.next().and_then(|s| s.parse().ok()).unwrap_or(10_000)),
        "crash" => crash(parts.next().unwrap_or("kernel")),
        "pci" => pci(parts),
        "edu" => edu(parts.next()),
        "rng" => rng(parts.next()),
        "net" => net(parts),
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
        "events" => events(parts),
        "frames" => frames(parts),
        "input" => input(parts),
        "display" => display(parts),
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
    println!("  ls [-l] [path]  list a directory (paths without / start at the current one); -l: when each changed");
    println!("  cat <path>      print a file");
    println!("  stat <path>     a file's or directory's kind, size, inode number and when it changed");
    println!("  mkdir <path>    make a directory");
    println!("  rm <path>       remove a file or an empty directory");
    println!("  mv <path> <to>  rename or move a file or directory on its volume (a file at <to> is replaced)");
    println!("  cp <file> <to>  copy a file (between volumes too: cp /bin/hello.kx /disk/hello.kx)");
    println!("  cd [path]       change directory: a handle to it; there is no .., so cd / goes back");
    println!("  cd +<h>         use a directory handle I hold (say a read-only copy made with dup)");
    println!("  pwd             the current directory");
    println!("  fs [disk] [compact|crash|churn <file> <n>|fill <file> <KiB>]  the volume's report;");
    println!("                  clean its log; crash the fs server (it mounts again); overwrite a file");
    println!("                  n times; write a file of that size and read it back;");
    println!("                  with disk, the disk's volume (/disk), which survives a reboot");
    println!("  ps              list tasks (PAGES mapped; MEM counted against LIMIT, in pages;");
    println!("                  PRIV: d driver, p PCI, a ACPI, s may spawn)");
    println!("  run [-r] [-s] [-m MiB] [+h...] <prog> [args]  spawn /bin/<prog>.kx (or a path) and wait");
    println!("                  for it to end; it gets my output and the name server, and my handle h");
    println!("                  for each +h (+%j: job j's task handle); with -r the kernel restarts");
    println!("                  it if it crashes (all three);");
    println!("                  with -s it may spawn tasks too (the shell, which starts apps);");
    println!("                  -m: at most this much memory (the default: kiln.kconfig's)");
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
    println!("  frames <n> [hz] [late_ms]  a frame tick (60 Hz): missed and late ticks, wake latency");
    println!("  events new|wait <ms> [period]|late <ms> <period>|free  one endpoint receiving timer ticks, notifications and calls");
    println!("  display [on|off|crash]  the display server: take the screen (F12 gives it back)");
    println!("  input [watch <ms>]  the input server's counts; or print every key and pointer event for a while");
    println!("  handles         list my handles: name, kind, badge, endpoint, protocol state, rights");
    println!("  call <h> <label> [ms]  call through handle h with any label (name or number)");
    println!("  send <h> <label>       the same as a one-way send");
    println!("                         (both also take =n for args[0], +h to pass a handle, and text)");
    println!("  dup <h> <rights>       copy a client, memory or task handle with fewer rights");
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
    println!("  net [resolve <name> | connect <host> <port> | crash]  the network: the card, the");
    println!("                  address DHCP gave, DNS; a name's addresses; reach a TCP port");
    println!("  tpkg install <package> | upgrade [<package>] | remove [--keep-data] <package> | list  packages, on /disk (server/FORMAT.md)");
    println!("  perms [<package> [revoke <permission>|all]]  what installed apps were allowed; take it back");
    println!("  fetch [--ca <file>] [-o <file>] <url>  get a web page (tpkg install fetch, then run +net fetch <url>)");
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
