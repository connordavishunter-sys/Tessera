//! tpkg: kiln's package manager (`server/FORMAT.md` is the design).
//!
//! ```text
//! tpkg [--server <url>] [--ca <file>] install <package>
//! tpkg [--server <url>] [--ca <file>] upgrade [<package>]
//! tpkg remove [--keep-data] <package>
//! tpkg [--server <url>] [--ca <file>] list
//! ```
//!
//! Given the network server, the root directory (for `/etc/tpkg.conf` and
//! the CA it names) and the disk volume's root (`/disk`, where packages
//! go), in that order of fs handles; glaze's `tpkg` command passes them.
//! Packages come over HTTPS from the server `/etc/tpkg.conf` names, each
//! checked against the index and in full (`tpk::read`) before anything is
//! written. A package's files are written as `<path>.tpkg-new`, then its
//! record (`/disk/var/tpkg/<name>`, itself written aside and renamed over
//! the old one), then each file is renamed into place; an upgrade's record
//! lists the old files the new version drops (`removing`), deleted last.
//! A stop partway is put right on the next run: a `.tpkg-new` file that is
//! what the record says is finished, any other goes; a package with a file
//! missing is undone; `removing` files are deleted.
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

const USAGE: &str = "usage: tpkg [--server <url>] [--ca <file>] install <package> | upgrade [<package>] | remove [--keep-data] <package> | list";
const CONF: &str = "etc/tpkg.conf";
const RECORDS: &str = "var/tpkg";
/// What the shell keeps for a package: the permissions it was allowed and
/// its own data folder.
const GRANTS: &str = "var/grants";
const APP_DATA: &str = "var/apps";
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
        // A record being replaced (`<name>.tpkg-new`) isn't one yet.
        if kind != abi::fs::KIND_FILE || name.ends_with(NEW) {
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

/// Write a package's record: as `.tpkg-new`, then renamed over the old one,
/// so it is always one or the other.
fn write_record(disk: u64, r: &Record) -> Res<()> {
    let path = format!("{}/{}", RECORDS, r.meta.name);
    let new = format!("{}{}", path, NEW);
    write_file(disk, &new, r.text().as_bytes())?;
    fs::rename(disk, &new, &path).map_err(|e| fs_err(&path, e))
}

/// The SHA-256 of a file, read through a memory object (or None).
fn file_sha256(disk: u64, path: &str) -> Option<[u8; 32]> {
    let (h, st) = fs::open(disk, path).ok()?;
    let size = st.size as usize;
    let mut data = vec![0u8; size];
    let pages = (size.min(CHUNK) as u64).div_ceil(4096).max(1);
    let mem = mem_create(pages);
    let va = if is_err(mem) { mem } else { mem_map(mem) };
    let mut ok = !is_err(va);
    if ok {
        let window = unsafe { core::slice::from_raw_parts(va as *const u8, (pages * 4096) as usize) };
        let mut at = 0;
        while at < size {
            let n = (size - at).min(CHUNK);
            match fs::read_mem(h, at as u64, n as u64, mem, 0) {
                Ok(got) if got as usize == n => data[at..at + n].copy_from_slice(&window[..n]),
                _ => {
                    ok = false;
                    break;
                }
            }
            at += n;
        }
        mem_unmap(va);
    }
    if !is_err(mem) {
        handle_close(mem);
    }
    handle_close(h);
    ok.then(|| tpk::sha256(&data))
}

/// Put right what an install or upgrade that stopped partway left:
/// - a `.tpkg-new` file that is what its package's record says goes into
///   place (the record was written, the rename wasn't done); one that
///   isn't is from an upgrade that never reached its record, and goes;
/// - a package with a file still missing is undone;
/// - an upgrade's old files still listed as `removing` are deleted;
/// - stray `.tpkg-new` files and records go.
fn recover(disk: u64) -> Res<()> {
    let installed = records(disk)?;
    for r in &installed {
        let mut whole = true;
        for (path, sha) in &r.files {
            let new = format!("{}{}", path, NEW);
            if exists(disk, &new) {
                if file_sha256(disk, &new) == Some(*sha) {
                    let _ = fs::rename(disk, &new, path);
                } else {
                    let _ = fs::unlink(disk, &new);
                }
            }
            if !exists(disk, path) {
                whole = false;
            }
        }
        if !whole {
            println!("tpkg: {} {} was installed only in part: undoing it", r.meta.name, r.meta.version);
            delete_package(disk, r);
        } else if !r.removing.is_empty() {
            finish_removing(disk, &installed, r)?;
        }
    }
    let mut dirs = vec![String::from("bin"), String::from("share"), String::from(RECORDS)];
    while let Some(d) = dirs.pop() {
        for (name, kind) in list_dir(disk, &d) {
            let p = format!("{}/{}", d, name);
            if kind == abi::fs::KIND_DIR {
                dirs.push(p);
            } else if p.ends_with(NEW) {
                let _ = fs::unlink(disk, &p);
            }
        }
    }
    Ok(())
}

/// Delete an upgraded package's old files (those no package has now), the
/// directories they leave empty, and the `removing` lines.
fn finish_removing(disk: u64, installed: &[Record], r: &Record) -> Res<()> {
    let owned = |p: &str| installed.iter().any(|o| o.files.iter().any(|(f, _)| f == p));
    for p in &r.removing {
        if !owned(p) {
            let _ = fs::unlink(disk, p);
        }
    }
    prune_dirs(disk, r.removing.iter().map(String::as_str));
    let mut done = r.clone();
    done.removing.clear();
    write_record(disk, &done)
}

/// Remove the directories below `share/<name>` that held these paths,
/// deepest first, each if it is empty.
fn prune_dirs<'a>(disk: u64, paths: impl Iterator<Item = &'a str>) {
    let mut dirs: Vec<&str> = Vec::new();
    for path in paths {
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
        let _ = fs::unlink(disk, d); // refused while it isn't empty
    }
}

