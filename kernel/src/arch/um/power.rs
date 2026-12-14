//! Reset and power-off for user mode: the process ends, or starts over.

use super::{boot, uart};

/// Boot again from the start: the same program, with the same arguments.
pub fn reset() -> ! {
    kprintln!("kiln: reset: starting over (exec)");
    uart::restore_terminal();
    boot::reexec()
}

/// Power off: the process exits (status 0).
pub fn power_off() -> u64 {
    kprintln!("kiln: powering off (the process exits)");
    off_now()
}

pub fn off_now() -> ! {
    boot::exit(0)
}
