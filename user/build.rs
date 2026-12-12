use std::path::Path;
use std::process::Command;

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
    uacpi(&dir);
}

/// The ACPI server links uACPI (third_party/uacpi, C) and its glue
/// (acpi/glue.c), built here with clang for kiln's user space: freestanding,
/// position independent, no SSE (the kernel doesn't save those registers),
/// no red zone.
fn uacpi(dir: &str) {
    let out = std::env::var("OUT_DIR").unwrap();
    let uacpi = Path::new(dir).join("../third_party/uacpi");
    let mut sources: Vec<_> = std::fs::read_dir(uacpi.join("source"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "c"))
        .collect();
    sources.sort();
    sources.push(Path::new(dir).join("acpi/glue.c"));
    let mut objects = Vec::new();
    for src in &sources {
        let obj = Path::new(&out).join(src.file_stem().unwrap()).with_extension("o");
        let ok = Command::new("clang")
            .args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fno-builtin", "-nostdlib", "-fPIE"])
            .args(["-mno-red-zone", "-mgeneral-regs-only", "-fno-stack-protector", "-O2", "-std=c11"])
            .args(["-Wall", "-Wextra", "-Wno-unused-parameter", "-DUACPI_USE_BUILTIN_STRING", "-DUACPI_SIZED_FREES"])
            .arg("-I")
            .arg(uacpi.join("include"))
            .arg("-c")
            .arg(src)
            .arg("-o")
            .arg(&obj)
            .status()
            .expect("clang is needed to build uACPI")
            .success();
        assert!(ok, "compiling {} failed", src.display());
        objects.push(obj);
    }
    let lib = Path::new(&out).join("libkilnacpi.a");
    let _ = std::fs::remove_file(&lib);
    let ok = Command::new("llvm-ar").arg("rcs").arg(&lib).args(&objects).status().expect("llvm-ar").success();
    assert!(ok, "llvm-ar failed");
    println!("cargo:rustc-link-arg-bin=acpi={}", lib.display());
    println!("cargo:rerun-if-changed={}", uacpi.join("source").display());
    println!("cargo:rerun-if-changed={}", uacpi.join("include").display());
    println!("cargo:rerun-if-changed={dir}/acpi");
}
