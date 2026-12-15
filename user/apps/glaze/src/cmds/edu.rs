//! The edu driver: `edu`.

use crate::*;

pub(crate) fn edu(what: Option<&str>) {
    let h = handle("edu");
    if what == Some("crash") {
        return println!("edu crash: {}", proto::outcome(&proto::edu::crash(h)));
    }
    match proto::edu::test(h) {
        Ok(text) => println!("edu: ok: {}", text),
        Err(e) => println!("edu: {}", e.detail()),
    }
}
