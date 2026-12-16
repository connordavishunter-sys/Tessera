//! fetch: get a web page over HTTP or HTTPS.
//!
//! `run +net [+rng] [+fs] fetch [-i] [-q] [--ca <file>] [-o <file>] <url>`
//!
//! Given the network server (and, for a CPU without RDRAND, the entropy
//! driver; for `--ca` and `-o`, a directory the paths are in), it gets the
//! URL with `ulib-http`: over `https:` the server's certificate is checked
//! against the web's root authorities, or only those in `--ca`'s PEM file.
//! It follows up to 5 redirects. The body is printed (as text), or written
//! to `-o`'s file; `-i` prints the response's headers first, `-q` only the
//! summary line. It is a package now (`tpkg install fetch`).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ulib::*;
use ulib_http::{Res, Roots, arg_handle, get, parse_url, redirect, tls_config};

ulib::entry!(main);

const REDIRECTS: usize = 5;
const USAGE: &str = "usage: fetch [-i] [-q] [--ca <file>] [-o <file>] <url>";

fn read_file(dir: u64, path: &str) -> Res<Vec<u8>> {
    if dir == 0 {
        return Err(format!("{}: no directory to read it from (give fetch +fs)", path));
    }
    let path = path.trim_start_matches('/');
    let (h, st) = proto::fs::open(dir, path).map_err(|e| format!("{}: {}", path, e.detail()))?;
    let mut buf = vec![0u8; st.size as usize];
    let mut at = 0;
    while at < buf.len() {
        match proto::fs::read(h, at as u64, &mut buf[at..]) {
            Ok(0) => break,
            Ok(n) => at += n,
            Err(e) => {
                handle_close(h);
                return Err(format!("{}: {}", path, e.detail()));
            }
        }
    }
    handle_close(h);
    buf.truncate(at);
    Ok(buf)
}

fn write_file(dir: u64, path: &str, data: &[u8]) -> Res<()> {
    if dir == 0 {
        return Err(format!("{}: no directory to write it in (give fetch +fs)", path));
    }
    let path = path.trim_start_matches('/');
    let (h, _) = proto::fs::open_rw(dir, path, proto::fs::CREATE | proto::fs::TRUNC).map_err(|e| format!("{}: {}", path, e.detail()))?;
    let mut r = Ok(());
    for (k, chunk) in data.chunks(MSG_DATA).enumerate() {
        if let Err(e) = proto::fs::write(h, (k * MSG_DATA) as u64, chunk) {
            r = Err(format!("{}: {}", path, e.detail()));
            break;
        }
    }
    handle_close(h);
    r
}

fn run(args: &str) -> Res<()> {
    let (mut ca, mut out, mut url, mut head, mut quiet) = (None, None, None, false, false);
    let mut words = args.split_whitespace();
    while let Some(w) = words.next() {
        match w {
            "--ca" => ca = Some(words.next().ok_or("--ca needs a file")?),
            "-o" => out = Some(words.next().ok_or("-o needs a file")?),
            "-i" => head = true,
            "-q" => quiet = true,
            _ if url.is_none() && !w.starts_with('-') => url = Some(w),
            _ => return Err(String::from(USAGE)),
        }
    }
    let url = url.ok_or(USAGE)?;
    let net = arg_handle("net", 0);
    if net == 0 {
        return Err(String::from("no network: run +net fetch ..."));
    }
    ulib_http::use_rng(arg_handle("rng", 0));
    let dir = arg_handle("fs", 0);
    let pem;
    let roots = match ca {
        Some(path) => {
            pem = read_file(dir, path)?;
            Roots::Pem { pem: &pem, what: path.trim_start_matches('/') }
        }
        None => Roots::Web,
    };
    let config = tls_config(roots)?;
    let start = now_ns();
    let mut target = String::from(url);
    for _ in 0..=REDIRECTS {
        let u = parse_url(&target)?;
        let r = get(net, &config, &u)?;
        if matches!(r.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = &r.location {
                let next = redirect(&u, loc);
                if !quiet {
                    println!("fetch: {} {}: to {}", r.status, r.reason, next);
                }
                target = next;
                continue;
            }
        }
        if head && !quiet {
            println!("{}\n", r.head);
        }
        match out {
            Some(path) => write_file(dir, path, &r.body)?,
            None if !quiet => {
                let text = String::from_utf8_lossy(&r.body);
                print!("{}", text);
                if !text.ends_with('\n') {
                    println!();
                }
            }
            None => {}
        }
        let ms = (now_ns() - start) / 1_000_000;
        println!(
            "fetch: {} {} {}, {} bytes{} in {} ms",
            target,
            r.status,
            r.reason,
            r.body.len(),
            if u.tls { " over TLS" } else { "" },
            ms
        );
        return Ok(());
    }
    Err(format!("more than {} redirects", REDIRECTS))
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    if let Err(e) = run(args) {
        println!("fetch: {}", e);
    }
}
