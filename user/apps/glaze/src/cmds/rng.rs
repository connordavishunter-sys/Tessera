//! The entropy driver: `rng`.

use crate::*;

pub(crate) fn rng(what: Option<&str>) {
    let h = handle("rng");
    let n = match what {
        Some("test") => {
            return match proto::rng::test(h) {
                Ok(text) => println!("rng: ok: {}", text),
                Err(e) => println!("rng test: {}", e.detail()),
            };
        }
        Some("crash") => return println!("rng crash: {}", proto::outcome(&proto::rng::crash(h))),
        None => 32,
        Some(w) => match w.parse::<u64>() {
            Ok(n) => n,
            Err(_) => return println!("usage: rng [n|test|crash]"),
        },
    };
    let mut buf = [0u8; MSG_DATA];
    match proto::rng::read(h, n, &mut buf) {
        Ok(got) => {
            print!("rng: {} bytes:", got);
            for b in &buf[..got] {
                print!(" {:02x}", b);
            }
            println!();
        }
        Err(e) => println!("rng {}: {}", what.unwrap_or("32"), e.detail()),
    }
}
