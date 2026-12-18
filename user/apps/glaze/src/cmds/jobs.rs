//! Spawning programs: `run`, `start`, `serve`, `jobs`, `wait`, `kill`.

use crate::*;

/// Largest program `run` loads: the most the kernel spawns.
pub(crate) const IMAGE_MAX: u64 = SPAWN_MAX_IMAGE;
pub(crate) const MAX_JOBS: usize = 16;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mode<'a> {
    Run,
    Start,
    /// A service: its name and protocol.
    Serve(&'a str, &'a str),
}

#[derive(Clone, Copy)]
pub(crate) struct Job {
    /// Task handle (0: free).
    h: u64,
    name: [u8; 16],
}

pub(crate) struct Jobs(core::cell::UnsafeCell<[Job; MAX_JOBS]>, core::cell::UnsafeCell<u64>);
unsafe impl Sync for Jobs {}
pub(crate) static JOBS: Jobs = Jobs(
    core::cell::UnsafeCell::new([Job { h: 0, name: [0; 16] }; MAX_JOBS]),
    core::cell::UnsafeCell::new(0),
);

pub(crate) fn jobs_table() -> &'static mut [Job; MAX_JOBS] {
    unsafe { &mut *JOBS.0.get() }
}

/// Memory to load programs into, allocated the first time.
pub(crate) fn image_buf() -> Option<&'static mut [u8]> {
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

/// How to spawn: `SPAWN_*` flags, and the memory limit in pages (0: the
/// kernel's default).
#[derive(Clone, Copy, Default)]
pub(crate) struct Opts {
    pub flags: u64,
    pub mem_pages: u64,
}

/// The options before the rest: `-r` (`SPAWN_RESTART`), `-s`
/// (`SPAWN_MAY_SPAWN`) and `-m <MiB>` (its memory limit), each on its
/// own, in any order.
pub(crate) fn restart_flag(mut rest: &str) -> (Opts, &str) {
    let mut o = Opts::default();
    loop {
        let (word, after) = rest.split_once(' ').unwrap_or((rest, ""));
        match word {
            "-r" => o.flags |= SPAWN_RESTART,
            "-s" => o.flags |= SPAWN_MAY_SPAWN,
            "-m" => {
                let (n, more) = after.trim_start().split_once(' ').unwrap_or((after.trim_start(), ""));
                match n.parse::<u64>() {
                    Ok(mib) if mib > 0 => o.mem_pages = mib << 8,
                    _ => return (o, rest),
                }
                rest = more.trim_start();
                continue;
            }
            _ => return (o, rest),
        }
        rest = after.trim_start();
    }
}

