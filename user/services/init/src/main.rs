//! init: starts the services the initial ramdisk lists in `/etc/init`,
//! glaze (the shell) among them, with the handles the file gives each.
//!
//! Each entry names a service, the protocol it speaks (`-`: none), the
//! program (`<program>.kx`, in `/disk/bin` if the disk volume has it there,
//! else in the initial ramdisk's `/bin`), then options, then arguments:
//!
//! ```text
//! # name   protocol  program  options          arguments
//! ping     ping      ping     restart self=self
//! shout    pipe      filter                    upper
//! glaze    glaze     glaze    restart spawn console=@console ping=ping/send,call,grant,trace
//!          self=self ...
//! ```
//!
//! A line that starts with a space continues the entry above. The options:
//!
//! - `restart`: the kernel restarts it when it crashes (`SPAWN_RESTART`),
//!   keeping its endpoint, so calls the dead instance took are replayed.
//! - `spawn`: it may spawn tasks.
//! - `private`: don't register it with the name server.
//! - `mem=MiB`: how much memory it may have, instead of kiln.kconfig's
//!   `TASK_MEM_MIB` (`SpawnArgs::mem_pages`).
//! - `NAME=HANDLE` or `NAME=HANDLE/rights`: give it HANDLE, with only the
//!   rights named (comma separated, as glaze's `handles` shows them), as a
//!   handle called NAME (at most 8 bytes), which it finds it by
//!   (`handle_find`). HANDLE is `self` (the owner handle of its own
//!   endpoint), `@name` (one of the shell's handles init holds, named so by
//!   the boot manifest), or a service listed above: a new client handle to
//!   that service's endpoint, badged with this service's name. The handles
//!   fill its slots from 1 in the order given. A service given none gets
//!   its endpoint (`self`), init's console (`console`) and the name server
//!   without the right to register (`names`).
//!
//! The first word that is not an option starts the arguments: the rest of
//! that line. A service with an endpoint that isn't `private` is registered
//! with the name server under its name, so anyone can look it up. init
//! keeps its copy of each handle it registered, and WATCHes the name server:
//! when it restarts (losing every registration), init registers them again.
//!
//! If init is restarted, it skips the services that are still running (and
//! has nothing to register again for them).
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

const CONF_MAX: usize = 4096;
const ENTRIES: usize = 16;
const OPTIONS: usize = 32;

/// One service of `/etc/init`, and what init has made for it.
#[derive(Clone, Copy)]
struct Entry<'a> {
    name: &'a str,
    proto: &'a str,
    program: &'a str,
    opts: [&'a str; OPTIONS],
    nopts: usize,
    args: &'a str,
    /// The handles in init's table to give it (0: none), the rights each
    /// goes without, and which init made for it (to close once given).
    given: [u64; SPAWN_HANDLES],
    strip: [u16; SPAWN_HANDLES],
    names: [u64; SPAWN_HANDLES],
    made: [bool; SPAWN_HANDLES],
    /// Its endpoint (owner handle in init's table until the spawn moves
    /// it), once init is starting it.
    ep: u64,
    /// The client handle init registered with the name server (0: none),
    /// kept to register it again after the name server restarts.
    client: u64,
    started: bool,
}

impl<'a> Entry<'a> {
    const EMPTY: Entry<'static> = Entry {
        name: "",
        proto: "",
        program: "",
        opts: [""; OPTIONS],
        nopts: 0,
        args: "",
        given: [0; SPAWN_HANDLES],
        strip: [0; SPAWN_HANDLES],
        names: [0; SPAWN_HANDLES],
        made: [false; SPAWN_HANDLES],
        ep: 0,
        client: 0,
        started: false,
    };

    fn opts(&self) -> &[&'a str] {
        &self.opts[..self.nopts]
    }

    fn has(&self, flag: &str) -> bool {
        self.opts().contains(&flag)
    }

    /// Its `mem=MiB` option, in pages (0: none).
    fn mem_pages(&self) -> u64 {
        self.opts().iter().find_map(|o| o.strip_prefix("mem=")?.parse::<u64>().ok()).map_or(0, |mib| mib << 8)
    }

    /// Its `NAME=HANDLE[/rights]` options: (slot, name, handle, rights),
    /// slots numbered from 1 in order.
    fn slots(&self) -> impl Iterator<Item = (usize, &'a str, &'a str, Option<&'a str>)> + '_ {
        self.opts()
            .iter()
            .filter_map(|o| {
                let (n, h) = o.split_once('=').filter(|(n, _)| *n != "mem")?;
                let (h, rights) = h.split_once('/').map_or((h, None), |(h, r)| (h, Some(r)));
                Some((n, h, rights))
            })
            .enumerate()
            .map(|(i, (n, h, r))| (i + 1, n, h, r))
    }
}

