//! init: starts the services the initial ramdisk lists in `/etc/init`,
//! glaze (the shell) among them, with the handles the file gives each.
//!
//! Each entry names a service, the protocol it speaks (`-`: none), the
//! program (`<program>.kx`, in `/disk/bin` if the disk volume has it there,
//! else in the initial ramdisk's `/bin`), then options, then arguments:
//!
//! ```text
//! # name   protocol  program  options          arguments
//! ping     ping      ping     restart 1=self
//! shout    pipe      filter                    upper
//! glaze    glaze     glaze    restart spawn 1=@console 2=ping/send,call,grant,trace
//!          3=self ...
//! ```
//!
//! A line that starts with a space continues the entry above. The options:
//!
//! - `restart`: the kernel restarts it when it crashes (`SPAWN_RESTART`),
//!   keeping its endpoint, so calls the dead instance took are replayed.
//! - `spawn`: it may spawn tasks.
//! - `private`: don't register it with the name server.
//! - `N=HANDLE` or `N=HANDLE/rights`: put HANDLE in its slot N, with only
//!   the rights named (comma separated, as glaze's `handles` shows them).
//!   HANDLE is `self` (the owner handle of its own endpoint), `@name` (one
//!   of the shell's handles init holds, `INIT_GRANTS`), or a service listed
//!   above: a new client handle to that service's endpoint, badged with this
//!   service's name. A service given no `N=` gets its endpoint in slot
//!   `H_ARG_SERVICE`, init's console in `H_ARG_CONSOLE` and the name server
//!   (without the right to register) in `H_ARG_NAMES`.
//!
//! The first word that is not an option starts the arguments: the rest of
//! that line. A service with an endpoint that isn't `private` is registered
//! with the name server under its name, so anyone can look it up.
//!
//! If init is restarted, it skips the services that are still running.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

const CONF_MAX: usize = 4096;
const ENTRIES: usize = 16;
const OPTIONS: usize = 24;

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
    made: [bool; SPAWN_HANDLES],
    /// Its endpoint (owner handle in init's table until the spawn moves
    /// it), once init is starting it.
    ep: u64,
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
        made: [false; SPAWN_HANDLES],
        ep: 0,
        started: false,
    };

    fn opts(&self) -> &[&'a str] {
        &self.opts[..self.nopts]
    }

    fn has(&self, flag: &str) -> bool {
        self.opts().contains(&flag)
    }

    /// Its `N=HANDLE[/rights]` options: (slot, handle, rights).
    fn slots(&self) -> impl Iterator<Item = (usize, &'a str, Option<&'a str>)> + '_ {
        self.opts().iter().filter_map(|o| {
            let (n, h) = o.split_once('=')?;
            let (h, rights) = h.split_once('/').map_or((h, None), |(h, r)| (h, Some(r)));
            Some((n.parse().ok()?, h, rights))
        })
    }
}