/// `run`/`start [-r] [-s] [+h...] <prog> [args]`: read the program
/// (`/bin/<prog>.kx`, or a path with a `/`), spawn it with a copy of my
/// output as `console` (so `run x | upper` and `run x > f` work), the name
/// server without the right to register as `names`, and each handle `+h`
/// names (my slot h) as `arg1`, `arg2`, ..., and wait for it to end or keep
/// it as a job. `serve` also gives it
/// an endpoint of its own (`self`) and registers a client handle to it. With `-r`
/// the kernel restarts it when it crashes (`SPAWN_RESTART`); with `-s` it
/// may spawn tasks itself (`SPAWN_MAY_SPAWN`: the shell starts apps).
pub(crate) fn spawn_cmd(mut rest: &str, mode: Mode, opts: Opts) {
    let wait = mode == Mode::Run;
    let cmd = match mode {
        Mode::Run => "run",
        Mode::Start => "start",
        Mode::Serve(..) => "serve",
    };
    let mut extra = [0u32; SPAWN_HANDLES - 3];
    // What each `+h` was called, to tell which permissions were given.
    let mut extra_names = [""; SPAWN_HANDLES - 3];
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
        extra_names[n_extra] = slot;
        n_extra += 1;
        rest = more.trim_start();
    }
    let (prog, args) = rest.split_once(' ').map_or((rest, ""), |(a, b)| (a, b.trim()));
    if prog.is_empty() {
        println!("usage: {} [-r] [-s] [-m <MiB>] [+h...] <program> [args]", cmd);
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
        // /disk/bin first (installed packages, and programs put there to
        // take a ramdisk one's place), as init does; then the ramdisk's.
        let disk = handle("diskfs");
        let on_disk = disk != 0
            && match proto::fs::open(disk, path.as_str()) {
                Ok((h, _)) => {
                    handle_close(h);
                    true
                }
                Err(_) => false,
            };
        (if on_disk { disk } else { handle("fs") }, path.as_str(), prog)
    };
    let len = match files::read(dir, file, buf) {
        Ok(n) => n,
        Err(e) => return println!("{}: {}: {}", cmd, prog, err_name(e)),
    };
    // What it asks for and wasn't given: with the screen on, ask the user
    // (a popup, `permask`), and give what it asks for if they allow it;
    // otherwise only say so, and start it anyway.
    let mut approved = Approved::default();
    let missing = missing_requests(&buf[..len], &extra_names[..n_extra], opts.flags);
    if !missing.is_empty() && display_on() {
        if !ask_user(name, dir, file) {
            return println!("{}: {} not started: you didn't allow what it asks for ({})", cmd, name, missing.join(", "));
        }
        approved = approve(&buf[..len], &extra_names[..n_extra]);
    } else {
        note_requests(cmd, name, &buf[..len], &extra_names[..n_extra], opts.flags);
    }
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
        if !proto::names::valid_service_name(sname.as_bytes()) {
            handle_close(ep);
            handle_close(client);
            return println!("serve: '{}' is not a valid name", sname);
        }
    }
    let mut a = spawn_args(&buf[..len], svc, args.as_bytes());
    a.flags |= opts.flags;
    a.mem_pages = opts.mem_pages;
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
    a.flags |= approved.flags;
    for (i, &(h, name)) in approved.handles.iter().enumerate() {
        a.handles[3 + n_extra + i] = h as u32;
        a.names[3 + n_extra + i] = handle_name(name);
    }
    let h = spawn(&a);
    for c in [out, names].into_iter().chain(approved.handles.iter().map(|x| x.0)) {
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
        let r = proto::names::register(handle("names"), svc, client);
        handle_close(client); // the name server has its own copy
        if let Err(e) = r {
            println!("serve: registering '{}': {}", svc, e.name());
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

/// Whether permission `name` (`kx::PERMISSIONS`) was given: the handle the
/// permission means, as glaze names it (`docs/apps.md`), or for
/// start-programs the `-s` option.
fn permission_given(name: &str, given: &[&str], flags: u64) -> bool {
    let has = |n: &str| given.contains(&n);
    match name {
        "network" => has("net"),
        "documents" | "disk" => has("diskfs"),
        "power" => has("acpi"),
        "start-programs" => flags & SPAWN_MAY_SPAWN != 0,
        _ => true, // clock and random are only listed
    }
}

/// The permissions (names) the user is asked about that `image` asks for
/// and wasn't given.
fn missing_requests(image: &[u8], given: &[&str], flags: u64) -> ulib::alloc::vec::Vec<&'static str> {
    let Ok(k) = kx::validate(image) else { return ulib::alloc::vec::Vec::new() };
    k.requests().map(|r| r.permission()).filter(|p| p.asked && !permission_given(p.name, given, flags)).map(|p| p.name).collect()
}

/// Whether the display server has the screen: a popup would be seen.
fn display_on() -> bool {
    let h = handle("display");
    h != 0 && proto::display::info(h).is_ok_and(|i| i.on)
}

/// How long the popup waits for an answer.
const ASK_MS: u64 = 120_000;

/// Show `permask` for the program `file` (in `dir`) and wait: whether the
/// user allowed what it asks for. No answer in time, or the popup failing,
/// is no.
fn ask_user(name: &str, dir: u64, file: &str) -> bool {
    use ulib::alloc::vec::Vec;
    let mut image: Vec<u8> = Vec::new();
    image.resize(IMAGE_MAX as usize / 4, 0); // permask is about 600 KiB
    let n = match files::read(handle("fs"), "bin/permask.kx", &mut image) {
        Ok(n) => n,
        Err(e) => {
            println!("run: the permission popup: {}", err_name(e));
            return false;
        }
    };
    let dup = |h: u64, rights: u64| if h == 0 { 0 } else { handle_dup(h, rights) };
    let out = output_copy();
    let ro = R_CLIENT & !proto::fs::R_WRITE;
    let mine = [
        (if is_err(out) { 0 } else { out }, "console"),
        (dup(handle("display"), R_CLIENT | proto::display::R_SHOW), "display"),
        (dup(handle("fs"), ro), "root"),
        (dup(dir, ro), "src"),
    ];
    let mut args = ulib::alloc::string::String::new();
    args.push_str(file);
    args.push(' ');
    args.push_str(name);
    let mut a = spawn_args(&image[..n], "permask", args.as_bytes());
    for (i, &(h, hname)) in mine.iter().enumerate() {
        a.handles[1 + i] = if is_err(h) { 0 } else { h as u32 };
        a.names[1 + i] = handle_name(hname);
    }
    let t = spawn(&a);
    for &(h, _) in &mine {
        if h != 0 && !is_err(h) {
            handle_close(h);
        }
    }
    if is_err(t) {
        println!("run: the permission popup: {}", err_name(t));
        return false;
    }
    println!("run: {} asks for more than it was given: see the popup", name);
    let status = task_wait(t, ASK_MS);
    if status == E_TIMEOUT {
        task_kill(t);
        println!("run: nobody answered the popup");
    }
    handle_close(t);
    status == 1
}

/// The handles and flags an allowed program gets, closed after the spawn.
#[derive(Default)]
struct Approved {
    handles: ulib::alloc::vec::Vec<(u64, &'static str)>,
    flags: u64,
}

/// What an allowed program gets: a handle for each thing it asks for
/// that I hold and haven't been told to pass (`given`), as the shell does,
/// by name (`ulib::permission`), and the root as `root`.
fn approve(image: &[u8], given: &[&str]) -> Approved {
    let mut ok = Approved::default();
    let Ok(k) = kx::validate(image) else { return ok };
    let has = |n: &str| given.contains(&n);
    let mut add = |h: u64, name: &'static str| {
        if h != 0 && !is_err(h) {
            ok.handles.push((h, name));
        }
    };
    add(handle_dup(handle("fs"), R_CLIENT & !proto::fs::R_WRITE), "root");
    let disk = handle("diskfs");
    for r in k.requests() {
        match r.permission().name {
            "network" if !has("net") && handle("net") != 0 => add(handle_dup(handle("net"), R_CLIENT), "net"),
            "documents" if !has("diskfs") && disk != 0 => add(proto::fs::open_rw(disk, "home", proto::fs::CREATE | proto::fs::DIR).map_or(0, |(h, _)| h), "documents"),
            "disk" if !has("diskfs") && disk != 0 => add(handle_dup(disk, R_CLIENT), "disk"),
            "power" if !has("acpi") && handle("acpi") != 0 => add(handle_dup(handle("acpi"), R_CLIENT), "acpi"),
            "clock" if !has("time") && handle("time") != 0 => add(handle_dup(handle("time"), R_CLIENT & !proto::time::R_SET), "time"),
            "random" if !has("rng") && handle("rng") != 0 => add(handle_dup(handle("rng"), R_CLIENT), "rng"),
            "start-programs" => ok.flags |= SPAWN_MAY_SPAWN,
            _ => {}
        }
    }
    ok
}

/// Say which of the permissions a program asks for it was not given. It
/// starts anyway: you are the operator, and what it lacks it has no way to
/// reach, so this is only so a failure later has an explanation.
fn note_requests(cmd: &str, name: &str, image: &[u8], given: &[&str], flags: u64) {
    let Ok(k) = kx::validate(image) else { return }; // spawn says why
    for r in k.requests() {
        let p = r.permission();
        if p.asked && !permission_given(p.name, given, flags) {
            println!("{}: {} asks for {} (not given)", cmd, name, p.name);
        }
    }
}

pub(crate) fn report_end(cmd: &str, name: &str, tid: u64, status: u64) {
    match status {
        EXIT_FAULT => println!("{}: task {} '{}' was killed by a fault", cmd, tid, name),
        EXIT_KILLED => println!("{}: task {} '{}' was killed", cmd, tid, name),
        s if is_err(s) => println!("{}: task {} '{}': {}", cmd, tid, name, err_name(s)),
        s => println!("{}: task {} '{}' exited with {}", cmd, tid, name, s),
    }
}

pub(crate) fn job(j: u64) -> Option<(usize, Job)> {
    let i = (j as usize).checked_sub(1)?;
    let job = *jobs_table().get(i)?;
    if job.h == 0 {
        println!("no job {}", j);
        return None;
    }
    Some((i, job))
}

/// Job `j`'s task handle, if there is such a job.
pub(crate) fn job_handle(j: u64) -> Option<u64> {
    let job = *jobs_table().get((j as usize).checked_sub(1)?)?;
    (job.h != 0).then_some(job.h)
}

pub(crate) fn jobs() {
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
pub(crate) fn wait_job(j: u64, ms: u64) {
    wait_job_as("wait", j, ms)
}

pub(crate) fn wait_job_as(cmd: &str, j: u64, ms: u64) {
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

pub(crate) fn kill_job(j: u64) {
    let Some((_, job)) = job(j) else { return };
    let r = task_kill(job.h);
    if is_err(r) {
        println!("kill: {}", err_name(r));
        return;
    }
    wait_job_as("kill", j, TIMEOUT_NEVER);
}

/// A short path, built without an allocator.
pub(crate) struct PathBuf {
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
