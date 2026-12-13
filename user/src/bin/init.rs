//! init: starts the services the initial ramdisk lists in `/etc/init`.
//!
//! Each line names a service, the protocol it speaks, the program (in
//! `/bin`, as `<program>.kx`) and its arguments:
//!
//! ```text
//! # name   protocol  program  arguments
//! shout    pipe      filter   upper
//! ```
//!
//! For each, init makes an endpoint speaking that protocol and spawns the
//! program with the endpoint's owner handle in slot `H_ARG_SERVICE`, a
//! console in `H_ARG_CONSOLE` and the name server (without the right to
//! register) in `H_ARG_NAMES`. It registers a client handle to the
//! endpoint under the service's name, so anyone can look it up. A protocol
//! of `-` starts the program without an endpoint.
//!
//! If init is restarted, it skips the services that are still registered.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

const CONF_MAX: usize = 2048;

fn main() {
    console::set_output(H_INIT_CONSOLE);
    let pages = abi::fs::FILE_MAX.div_ceil(4096);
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
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut words = line.split_whitespace();
        let (Some(name), Some(proto), Some(program)) = (words.next(), words.next(), words.next()) else {
            println!("init: /etc/init: can't read '{}'", line);
            continue;
        };
        // The rest of the line, as it was written, is the arguments.
        let args = words.next().map_or("", |first| &line[first.as_ptr() as usize - line.as_ptr() as usize..]);
        start(image, name, proto, program, args);
    }
    idle();
}

fn idle() -> ! {
    loop {
        sleep(TIMEOUT_NEVER);
    }
}

fn lookup(name: &str) -> u64 {
    let mut m = Message::new(NAMES_LOOKUP);
    m.set_bytes(name.as_bytes());
    let r = call(H_INIT_NAMES, &mut m);
    if is_err(r) {
        return r;
    }
    if is_err(m.label) { m.label } else { m.handles[0] as u64 }
}

fn start(image: &mut [u8], name: &str, proto: &str, program: &str, args: &str) {
    if !valid_service_name(name.as_bytes()) {
        println!("init: '{}': not a valid name", name);
        return;
    }
    let h = lookup(name);
    if !is_err(h) {
        handle_close(h);
        println!("init: '{}' is already registered", name);
        return;
    }
    let protocol = match proto {
        "-" => None,
        p => match protocol_index(p) {
            Some(i) => Some(i),
            None => {
                println!("init: '{}': no protocol '{}'", name, p);
                return;
            }
        },
    };
    let mut path = Path::new();
    path.push("bin/");
    path.push(program);
    path.push(".kx");
    let len = match files::read(H_INIT_FS, path.as_str(), image) {
        Ok(n) => n,
        Err(e) => {
            println!("init: '{}': can't read /{}: {}", name, path.as_str(), err_name(e));
            return;
        }
    };
    let mut a = spawn_args(&image[..len], name, args.as_bytes());
    // The service may look others up, but not register.
    let names = handle_dup(H_INIT_NAMES, R_CALL | R_GRANT);
    a.handles[1] = H_INIT_CONSOLE as u32;
    if !is_err(names) {
        a.handles[2] = names as u32;
    }
    let (mut ep, mut client) = (0, 0);
    if let Some(p) = protocol {
        ep = ep_create(p);
        if !is_err(ep) {
            client = handle_mint(ep, R_CLIENT, BADGE_INIT);
        }
        if is_err(ep) || is_err(client) {
            println!("init: '{}': no endpoint: {}", name, err_name(if is_err(ep) { ep } else { client }));
            close_all(&[ep, client, names]);
            return;
        }
        a.handles[0] = ep as u32;
    }
    let task = spawn(&a);
    if !is_err(names) {
        handle_close(names);
    }
    if is_err(task) {
        println!("init: '{}': can't start {}: {}", name, program, err_name(task));
        close_all(&[ep, client]); // the endpoint is still ours if the spawn failed
        return;
    }
    let mut hi = HandleInfo::default();
    handle_info(task, &mut hi);
    let mut registered = "";
    if client != 0 {
        let mut m = Message::new(NAMES_REGISTER);
        m.set_bytes(name.as_bytes());
        m.handles[0] = client as u32;
        let r = call(H_INIT_NAMES, &mut m);
        let r = if is_err(r) { r } else { m.label };
        handle_close(client); // the name server has its own copy
        registered = if is_err(r) { err_name(r) } else { "registered" };
    }
    print!("init: started '{}' ({}", name, program);
    if !args.is_empty() {
        print!(" {}", args);
    }
    print!(") as task {}", hi.object);
    if !registered.is_empty() {
        print!(", {} {}", proto, registered);
    }
    println!();
}

fn close_all(hs: &[u64]) {
    for &h in hs.iter().filter(|&&h| h != 0 && !is_err(h)) {
        handle_close(h);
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