fn is_option(w: &str) -> bool {
    matches!(w, "restart" | "spawn" | "private") || w.split_once('=').is_some_and(|(n, _)| valid_handle_name(n))
}

/// A handle name `/etc/init` can give: 1-8 bytes of lowercase letters,
/// digits, `-` and `_`.
fn valid_handle_name(n: &str) -> bool {
    (1..=HANDLE_NAME_MAX).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn main() {
    let pages = SPAWN_MAX_IMAGE.div_ceil(4096);
    let va = mem_alloc(pages);
    if is_err(va) {
        println!("init: no memory for programs ({})", err_name(va));
        idle();
    }
    let image = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, (pages * 4096) as usize) };
    let mut conf = [0u8; CONF_MAX];
    let len = match files::read(handle("fs"), "etc/init", &mut conf) {
        Ok(n) => n,
        Err(e) => {
            println!("init: can't read /etc/init: {}", err_name(e));
            idle();
        }
    };
    let text = core::str::from_utf8(&conf[..len]).unwrap_or("");
    let mut entries = [Entry::EMPTY; ENTRIES];
    let n = parse(text, &mut entries);
    let entries = &mut entries[..n];
    for i in 0..entries.len() {
        start(image, entries, i);
    }
    watch_names(entries);
}

/// Wait for the name server to die (`proto::names::watch`) and register
/// the services again once it is back, for good.
fn watch_names(entries: &[Entry]) -> ! {
    loop {
        match proto::names::watch(handle("names")) {
            Err(e) if e.code == E_DEAD => {}
            r => {
                // Not watching (no right, no room): nothing more to do.
                if let Err(e) = r {
                    println!("init: can't watch the name server: {}", e.name());
                }
                idle();
            }
        }
        for e in entries.iter().filter(|e| e.client != 0) {
            // Waits for the restart (the kernel holds calls to a task it
            // is restarting).
            match proto::names::register(handle("names"), e.name, e.client) {
                Ok(()) => println!("init: registered '{}' again", e.name),
                Err(err) => println!("init: registering '{}' again: {}", e.name, err.name()),
            }
        }
    }
}

/// Read `/etc/init` into `entries`; returns how many there are.
fn parse<'a>(text: &'a str, entries: &mut [Entry<'a>; ENTRIES]) -> usize {
    let mut n = 0;
    // Words of the entry being read go on as options until one isn't.
    let mut in_args = true;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut rest = line;
        if raw.starts_with([' ', '\t']) && n > 0 {
            if in_args {
                println!("init: /etc/init: '{}' continues an entry whose arguments have begun", line);
                continue;
            }
        } else {
            let mut words = line.split_whitespace();
            let (Some(name), Some(proto), Some(program)) = (words.next(), words.next(), words.next()) else {
                println!("init: /etc/init: can't read '{}'", line);
                in_args = true;
                continue;
            };
            if n == ENTRIES {
                println!("init: /etc/init: more than {} services; '{}' and on are left out", ENTRIES, name);
                break;
            }
            entries[n] = Entry { name, proto, program, ..Entry::EMPTY };
            n += 1;
            in_args = false;
            rest = words.next().map_or("", |w| offset(line, w));
        }
        let e = &mut entries[n - 1];
        for w in rest.split_whitespace() {
            if !is_option(w) {
                e.args = offset(rest, w);
                in_args = true;
                break;
            }
            if e.nopts == OPTIONS {
                println!("init: '{}': more than {} options", e.name, OPTIONS);
                break;
            }
            e.opts[e.nopts] = w;
            e.nopts += 1;
        }
    }
    n
}

/// `s` from word `w` (a slice of it) on.
fn offset<'a>(s: &'a str, w: &str) -> &'a str {
    &s[w.as_ptr() as usize - s.as_ptr() as usize..]
}

fn idle() -> ! {
    loop {
        sleep(TIMEOUT_NEVER);
    }
}

/// Is a task called `name` running (or being restarted)?
fn running(name: &str) -> bool {
    let mut info = TaskInfo::default();
    (1..).map_while(|tid| (!is_err(task_info(tid, &mut info))).then_some(info)).any(|t| {
        let len = t.name.iter().position(|&b| b == 0).unwrap_or(t.name.len());
        t.state != TASK_FREE && &t.name[..len] == name.as_bytes()
    })
}

