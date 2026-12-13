//! abi::config: every option of kiln.kconfig, with the value .config gives
//! it (its default if .config doesn't), as a constant. `make` keeps
//! .config up to date; a plain cargo build without one gets the defaults.

use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).parent().unwrap().to_path_buf();
    println!("cargo::rerun-if-changed={}", root.join("kiln.kconfig").display());
    println!("cargo::rerun-if-changed={}", root.join(".config").display());
    let (kc, c, warnings) = kconfig::load(&root).unwrap_or_else(|e| panic!("{e}"));
    for w in warnings {
        println!("cargo::warning=.config {w} (skipped)");
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("config.rs");
    let text = kc.rust(&c);
    // Unchanged text keeps its time, so nothing rebuilds for nothing.
    if std::fs::read_to_string(&out).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&out, text).unwrap();
    }
}
