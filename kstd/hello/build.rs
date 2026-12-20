// How every kiln program is linked (user/build-support does the same for the
// no_std ones): a static PIE, a page per segment, at 0x400000 (user/pie.ld).
fn main() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../user/pie.ld").canonicalize().unwrap();
    for arg in [
        "-fuse-ld=lld", "-nostartfiles", "-nostdlib", "-static-pie", "-Wl,--no-dynamic-linker",
        "-Wl,--apply-dynamic-relocs", "-Wl,-znorelro", "-Wl,-zmax-page-size=0x1000",
    ] {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    println!("cargo:rustc-link-arg-bins=-Wl,-T{}", script.display());
    println!("cargo:rerun-if-changed={}", script.display());
}
