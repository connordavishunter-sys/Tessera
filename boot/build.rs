fn main() {
    // The loader embeds nothing: the kernel and the boot programs are files
    // on the ESP (\kiln\kernel.elf, \kiln\*.kx).
    println!("cargo:rerun-if-changed=build.rs");
}
