//! What every kiln program's build script does: link it as a static
//! position-independent executable at 0x400000, a page per segment
//! (`user/pie.ld`), which `make` converts to a KX image with tools/kx
//! (elf2kx) for the kernel to load; and put its KX manifest in it.
//!
//! The programs are built for the host's own target,
//! `x86_64-unknown-linux-gnu`, without `std`: it is the stable target whose
//! prebuilt `core` uses SSE (x86_64-unknown-none is soft-float, and can't
//! be changed without building `core`). Nothing else of Linux is used:
//! the C compiler driver links them with lld, without its start files or
//! libraries, and ulib has the entry point and the memory functions. The
//! flags are here rather than in a `.cargo/config.toml`, so the host tools
//! in the same workspace (tools/kx, tools/config) link as usual.
//!
//! **The manifest.** A program asks for permissions (`docs/apps.md`) in its
//! `Cargo.toml`:
//!
//! ```toml
//! [package.metadata.kiln]
//! permissions = [
//!     { name = "network", reason = "to download pages" },
//!     { name = "random" },
//! ]
//! ```
//!
//! The build script checks the list against `kx::PERMISSIONS`, encodes it
//! as a `.kx.manifest` blob and writes it into a small ELF object of one
//! section, not loaded (no `SHF_ALLOC`), which is linked into the program;
//! elf2kx copies it into the image's permission table. A program without
//! the table gets no section (elf2kx's `--no-manifest`).

use std::path::{Path, PathBuf};

/// The linker script, beside this crate.
pub fn linker_script() -> PathBuf {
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

    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let cargo_toml = Path::new(&dir).join("Cargo.toml");
    println!("cargo:rerun-if-changed={}", cargo_toml.display());
    let text = std::fs::read_to_string(&cargo_toml).expect("the package's Cargo.toml");
    match manifest(&text) {
        Ok(None) => {}
        Ok(Some(m)) => {
            let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("kx-manifest.o");
            std::fs::write(&out, object(".kx.manifest", &m.to_blob())).expect("write kx-manifest.o");
            println!("cargo:rustc-link-arg-bins={}", out.display());
        }
        Err(e) => panic!("{}: [package.metadata.kiln]: {e}", cargo_toml.display()),
    }
}

/// The KX manifest `[package.metadata.kiln]` describes, if it has one.
pub fn manifest(cargo_toml: &str) -> Result<Option<kx::Manifest>, String> {
    let doc: toml::Table = cargo_toml.parse().map_err(|e| format!("{e}"))?;
    let Some(kiln) = doc.get("package").and_then(|p| p.get("metadata")).and_then(|m| m.get("kiln")) else {
        return Ok(None);
    };
    let kiln = kiln.as_table().ok_or("not a table")?;
    if let Some(k) = kiln.keys().find(|k| *k != "permissions") {
        return Err(format!("unknown key '{k}'"));
    }
    let Some(list) = kiln.get("permissions") else { return Ok(None) };
    let list = list.as_array().ok_or("permissions is not a list")?;
    let mut wanted = Vec::new();
    for p in list {
        let p = p.as_table().ok_or("each permission is { name = \"...\", reason = \"...\" }")?;
        if let Some(k) = p.keys().find(|k| *k != "name" && *k != "reason") {
            return Err(format!("unknown key '{k}' in a permission"));
        }
        let name = p.get("name").and_then(|v| v.as_str()).ok_or("a permission without a name")?;
        let reason = match p.get("reason") {
            None => "",
            Some(v) => v.as_str().ok_or("a reason is text")?,
        };
        wanted.push((name, reason));
    }
    let mut m = kx::Manifest::default();
    m.request_all(&wanted)?;
    Ok(Some(m))
}

/// A relocatable x86_64 ELF object holding one section, `name`, of `data`:
/// not allocated, so it takes no room in the program's memory, only in its
/// ELF file, where elf2kx reads it. (ELF header, the data, the section
/// names, then three section headers: null, ours, the names.)
pub fn object(name: &str, data: &[u8]) -> Vec<u8> {
    let mut names = vec![0u8];
    let our_name = names.len() as u32;
    names.extend_from_slice(name.as_bytes());
    names.push(0);
    let strtab_name = names.len() as u32;
    names.extend_from_slice(b".shstrtab\0");
    let data_off = 64u64;
    let names_off = data_off + data.len() as u64;
    let sh_off = (names_off + names.len() as u64).div_ceil(8) * 8;

    let mut o = Vec::new();
    o.extend_from_slice(b"\x7fELF");
    o.extend_from_slice(&[2, 1, 1, 0]); // 64-bit, little-endian, version 1, System V
    o.extend_from_slice(&[0; 8]);
    o.extend_from_slice(&1u16.to_le_bytes()); // ET_REL
    o.extend_from_slice(&0x3Eu16.to_le_bytes()); // x86_64
    o.extend_from_slice(&1u32.to_le_bytes());
    o.extend_from_slice(&0u64.to_le_bytes()); // entry
    o.extend_from_slice(&0u64.to_le_bytes()); // program headers: none
    o.extend_from_slice(&sh_off.to_le_bytes());
    o.extend_from_slice(&0u32.to_le_bytes()); // flags
    o.extend_from_slice(&64u16.to_le_bytes()); // header size
    o.extend_from_slice(&0u16.to_le_bytes());
    o.extend_from_slice(&0u16.to_le_bytes());
    o.extend_from_slice(&64u16.to_le_bytes()); // section header size
    o.extend_from_slice(&3u16.to_le_bytes()); // sections
    o.extend_from_slice(&2u16.to_le_bytes()); // the names' section
    o.extend_from_slice(data);
    o.extend_from_slice(&names);
    o.resize(sh_off as usize, 0);
    let mut section = |name: u32, kind: u32, off: u64, size: u64| {
        o.extend_from_slice(&name.to_le_bytes());
        o.extend_from_slice(&kind.to_le_bytes());
        o.extend_from_slice(&0u64.to_le_bytes()); // flags: not SHF_ALLOC
        o.extend_from_slice(&0u64.to_le_bytes()); // address
        o.extend_from_slice(&off.to_le_bytes());
        o.extend_from_slice(&size.to_le_bytes());
        o.extend_from_slice(&0u32.to_le_bytes()); // link
        o.extend_from_slice(&0u32.to_le_bytes()); // info
        o.extend_from_slice(&1u64.to_le_bytes()); // alignment
        o.extend_from_slice(&0u64.to_le_bytes()); // entry size
    };
    section(0, 0, 0, 0);
    section(our_name, 1, data_off, data.len() as u64); // SHT_PROGBITS
    section(strtab_name, 3, names_off, names.len() as u64); // SHT_STRTAB
    o
}
