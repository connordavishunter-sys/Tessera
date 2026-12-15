//! KX, the kiln executable format: the layout and the validation the
//! kernel runs on every image (`format`, no_std), and with the `std`
//! feature the host side that writes images and converts ELF executables
//! (`host`: elf2kx, kxinfo).
#![cfg_attr(not(feature = "std"), no_std)]

mod format;
pub use format::*;

#[cfg(feature = "std")]
mod host;
#[cfg(feature = "std")]
pub use host::*;
