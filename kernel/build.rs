fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rustc-link-arg=-zmax-page-size=0x1000");
    println!("cargo:rerun-if-changed={dir}/linker.ld");
    let user = format!("{dir}/../user/target/x86_64-unknown-none/release");
    println!("cargo:rustc-env=USER_BIN_DIR={user}");
    for bin in ["console", "ping", "glaze", "filter", "wasm"] {
        println!("cargo:rerun-if-changed={user}/{bin}");
    }
}
