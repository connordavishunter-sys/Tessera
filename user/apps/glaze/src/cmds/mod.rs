//! glaze's commands for the kernel and each service, a file each, and what
//! they share.

mod acpi;
mod disk;
mod edu;
mod display;
mod events;
mod frames;
mod handles;
mod input;
mod jobs;
mod kernel;
mod names;
mod net;
mod pci;
mod perms;
mod ping;
mod rng;
mod shm;
mod time;
mod trace;
mod usb;
mod wasm;

pub(crate) use acpi::*;
pub(crate) use disk::*;
pub(crate) use edu::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use frames::*;
pub(crate) use handles::*;
pub(crate) use input::*;
pub(crate) use jobs::*;
pub(crate) use kernel::*;
pub(crate) use names::*;
pub(crate) use net::*;
pub(crate) use pci::*;
pub(crate) use perms::*;
pub(crate) use ping::*;
pub(crate) use rng::*;
pub(crate) use shm::*;
pub(crate) use time::*;
pub(crate) use trace::*;
pub(crate) use usb::*;
pub(crate) use wasm::*;

use crate::*;

/// Whole milliseconds since `t0` (from `now_ns`).
pub(crate) fn ms_since(t0: u64) -> u64 {
    (now_ns() - t0) / 1_000_000
}

/// Print a server's report, line by line, with `list` (`usb::list`...).
/// Whether there was a line; an error from the kernel is printed.
pub(crate) fn report(name: &str, list: impl Fn(u64) -> proto::Result<proto::Text>) -> bool {
    for n in 0.. {
        match list(n) {
            Ok(line) => println!("{}", line),
            // The kernel's error, not the server's "past the last line".
            Err(e) if !e.server => {
                println!("{}: {}", name, e.name());
                return true;
            }
            Err(_) => return n > 0,
        }
    }
    true
}

pub(crate) fn task_name(tid: u8) -> [u8; 16] {
    let mut t = TaskInfo::default();
    task_info(tid as u64, &mut t);
    t.name
}

pub(crate) fn name_str(n: &[u8; 16]) -> &str {
    let len = n.iter().position(|&c| c == 0).unwrap_or(16);
    core::str::from_utf8(&n[..len]).unwrap_or("?")
}