fn is_option(w: &str) -> bool {
    matches!(w, "restart" | "spawn" | "private")
        || w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn main() {
    console::set_output(H_INIT_CONSOLE);
    let pages = SPAWN_MAX_IMAGE.div_ceil(4096);
    let va = mem_alloc(pages);
    if is_err(va) {
        println!("init: no memory for programs ({})", err_name(va));
        idle();
    }
    let image = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, (pages * 4096) as usize) };
    let mut conf = [0u8; CONF_MAX];
    let len = match files::read(H_INIT_FS, "etc/init", &mut conf) {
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
    idle();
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
    if !valid_service_name(name.as_bytes()) {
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
            for (slot, h, rights) in c.slots().filter(|s| s.1 == name && (1..=SPAWN_HANDLES).contains(&s.0)) {
                let Some(want) = rights_for(&c, slot, rights, R_CLIENT) else { continue };
                // GRANT, so it can be passed on; the spawn strips it again.
                let r = handle_mint(ep, want | R_GRANT, name_badge(c.name));
                if is_err(r) {
                    println!("init: '{}': slot {}: no handle to '{}': {}", c.name, slot, h, err_name(r));
                    continue;
                }
                give(&mut entries[j], slot, r, want, true);
            }
        }
    }
    let (mut e, spec) = (entries[i], entries[i]);
    let mut any = false;
    for (slot, h, rights) in spec.slots() {
        any = true;
        if slot == 0 || slot > SPAWN_HANDLES {
            println!("init: '{}': no slot {} (1-{})", name, slot, SPAWN_HANDLES);
        } else if h == "self" {
            if ep == 0 {
                println!("init: '{}': slot {}: no endpoint (protocol '-')", name, slot);
            } else {
                give(&mut e, slot, ep, R_RECV | R_MINT, false);
            }
        } else if let Some(g) = h.strip_prefix('@') {
            match INIT_GRANTS.iter().position(|&n| n == g) {
                Some(k) => {
                    let mut hi = HandleInfo::default();
                    handle_info(H_INIT_SHELL + k as u64, &mut hi);
                    if let Some(want) = rights_for(&e, slot, rights, hi.rights) {
                        give(&mut e, slot, H_INIT_SHELL + k as u64, want, false);
                    }
                }
                None => println!("init: '{}': slot {}: init has no handle '{}'", name, slot, h),
            }
        } else if e.given[slot - 1] == 0 {
            let up = entries[..i].iter().find(|s| s.name == h);
            let why = match up {
                Some(s) if s.started => "it has no endpoint",
                Some(_) => "it didn't start",
                None => "no service by that name above",
            };
            println!("init: '{}': slot {}: no handle to '{}' ({})", name, slot, h, why);
        }
    }
    if !any {
        // The service may look others up, but not register.
        let names = handle_dup(H_INIT_NAMES, R_CALL | R_GRANT);
        if ep != 0 {
            give(&mut e, H_ARG_SERVICE as usize, ep, R_RECV | R_MINT, false);
        }
        give(&mut e, H_ARG_CONSOLE as usize, H_INIT_CONSOLE, R_CALL | R_GRANT, false);
        if !is_err(names) {
            give(&mut e, H_ARG_NAMES as usize, names, R_CALL | R_GRANT, true);
        }
    }
    let mut a = spawn_args(&image[..len], name, e.args.as_bytes());
    for s in 0..SPAWN_HANDLES {
        a.handles[s] = e.given[s] as u32;
        a.strip[s] = e.strip[s];
    }
    if e.has("restart") {
        a.flags |= SPAWN_RESTART;
    }
    if e.has("spawn") {
        a.flags |= SPAWN_MAY_SPAWN;
    }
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
    match files::read(H_INIT_DISK, path, image) {
        Ok(n) => return Ok((n, true)),
        Err(E_NOENT | E_DEAD) => {}
        Err(err) => println!("init: can't read /disk/{}: {}; trying /{}", path, err_name(err), path),
    }
    files::read(H_INIT_FS, path, image).map(|n| (n, false))
}

/// The rights slot `slot` of `e` is to have: those named, which must be
/// among `have`, or all of `have`.
fn rights_for(e: &Entry, slot: usize, names: Option<&str>, have: u64) -> Option<u64> {
    let Some(names) = names else { return Some(have) };
    match parse_rights(names.split(',')) {
        Some(want) if want & !have == 0 => Some(want),
        Some(_) => {
            println!("init: '{}': slot {}: more rights than init can give ({})", e.name, slot, names);
            None
        }
        None => {
            println!("init: '{}': slot {}: no such rights: {}", e.name, slot, names);
            None
        }
    }
}

/// Give `e` handle `h` in slot `slot`, with only rights `want`.
fn give(e: &mut Entry, slot: usize, h: u64, want: u64, made: bool) {
    let s = slot - 1;
    if e.made[s] {
        handle_close(e.given[s]); // given twice: the last one counts
    }
    let mut hi = HandleInfo::default();
    handle_info(h, &mut hi);
    e.given[s] = h;
    e.strip[s] = (hi.rights & !want) as u16;
    e.made[s] = made;
}

/// Register `client` (a handle in init's table, closed here: the name
/// server keeps its own copy) under `name`. What became of it, to print.
fn register(name: &str, client: u64) -> &'static str {
    if is_err(client) {
        return err_name(client);
    }
    let mut m = Message::new(NAMES_REGISTER);
    m.set_bytes(name.as_bytes());
    m.handles[0] = client as u32;
    let r = call(H_INIT_NAMES, &mut m);
    let r = if is_err(r) { r } else { m.label };
    handle_close(client);
    if is_err(r) { err_name(r) } else { "registered" }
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
