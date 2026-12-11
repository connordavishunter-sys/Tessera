fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Static position-independent executables, which `make` converts to KX
    // images with tools/kx (elf2kx) for the kernel to load.
    println!("cargo:rustc-link-arg-bins=-T{dir}/pie.ld");
    println!("cargo:rustc-link-arg-bins=-zmax-page-size=0x1000");
    for arg in ["-pie", "--no-dynamic-linker", "--apply-dynamic-relocs", "-znorelro"] {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    println!("cargo:rerun-if-changed={dir}/pie.ld");
}
