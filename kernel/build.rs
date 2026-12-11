fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-zmax-page-size=0x1000");
    println!("cargo:rerun-if-changed={dir}/linker.ld");
    // The user programs as KX images, made by `make user`.
    let kx = format!("{dir}/../build/kx");
    println!("cargo:rustc-env=USER_KX_DIR={kx}");
    for bin in ["console", "ping", "glaze", "filter", "wasm"] {
        println!("cargo:rerun-if-changed={kx}/{bin}.kx");
    }
}
