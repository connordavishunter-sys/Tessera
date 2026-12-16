//! tpkg: kiln's package manager (`server/FORMAT.md` is the design).
//!
//! ```text
//! tpkg [--server <url>] [--ca <file>] install <package>
//! tpkg remove <package>
//! tpkg [--server <url>] [--ca <file>] list
//! ```
//!
//! Given the network server, the root directory (for `/etc/tpkg.conf` and
//! the CA it names) and the disk volume's root (`/disk`, where packages
//! go), in that order of fs handles; glaze's `tpkg` command passes them.
//! Packages come over HTTPS from the server `/etc/tpkg.conf` names, each
//! checked against the index and in full (`tpk::read`) before anything is
//! written. A package's files are written as `<path>.tpkg-new`, then its
//! record (`/disk/var/tpkg/<name>`), then each is renamed into place, so a
//! stop partway is put right on the next run: finished if its files are
//! all there, else undone.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tpk::{Offer, Record};
use ulib::proto::fs;
use ulib::*;
use ulib_http::{Res, Roots, arg_handle, get, parse_url, tls_config};

ulib::entry!(main);

const USAGE: &str = "usage: tpkg [--server <url>] [--ca <file>] install <package> | remove <package> | list";
const CONF: &str = "etc/tpkg.conf";
const RECORDS: &str = "var/tpkg";
const NEW: &str = ".tpkg-new";
/// What one WRITE_MEM moves at most.
const CHUNK: usize = 256 * 1024;

// --- Files ------------------------------------------------------------------------

fn fs_err(path: &str, e: abi::proto::Error) -> String {
    format!("{}: {}", path, e.detail())
}

/// A small file, read a message's worth at a time.
fn read_file(dir: u64, path: &str) -> Res<Vec<u8>> {
    let (h, st) = fs::open(dir, path).map_err(|e| fs_err(path, e))?;
    let mut buf = vec![0u8; st.size as usize];
    let mut at = 0;
    while at < buf.len() {
        match fs::read(h, at as u64, &mut buf[at..]) {
            Ok(0) => break,
            Ok(n) => at += n,
            Err(e) => {
                handle_close(h);
                return Err(fs_err(path, e));
            }
        }
    }
    handle_close(h);
    buf.truncate(at);
    Ok(buf)
}

/// Write `data` as the whole of `path`, through a memory object (packages'
/// files can be megabytes).
fn write_file(dir: u64, path: &str, data: &[u8]) -> Res<()> {
    let (h, _) = fs::open_rw(dir, path, fs::CREATE | fs::TRUNC).map_err(|e| fs_err(path, e))?;
    let r = write_all(h, path, data);
    handle_close(h);
    r
}

fn write_all(h: u64, path: &str, data: &[u8]) -> Res<()> {
    if data.is_empty() {
        return Ok(());
    }
    let pages = (data.len().min(CHUNK) as u64).div_ceil(4096);
    let mem = mem_create(pages);
    if is_err(mem) {
        return Err(format!("no memory to write {} ({})", path, err_name(mem)));
    }
    let va = mem_map(mem);
    if is_err(va) {
        handle_close(mem);
        return Err(format!("can't map a buffer ({})", err_name(va)));
    }
    let window = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, (pages * 4096) as usize) };
    let mut r = Ok(());
    for (k, chunk) in data.chunks(CHUNK).enumerate() {
        window[..chunk.len()].copy_from_slice(chunk);
        if let Err(e) = fs::write_mem(h, (k * CHUNK) as u64, chunk.len() as u64, mem, 0) {
            r = Err(fs_err(path, e));
            break;
        }
    }
    mem_unmap(va);
    handle_close(mem);
    r
}

fn exists(dir: u64, path: &str) -> bool {
    match fs::open(dir, path) {
        Ok((h, _)) => {
            handle_close(h);
            true
        }
        Err(_) => false,
    }
}

