fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // KILN_PIE=1 builds static position-independent executables for KX
    // (`make kx`); otherwise fixed-address ELF files, as the kernel loads.
    let pie = std::env::var("KILN_PIE").is_ok_and(|v| v == "1");
    let script = if pie { "pie.ld" } else { "user.ld" };
    println!("cargo:rustc-link-arg-bins=-T{dir}/{script}");
    println!("cargo:rustc-link-arg-bins=-zmax-page-size=0x1000");
    if pie {
        for arg in ["-pie", "--no-dynamic-linker", "--apply-dynamic-relocs", "-znorelro"] {
            println!("cargo:rustc-link-arg-bins={arg}");
        }
    }
    println!("cargo:rerun-if-changed={dir}/{script}");
    println!("cargo:rerun-if-env-changed=KILN_PIE");
}
