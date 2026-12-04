fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let kernel = format!("{dir}/../kernel/target/x86_64-unknown-none/release/kernel");
    println!("cargo:rustc-env=KERNEL_ELF={kernel}");
    println!("cargo:rerun-if-changed={kernel}");
}
