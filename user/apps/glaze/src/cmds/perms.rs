//! `perms`: the permissions the shell has allowed installed apps
//! (`/disk/var/grants/<package>`, a line `<program> <permission>` each,
//! `docs/apps.md`), and taking them back.

use crate::*;
use ulib::alloc::format;
use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;

const GRANTS: &str = "/disk/var/grants";

fn read_text(path: &str) -> Option<String> {
    let (h, st) = open(path, false, 0).ok()?;
    let mut data = Vec::new();
    let mut buf = [0u8; MSG_DATA];
    let mut off = 0u64;
    while off < st.size {
        match proto::fs::read(h, off, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                off += n as u64;
            }
        }
    }
    handle_close(h);
    String::from_utf8(data).ok()
}

fn write_text(path: &str, text: &str) -> proto::Result<()> {
    let (h, _) = open(path, true, proto::fs::CREATE | proto::fs::TRUNC)?;
    let r = text.as_bytes().chunks(MSG_DATA).enumerate().try_for_each(|(i, c)| proto::fs::write(h, (i * MSG_DATA) as u64, c));
    handle_close(h);
    r
}

fn show(package: &str, text: &str) {
    println!("{}:", package);
    for l in text.lines().filter(|l| l.contains(' ')) {
        println!("  {}", l.replacen(' ', " may use ", 1));
    }
}

/// `perms` (every package with grants), `perms <package>`, and `perms
/// <package> revoke <permission>|all`.
pub(crate) fn perms<'a>(mut parts: impl Iterator<Item = &'a str>) {
    if handle("diskfs") == 0 {
        return println!("perms: there is no /disk");
    }
    let Some(package) = parts.next() else {
        let mut any = false;
        let (h, _) = match open(GRANTS, false, 0) {
            Ok(x) => x,
            Err(_) => return println!("perms: nothing has been allowed yet"),
        };
        let mut names = Vec::new();
        for i in 0.. {
            match proto::fs::list(h, i) {
                Ok((_, name)) => names.push(String::from(name.as_str())),
                Err(_) => break,
            }
        }
        handle_close(h);
        for n in names {
            if let Some(t) = read_text(&format!("{}/{}", GRANTS, n)) {
                show(&n, &t);
                any = true;
            }
        }
        if !any {
            println!("perms: nothing has been allowed yet");
        }
        return;
    };
    let path = format!("{}/{}", GRANTS, package);
    let Some(text) = read_text(&path) else { return println!("perms: {} has been allowed nothing", package) };
    match (parts.next(), parts.next()) {
        (None, _) => show(package, &text),
        (Some("revoke"), Some(what)) => {
            if what != "all" && kx::permission_id(what).is_none() {
                return println!("perms: {} isn't a permission (network, documents, disk, start-programs, power, clock, random)", what);
            }
            let (keep, gone): (Vec<&str>, Vec<&str>) = text.lines().filter(|l| l.contains(' ')).partition(|l| what != "all" && l.split_once(' ').map(|(_, n)| n.trim()) != Some(what));
            if gone.is_empty() {
                return println!("perms: {} wasn't allowed {}", package, what);
            }
            let r = if keep.is_empty() {
                let (h, rest) = resolve(&path);
                proto::fs::unlink(h, rest)
            } else {
                write_text(&path, &keep.iter().map(|l| format!("{}\n", l)).collect::<String>())
            };
            match r {
                Ok(()) => println!("perms: took back {} from {}; it asks again at its next start", what, package),
                Err(e) => fs_err("perms", &path, e),
            }
        }
        _ => println!("usage: perms [<package> [revoke <permission>|all]]"),
    }
}
