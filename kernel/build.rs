fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // User mode (arch/um) is an ordinary Linux program, linked as one.
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() != "none" {
        return;
    }
    let ld = format!("{dir}/src/arch/x86_64/linker.ld");
    println!("cargo:rustc-link-arg=-T{ld}");
    println!("cargo:rustc-link-arg=-zmax-page-size=0x1000");
    println!("cargo:rerun-if-changed={ld}");
    // The boot programs are not embedded: the loader reads them from the
    // ESP and passes them in BootInfo as modules.
}
