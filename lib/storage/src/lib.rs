//! kiln's on-disk formats: the log-structured file system (`fs`) and the
//! GUID partition table it finds its partition in (`gpt`). Plain data and
//! arithmetic on blocks, so the host tests them.
#![no_std]

pub mod fs;
pub mod gpt;