/// Start `entries[i]`: read its program, make its endpoint (and the client
/// handles to it that the services below it are to get), and spawn it with
/// its handles.
fn start(image: &mut [u8], entries: &mut [Entry], i: usize) {
    let e = entries[i];
    let name = e.name;
    // The handles made for it are given, or not, by the time this returns.
    let close_made = |e: &Entry| {
        for (h, _) in e.given.iter().zip(e.made).filter(|(_, m)| *m) {
            handle_close(*h);
        }
    };
    if !proto::names::valid_service_name(name.as_bytes()) {
        println!("init: '{}': not a valid name", name);
        return close_made(&e);
    }
    if running(name) {
        println!("init: '{}' is already running", name);
        return close_made(&e);
    }
    let protocol = match e.proto {
        "-" => None,
        p => match protocol_index(p) {
            Some(i) => Some(i),
            None => {
                println!("init: '{}': no protocol '{}'", name, p);
                return close_made(&e);
            }
        },
    };
    let mut path = Path::new();
    path.push("bin/");
    path.push(e.program);
    path.push(".kx");
    let (len, on_disk) = match read_program(path.as_str(), image) {
        Ok(found) => found,
        Err(err) => {
            println!("init: '{}': can't read /{}: {}", name, path.as_str(), err_name(err));
            return close_made(&e);
        }
    };
    let mut ep = 0;
    if let Some(p) = protocol {
        ep = ep_create(p);
        if is_err(ep) {
            println!("init: '{}': no endpoint: {}", name, err_name(ep));
            return close_made(&e);
        }
        entries[i].ep = ep;
        // Client handles for the services below that are to get one.
        for j in i + 1..entries.len() {
            let c = entries[j];
            for (slot, hname, h, rights) in c.slots().filter(|s| s.2 == name && s.0 <= SPAWN_HANDLES) {
                let Some(want) = rights_for(&c, hname, rights, R_CLIENT) else { continue };
                // GRANT, so it can be passed on; the spawn strips it again.
                let r = handle_mint(ep, want | R_GRANT, name_badge(c.name));
                if is_err(r) {
                    println!("init: '{}': {}: no handle to '{}': {}", c.name, hname, h, err_name(r));
                    continue;
                }
                give(&mut entries[j], slot, hname, r, want, true);
            }
        }
    }
    let (mut e, spec) = (entries[i], entries[i]);
    let mut any = false;
    for (slot, hname, h, rights) in spec.slots() {
        any = true;
        if slot > SPAWN_HANDLES {
            println!("init: '{}': more than {} handles; '{}' and on are left out", name, SPAWN_HANDLES, hname);
            break;
        } else if spec.slots().take(slot - 1).any(|s| s.1 == hname) {
            println!("init: '{}': two handles called '{}'", name, hname);
        } else if h == "self" {
            if ep == 0 {
                println!("init: '{}': {}: no endpoint (protocol '-')", name, hname);
            } else {
                give(&mut e, slot, hname, ep, R_RECV | R_MINT, false);
            }
        } else if h.starts_with('@') {
            // One of the shell's handles, which the boot manifest names
            // `@<name>` in init's table.
            match handle(h) {
                0 => println!("init: '{}': {}: init has no handle '{}'", name, hname, h),
                g => {
                    let mut hi = HandleInfo::default();
                    handle_info(g, &mut hi);
                    if let Some(want) = rights_for(&e, hname, rights, hi.rights) {
                        give(&mut e, slot, hname, g, want, false);
                    }
                }
            }
        } else if e.given[slot - 1] == 0 {
            let up = entries[..i].iter().find(|s| s.name == h);
            let why = match up {
                Some(s) if s.started => "it has no endpoint",
                Some(_) => "it didn't start",
                None => "no service by that name above",
            };
            println!("init: '{}': {}: no handle to '{}' ({})", name, hname, h, why);
        }
    }
    if !any {
        // The service may look others up, but not register.
        let names = handle_dup(handle("names"), R_CALL | R_GRANT);
        if ep != 0 {
            give(&mut e, 1, "self", ep, R_RECV | R_MINT, false);
        }
        give(&mut e, 2, "console", console::handle(), R_CALL | R_GRANT, false);
        if !is_err(names) {
            give(&mut e, 3, "names", names, R_CALL | R_GRANT, true);
        }
    }
    let mut a = spawn_args(&image[..len], name, e.args.as_bytes());
    for s in 0..SPAWN_HANDLES {
        a.handles[s] = e.given[s] as u32;
        a.strip[s] = e.strip[s];
        a.names[s] = e.names[s];
    }
    if e.has("restart") {
        a.flags |= SPAWN_RESTART;
    }
    if e.has("spawn") {
        a.flags |= SPAWN_MAY_SPAWN;
    }
    a.mem_pages = e.mem_pages();
    // The client handle to register, made while the endpoint is still ours.
    let public = ep != 0 && !e.has("private");
    let client = if public { handle_mint(ep, R_CLIENT, BADGE_INIT) } else { 0 };
    let task = spawn(&a);
    close_made(&e);
    if is_err(task) {
        println!("init: '{}': can't start {}: {}", name, e.program, err_name(task));
        for h in [ep, client].into_iter().filter(|&h| h != 0 && !is_err(h)) {
            handle_close(h); // the endpoint is still ours if the spawn failed
        }
        return;
    }
    entries[i].started = true;
    let mut hi = HandleInfo::default();
    handle_info(task, &mut hi);
    let registered = if public { register(name, client) } else { "" };
    if registered == "registered" {
        entries[i].client = client;
    }
    // One message, so what the new task prints can't land inside the line.
    use core::fmt::Write;
    let mut w = console::Writer::new();
    let _ = write!(w, "init: started '{}' ({}", name, e.program);
    if !e.args.is_empty() {
        let _ = write!(w, " {}", e.args);
    }
    let _ = write!(w, "){} as task {}", if on_disk { " from /disk" } else { "" }, hi.object);
    if !registered.is_empty() {
        let _ = write!(w, ", {} {}", e.proto, registered);
    }
    let _ = writeln!(w);
    w.flush();
}

