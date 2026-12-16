//! The network server: `net`.

use crate::*;
use proto::net::{ShowIp, parse_ip};

pub(crate) fn net<'a>(mut parts: impl Iterator<Item = &'a str>) {
    let h = handle("net");
    match (parts.next(), parts.next(), parts.next()) {
        (None, ..) => {
            for i in 0.. {
                match proto::net::info(h, i) {
                    Ok(t) => println!("{}", t),
                    Err(e) if e.code == E_NOENT => break,
                    Err(e) => return println!("net: {}", e.detail()),
                }
            }
        }
        (Some("resolve"), Some(name), None) => match proto::net::resolve(h, name) {
            Ok((addrs, n)) => {
                print!("{}:", name);
                for a in &addrs[..n] {
                    print!(" {}", ShowIp(*a));
                }
                println!();
            }
            Err(e) => println!("net resolve {}: {}", name, e.detail()),
        },
        // Open a connection and close it: can it be reached?
        (Some("connect"), Some(host), Some(port)) => {
            let Ok(port) = port.parse::<u16>() else { return println!("net connect: bad port '{}'", port) };
            let ip = match parse_ip(host) {
                Some(ip) => ip,
                None => match proto::net::resolve(h, host) {
                    Ok((a, n)) if n > 0 => a[0],
                    Ok(_) => return println!("net connect: {} has no address", host),
                    Err(e) => return println!("net connect {}: {}", host, e.detail()),
                },
            };
            match proto::net::connect(h, ip, port, 0) {
                Ok(c) => {
                    println!("net: connected to {}:{}", ShowIp(ip), port);
                    let _ = proto::net::close(c);
                    handle_close(c);
                }
                Err(e) => println!("net connect {}:{}: {}", ShowIp(ip), port, e.detail()),
            }
        }
        (Some("crash"), None, _) => println!("net crash: {}", proto::outcome(&proto::net::crash(h))),
        _ => println!("usage: net [resolve <name> | connect <host> <port> | crash]"),
    }
}