/// Delete a package's files, its emptied `share/` directories and its record.
fn delete_package(disk: u64, r: &Record) {
    for (path, _) in &r.files {
        let _ = fs::unlink(disk, path);
        let _ = fs::unlink(disk, &format!("{}{}", path, NEW));
    }
    prune_dirs(disk, r.files.iter().map(|(p, _)| p.as_str()));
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

/// Fetch the packages a plan names, each checked against the index and
/// in full, and against /disk: a file there already must be the one the
/// package replaces. Nothing is written.
fn fetch_all(srv: &Server, disk: u64, plan: &[&Offer], installed: &[Record]) -> Res<Vec<Vec<u8>>> {
    let mut got = Vec::new();
    for o in plan {
        let b = srv.get(&o.file)?;
        if b.len() as u64 != o.size || tpk::sha256(&b) != o.sha256 {
            return Err(format!("{}: not what the index says (size or SHA-256)", o.file));
        }
        let p = tpk::read(&b).map_err(|e| format!("{}: {}", o.file, e))?;
        if p.meta != o.meta {
            return Err(format!("{}: its metadata isn't the index's", o.file));
        }
        let old = installed.iter().find(|r| r.meta.name == o.meta.name);
        for f in &p.files {
            let replaced = old.is_some_and(|r| r.files.iter().any(|(path, _)| path == f.path));
            if !replaced && exists(disk, f.path) {
                return Err(format!("{} {}: /disk/{} is there already", o.meta.name, o.meta.version, f.path));
            }
        }
        got.push(b);
    }
    Ok(got)
}

/// Put one package on /disk, in place of `old` if it is an upgrade: its
/// files as `.tpkg-new`, then its record (listing the old files it drops
/// as `removing`), then each file renamed into place, then the dropped
/// ones deleted. Returns its file count and bytes.
fn apply(disk: u64, b: &[u8], explicit: bool, old: Option<&Record>, installed: &[Record]) -> Res<(usize, usize)> {
    let p = tpk::read(b).map_err(|e| e.0)?;
    report_requests(disk, &p, old.is_some());
    let mut bytes = 0;
    for f in &p.files {
        mkdirs(disk, parent(f.path))?;
        write_file(disk, &format!("{}{}", f.path, NEW), f.data)?;
        bytes += f.data.len();
    }
    let files: Vec<(String, [u8; 32])> = p.files.iter().map(|f| (f.path.to_string(), f.sha256)).collect();
    let removing = old.map_or(Vec::new(), |r| r.files.iter().filter(|(o, _)| !files.iter().any(|(n, _)| n == o)).map(|(o, _)| o.clone()).collect());
    let r = Record { meta: p.meta.clone(), explicit, package_sha256: p.sha256, files, removing };
    write_record(disk, &r)?;
    for f in &p.files {
        fs::rename(disk, &format!("{}{}", f.path, NEW), f.path).map_err(|e| fs_err(f.path, e))?;
    }
    if !r.removing.is_empty() {
        let others: Vec<Record> = installed.iter().filter(|o| o.meta.name != r.meta.name).cloned().collect();
        finish_removing(disk, &others, &r)?;
    }
    Ok((p.files.len(), bytes))
}

/// The permissions a KX image asks for that the user is asked about, as
/// names (none if it isn't a valid image).
fn asked(image: &[u8]) -> Vec<&'static str> {
    match kx::validate(image) {
        Ok(k) => k.requests().map(|r| r.permission()).filter(|p| p.asked).map(|p| p.name).collect(),
        Err(_) => Vec::new(),
    }
}