/// Read program `path` (`bin/<program>.kx`) into `image`: from the disk
/// volume if it has it, else from the initial ramdisk. Returns its length,
/// and whether it came from the disk. With no disk volume (no disk fs, or
/// nothing mounted) the calls fail at once (E_DEAD) and the ramdisk is
/// used; a program the disk has but can't give is said, then the ramdisk's
/// is used.
fn read_program(path: &str, image: &mut [u8]) -> Result<(usize, bool), u64> {
    match files::read(handle("diskfs"), path, image) {
        Ok(n) => return Ok((n, true)),
        Err(E_NOENT | E_DEAD) => {}
        Err(err) => println!("init: can't read /disk/{}: {}; trying /{}", path, err_name(err), path),
    }
    files::read(handle("fs"), path, image).map(|n| (n, false))
}

/// The rights handle `hname` of `e` is to have: those named, which must be
/// among `have`, or all of `have`.
fn rights_for(e: &Entry, hname: &str, names: Option<&str>, have: u64) -> Option<u64> {
    let Some(names) = names else { return Some(have) };
    match parse_rights(names.split(',')) {
        Some(want) if want & !have == 0 => Some(want),
        Some(_) => {
            println!("init: '{}': {}: more rights than init can give ({})", e.name, hname, names);
            None
        }
        None => {
            println!("init: '{}': {}: no such rights: {}", e.name, hname, names);
            None
        }
    }
}

/// Give `e` handle `h` in slot `slot`, called `hname`, with only rights
/// `want`.
fn give(e: &mut Entry, slot: usize, hname: &str, h: u64, want: u64, made: bool) {
    let s = slot - 1;
    if e.made[s] {
        handle_close(e.given[s]); // given twice: the last one counts
    }
    let mut hi = HandleInfo::default();
    handle_info(h, &mut hi);
    e.given[s] = h;
    e.strip[s] = (hi.rights & !want) as u16;
    e.names[s] = handle_name(hname);
    e.made[s] = made;
}

/// Register `client` (a handle in init's table, which init keeps if it
/// is registered, to register again; closed if not) under `name`. What
/// became of it, to print.
fn register(name: &str, client: u64) -> &'static str {
    if is_err(client) {
        return err_name(client);
    }
    match proto::names::register(handle("names"), name, client) {
        Ok(()) => "registered",
        Err(e) => {
            handle_close(client);
            e.name()
        }
    }
}

/// A short path, built without an allocator.
struct Path {
    buf: [u8; 64],
    len: usize,
}

impl Path {
    fn new() -> Self {
        Path { buf: [0; 64], len: 0 }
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