/// Make `path`'s directories (each level of it).
fn mkdirs(dir: u64, path: &str) -> Res<()> {
    let mut at = 0;
    for part in path.split('/') {
        at += part.len();
        let (h, st) = fs::open_rw(dir, &path[..at], fs::CREATE | fs::DIR).map_err(|e| fs_err(&path[..at], e))?;
        handle_close(h);
        if st.kind != abi::fs::KIND_DIR {
            return Err(format!("{}: not a directory", &path[..at]));
        }
        at += 1;
    }
    Ok(())
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The names in directory `path` (none if it isn't there).
fn list_dir(dir: u64, path: &str) -> Vec<(String, u8)> {
    let Ok((h, _)) = fs::open(dir, path) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0.. {
        match fs::list(h, i) {
            Ok((st, name)) => out.push((String::from(name.as_str()), st.kind)),
            Err(_) => break,
        }
    }
    handle_close(h);
    out
}

// --- The installed packages ---------------------------------------------------------

fn records(disk: u64) -> Res<Vec<Record>> {
    let mut out = Vec::new();
    for (name, kind) in list_dir(disk, RECORDS) {
        if kind != abi::fs::KIND_FILE {
            continue;
        }
        let path = format!("{}/{}", RECORDS, name);
        let text = read_file(disk, &path)?;
        let r = Record::parse(core::str::from_utf8(&text).unwrap_or("")).map_err(|e| format!("{}: {}", path, e))?;
        out.push(r);
    }
    out.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    Ok(out)
}

/// Put right what an install that stopped partway left: finish a package
/// whose files are all written (as `.tpkg-new` or in place), undo one
/// whose aren't; then delete stray `.tpkg-new` files.
fn recover(disk: u64) -> Res<()> {
    for r in records(disk)? {
        let mut whole = true;
        for (path, _) in &r.files {
            if !exists(disk, path) {
                let new = format!("{}{}", path, NEW);
                if !(exists(disk, &new) && fs::rename(disk, &new, path).is_ok()) {
                    whole = false;
                }
            }
        }
        if !whole {
            println!("tpkg: {} {} was installed only in part: undoing it", r.meta.name, r.meta.version);
            delete_package(disk, &r);
        }
    }
    let mut dirs = vec![String::from("bin")];
    while let Some(d) = dirs.pop() {
        for (name, kind) in list_dir(disk, &d) {
            let p = format!("{}/{}", d, name);
            if kind == abi::fs::KIND_DIR {
                dirs.push(p);
            } else if p.ends_with(NEW) {
                let _ = fs::unlink(disk, &p);
            }
        }
        if d == "bin" {
            dirs.push(String::from("share"));
        }
    }
    Ok(())
}

/// Delete a package's files, its emptied `share/` directories and its record.
fn delete_package(disk: u64, r: &Record) {
    for (path, _) in &r.files {
        let _ = fs::unlink(disk, path);
        let _ = fs::unlink(disk, &format!("{}{}", path, NEW));
    }
    // Directories below share/<name>, deepest first; each goes if empty.
    let mut dirs: Vec<&str> = Vec::new();
    for (path, _) in &r.files {
        let mut d = parent(path);
        while d.matches('/').count() >= 1 {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
            d = parent(d);
        }
    }
    dirs.sort_by_key(|d| core::cmp::Reverse(d.len()));
    for d in dirs {
        let _ = fs::unlink(disk, d);
    }
    let _ = fs::unlink(disk, &format!("{}/{}", RECORDS, r.meta.name));
}

// --- The server -------------------------------------------------------------------

struct Server {
    net: u64,
    url: String,
    config: Arc<rustls::ClientConfig>,
}

impl Server {
    fn get(&self, path: &str) -> Res<Vec<u8>> {
        let full = format!("{}/{}", self.url.trim_end_matches('/'), path);
        let u = parse_url(&full)?;
        let r = get(self.net, &self.config, &u).map_err(|e| format!("{}: {}", full, e))?;
        if r.status != 200 {
            return Err(format!("{}: {} {}", full, r.status, r.reason));
        }
        Ok(r.body)
    }

    fn index(&self) -> Res<Vec<Offer>> {
        let b = self.get("index")?;
        let text = core::str::from_utf8(&b).map_err(|_| String::from("the index isn't text"))?;
        tpk::read_index(text).map_err(|e| format!("the index: {}", e))
    }
}

/// `/etc/tpkg.conf`'s server and CA, with the command line's over them.
fn server(root: u64, url: Option<&str>, ca: Option<&str>) -> Res<Server> {
    let net = arg_handle("net", 0);
    if net == 0 {
        return Err(String::from("no network: give tpkg +net"));
    }
    let conf = read_file(root, CONF).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let word = |key: &str| {
        conf.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(|l| {
            let (k, v) = l.split_once(char::is_whitespace)?;
            (k == key).then(|| v.trim().to_string())
        })
    };
    let url = url.map(String::from).or_else(|| word("server")).ok_or("no server: /etc/tpkg.conf names none (or give --server <url>)")?;
    if !url.starts_with("https://") {
        return Err(format!("{}: tpkg uses only https://", url));
    }
    let ca = ca.map(String::from).or_else(|| word("ca"));
    let config = match ca {
        Some(path) => {
            let path = path.trim_start_matches('/');
            let pem = read_file(root, path)?;
            tls_config(Roots::Pem { pem: &pem, what: path })?
        }
        None => tls_config(Roots::Web)?,
    };
    Ok(Server { net, url, config })
}

// --- install, remove, list -----------------------------------------------------------------

fn install(srv: &Server, disk: u64, name: &str) -> Res<()> {
    let offers = srv.index()?;
    let installed = records(disk)?;
    let plan = tpk::plan(&offers, &installed, name).map_err(|e| e.0)?;
    // Fetch and check everything before writing anything.
    let mut got = Vec::new();
    for o in &plan {
        let b = srv.get(&o.file)?;
        if b.len() as u64 != o.size || tpk::sha256(&b) != o.sha256 {
            return Err(format!("{}: not what the index says (size or SHA-256)", o.file));
        }
        let p = tpk::read(&b).map_err(|e| format!("{}: {}", o.file, e))?;
        if p.meta != o.meta {
            return Err(format!("{}: its metadata isn't the index's", o.file));
        }
        for f in &p.files {
            if exists(disk, f.path) {
                return Err(format!("{} {}: /disk/{} is there already", o.meta.name, o.meta.version, f.path));
            }
        }
        got.push(b);
    }
    mkdirs(disk, RECORDS)?;
    for (o, b) in plan.iter().zip(&got) {
        let p = tpk::read(b).map_err(|e| e.0)?;
        let mut bytes = 0;
        for f in &p.files {
            mkdirs(disk, parent(f.path))?;
            write_file(disk, &format!("{}{}", f.path, NEW), f.data)?;
            bytes += f.data.len();
        }
        let r = Record {
            meta: p.meta.clone(),
            explicit: o.meta.name == name,
            package_sha256: p.sha256,
            files: p.files.iter().map(|f| (f.path.to_string(), f.sha256)).collect(),
        };
        write_file(disk, &format!("{}/{}", RECORDS, r.meta.name), r.text().as_bytes())?;
        for f in &p.files {
            fs::rename(disk, &format!("{}{}", f.path, NEW), f.path).map_err(|e| fs_err(f.path, e))?;
        }
        println!(
            "tpkg: installed {} {}{} ({} {}, {} bytes)",
            r.meta.name,
            r.meta.version,
            if r.explicit { "" } else { " (a dependency)" },
            p.files.len(),
            if p.files.len() == 1 { "file" } else { "files" },
            bytes
        );
    }
    Ok(())
}

fn remove(disk: u64, name: &str) -> Res<()> {
    let installed = records(disk)?;
    let r = installed.iter().find(|r| r.meta.name == name).ok_or_else(|| format!("{} isn't installed", name))?;
    let needs = tpk::needed_by(&installed, name);
    if !needs.is_empty() {
        return Err(format!("{} is needed by {}", name, needs.join(", ")));
    }
    delete_package(disk, r);
    println!("tpkg: removed {} {} ({} {})", r.meta.name, r.meta.version, r.files.len(), if r.files.len() == 1 { "file" } else { "files" });
    Ok(())
}

fn list(srv: Res<Server>, disk: u64) -> Res<()> {
    let installed = records(disk)?;
    println!("installed:");
    if installed.is_empty() {
        println!("  (nothing)");
    }
    for r in &installed {
        let v = format!("{} {}", r.meta.name, r.meta.version);
        println!("  {:<20} {}{}", v, r.meta.description, if r.explicit { "" } else { " (a dependency)" });
    }
    let offers = match srv.and_then(|s| s.index()) {
        Ok(o) => o,
        Err(e) => {
            println!("available: can't reach the server: {}", e);
            return Ok(());
        }
    };
    println!("available:");
    let mut any = false;
    let mut names: Vec<&str> = offers.iter().map(|o| o.meta.name.as_str()).collect();
    names.dedup();
    for n in names {
        let best = tpk::best(&offers, &tpk::Dep { name: n.to_string(), min: None }).unwrap();
        let note = match installed.iter().find(|r| r.meta.name == n) {
            Some(r) if r.meta.version >= best.meta.version => continue,
            Some(r) => format!(" (newer than the installed {})", r.meta.version),
            None => String::new(),
        };
        let v = format!("{} {}", best.meta.name, best.meta.version);
        println!("  {:<20} {}{}", v, best.meta.description, note);
        any = true;
    }
    if !any {
        println!("  (nothing more)");
    }
    Ok(())
}

fn run(args: &str) -> Res<()> {
    let (mut url, mut ca, mut words) = (None, None, Vec::new());
    let mut it = args.split_whitespace();
    while let Some(w) = it.next() {
        match w {
            "--server" => url = Some(it.next().ok_or(USAGE)?),
            "--ca" => ca = Some(it.next().ok_or(USAGE)?),
            _ => words.push(w),
        }
    }
    let (root, disk) = (arg_handle("fs", 0), arg_handle("fs", 1));
    if root == 0 || disk == 0 {
        return Err(String::from("give tpkg the root and /disk: run +net +fs +diskfs tpkg ..."));
    }
    ulib_http::use_rng(arg_handle("rng", 0));
    recover(disk)?;
    match words.as_slice() {
        ["install", name] => install(&server(root, url, ca)?, disk, name),
        ["remove", name] => remove(disk, name),
        ["list"] => list(server(root, url, ca), disk),
        _ => Err(String::from(USAGE)),
    }
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    if let Err(e) = run(args) {
        println!("tpkg: {}", e);
    }
}