/// Say what the package's programs ask for (`docs/apps.md`), before any
/// of it is written: on an install, all of it; on an upgrade, only what
/// the installed version of the program didn't ask for.
fn report_requests(disk: u64, p: &tpk::Package, upgrade: bool) {
    for f in p.files.iter().filter(|f| f.path.ends_with(".kx")) {
        let mut now = asked(f.data);
        if upgrade {
            let before = read_file(disk, f.path).map(|b| asked(&b)).unwrap_or_default();
            now.retain(|n| !before.contains(n));
        }
        if now.is_empty() {
            continue;
        }
        let prog = f.path.rsplit('/').next().and_then(|n| n.strip_suffix(".kx")).unwrap_or(f.path);
        let lead = if upgrade { "now also asks for" } else { "asks for" };
        println!("tpkg: {} {}: {}", prog, lead, now.join(", "));
    }
}

fn files(n: usize) -> &'static str {
    if n == 1 { "file" } else { "files" }
}

fn install(srv: &Server, disk: u64, name: &str) -> Res<()> {
    let offers = srv.index()?;
    let installed = records(disk)?;
    let plan = tpk::plan(&offers, &installed, name).map_err(|e| e.0)?;
    let got = fetch_all(srv, disk, &plan, &installed)?;
    mkdirs(disk, RECORDS)?;
    for (o, b) in plan.iter().zip(&got) {
        let explicit = o.meta.name == name;
        let (n, bytes) = apply(disk, b, explicit, None, &installed)?;
        let dep = if explicit { "" } else { " (a dependency)" };
        println!("tpkg: installed {} {}{} ({} {}, {} bytes)", o.meta.name, o.meta.version, dep, n, files(n), bytes);
    }
    Ok(())
}

/// Upgrade `name`, or everything, to the newest versions the server has,
/// installing what they newly need. An upgraded package keeps whether it
/// was asked for or came as a dependency.
fn upgrade(srv: &Server, disk: u64, name: Option<&str>) -> Res<()> {
    let offers = srv.index()?;
    let installed = records(disk)?;
    let plan = tpk::plan_upgrade(&offers, &installed, name).map_err(|e| e.0)?;
    if plan.is_empty() {
        match name.and_then(|n| installed.iter().find(|r| r.meta.name == n)) {
            Some(r) => println!("tpkg: {} {} is the newest the server has", r.meta.name, r.meta.version),
            None => println!("tpkg: everything is up to date"),
        }
        return Ok(());
    }
    let got = fetch_all(srv, disk, &plan, &installed)?;
    for (o, b) in plan.iter().zip(&got) {
        let old = installed.iter().find(|r| r.meta.name == o.meta.name);
        let (n, bytes) = apply(disk, b, old.is_some_and(|r| r.explicit), old, &installed)?;
        match old {
            Some(r) => println!("tpkg: upgraded {} {} to {} ({} {}, {} bytes)", o.meta.name, r.meta.version, o.meta.version, n, files(n), bytes),
            None => println!("tpkg: installed {} {} (a dependency) ({} {}, {} bytes)", o.meta.name, o.meta.version, n, files(n), bytes),
        }
    }
    Ok(())
}

/// Delete `path` and all below it (a directory's entries first).
fn remove_tree(disk: u64, path: &str) {
    for (name, kind) in list_dir(disk, path) {
        let child = format!("{}/{}", path, name);
        if kind == abi::fs::KIND_DIR {
            remove_tree(disk, &child);
        } else {
            let _ = fs::unlink(disk, &child);
        }
    }
    let _ = fs::unlink(disk, path);
}

fn remove(disk: u64, name: &str, keep_data: bool) -> Res<()> {
    let installed = records(disk)?;
    let r = installed.iter().find(|r| r.meta.name == name).ok_or_else(|| format!("{} isn't installed", name))?;
    let needs = tpk::needed_by(&installed, name);
    if !needs.is_empty() {
        return Err(format!("{} is needed by {}", name, needs.join(", ")));
    }
    delete_package(disk, r);
    // Its grants (the next install asks again) and, unless kept, its data.
    let _ = fs::unlink(disk, &format!("{}/{}", GRANTS, name));
    let data = format!("{}/{}", APP_DATA, name);
    let had_data = exists(disk, &data);
    if had_data && !keep_data {
        remove_tree(disk, &data);
    }
    println!("tpkg: removed {} {} ({} {})", r.meta.name, r.meta.version, r.files.len(), files(r.files.len()));
    if had_data && keep_data {
        println!("tpkg: kept its data in /disk/{}", data);
    }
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
        for a in &best.asks {
            println!("  {:<20}   {} asks for: {}", "", a.program, a.permissions.join(", "));
        }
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
        ["upgrade"] => upgrade(&server(root, url, ca)?, disk, None),
        ["upgrade", name] => upgrade(&server(root, url, ca)?, disk, Some(name)),
        ["remove", name] => remove(disk, name, false),
        ["remove", "--keep-data", name] | ["remove", name, "--keep-data"] => remove(disk, name, true),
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
