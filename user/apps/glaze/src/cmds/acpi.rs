//! The ACPI server: `acpi`, `poweroff`.

use crate::*;

/// Power off through the ACPI server (the firmware's \_S5); if it can't,
/// through the console and the kernel, which know only QEMU's sleep type.
pub(crate) fn poweroff() {
    let e = proto::acpi::poweroff(handle("acpi"));
    println!("poweroff: the ACPI server couldn't ({}), asking the kernel", e.name());
    let r = console::poweroff();
    if r == E_UNSUPPORTED {
        println!("poweroff failed: the kernel knows only QEMU's sleep type");
    } else {
        println!("poweroff failed (error {})", r as i64);
    }
}

pub(crate) fn acpi(what: Option<&str>) {
    let h = handle("acpi");
    if what == Some("check") {
        match proto::acpi::check(h) {
            Ok(text) => println!("{}", text),
            Err(e) if !e.why.is_empty() => println!("{} (FAILED)", e.why),
            Err(e) => println!("acpi check: {}", e.name()),
        }
        return;
    }
    report("acpi", |n| proto::acpi::list(h, n));
}
