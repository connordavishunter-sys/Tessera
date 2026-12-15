//! What every kiln program's build script does: link it as a static
//! position-independent executable at 0x400000, a page per segment
//! (`user/pie.ld`), which `make` converts to a KX image with tools/kx
//! (elf2kx) for the kernel to load.
//!
//! The programs are built for the host's own target,
//! `x86_64-unknown-linux-gnu`, without `std`: it is the stable target whose
//! prebuilt `core` uses SSE (x86_64-unknown-none is soft-float, and can't
//! be changed without building `core`). Nothing else of Linux is used:
//! the C compiler driver links them with lld, without its start files or
//! libraries, and ulib has the entry point and the memory functions. The
//! flags are here rather than in a `.cargo/config.toml`, so the host tools
//! in the same workspace (tools/kx, tools/config) link as usual.

use std::path::Path;

/// The linker script, beside this crate.
pub fn linker_script() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../pie.ld")
}

/// Link the calling package's programs for kiln. Call from its build.rs.
pub fn program() {
    let script = linker_script();
    let script = script.canonicalize().expect("user/pie.ld");
    let args = [
        "-fuse-ld=lld",
        "-nostartfiles",
        "-nostdlib",
        "-static-pie",
        "-Wl,--no-dynamic-linker",
        "-Wl,--apply-dynamic-relocs",
        "-Wl,-znorelro",
        "-Wl,-zmax-page-size=0x1000",
    ];
    for arg in args {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    println!("cargo:rustc-link-arg-bins=-Wl,-T{}", script.display());
    println!("cargo:rerun-if-changed={}", script.display());
}
