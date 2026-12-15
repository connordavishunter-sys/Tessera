//! The name service: `names`.

use crate::*;

/// Look `name` up in the name server: a handle to it, and its protocol.
pub(crate) fn lookup(name: &str) -> proto::Result<(u64, u64)> {
    let (h, p) = proto::names::lookup(handle("names"), name)?;
    Ok((h, p.min(PROTOCOLS.len() as u64 - 1)))
}

pub(crate) fn names() {
    let mut i = 0;
    loop {
        let (name, p) = match proto::names::list(handle("names"), i) {
            Ok(x) => x,
            Err(e) if e.code == E_NOENT => break,
            Err(e) => return println!("names: {}", e.name()),
        };
        let proto = PROTOCOLS.get(p as usize).map_or("?", |p| p.name);
        println!(" {:<16} {}", name, proto);
        i += 1;
    }
    if i == 0 {
        println!("names: nothing is registered");
    }
}
