//! KX, the kiln executable format: the layout and the validation the
//! kernel runs on every image (`format`), and with the `host` feature the
//! side that writes images and converts ELF executables (`host`: elf2kx,
//! kxinfo). Both are no_std (the host side uses `alloc`), so the feature
//! can't pull std into kiln's programs when a workspace build unifies it.
#![no_std]

#[cfg(feature = "host")]
extern crate alloc;

mod format;
pub use format::*;

#[cfg(feature = "host")]
mod host;
#[cfg(feature = "host")]
pub use host::*;
