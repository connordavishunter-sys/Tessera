//! elf2kx: convert a static position-independent ELF executable to KX.
//!
//!   elf2kx <program.elf> -o <program.kx> [--stack PAGES] [--no-manifest]
//!
//! The manifest comes from the program's `.kx.manifest` section (which
//! build-support makes from `[package.metadata.kiln]` in its Cargo.toml);
//! without one, conversion fails unless `--no-manifest` is given. The result is
//! validated exactly as the kernel will validate it.

use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = kx::Options::default();
    let (mut input, mut output) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => output = it.next().cloned(),
            "--stack" => match it.next().and_then(|v| v.parse().ok()) {
                Some(n) => opts.stack_pages = n,
                None => usage(),
            },
            "--no-manifest" => opts.allow_no_manifest = true,
            s if !s.starts_with('-') && input.is_none() => input = Some(s.to_string()),
            _ => usage(),
        }
    }
    let (Some(input), Some(output)) = (input, output) else { usage() };
    let elf = std::fs::read(&input).unwrap_or_else(|e| fail(&format!("{input}: {e}")));
    let img = kx::elf2kx(&elf, &opts).unwrap_or_else(|e| fail(&format!("{input}: {e}")));
    std::fs::write(&output, &img).unwrap_or_else(|e| fail(&format!("{output}: {e}")));
}

fn usage() -> ! {
    eprintln!("usage: elf2kx <program.elf> -o <program.kx> [--stack PAGES] [--no-manifest]");
    exit(2)
}

fn fail(msg: &str) -> ! {
    eprintln!("elf2kx: {msg}");
    exit(1)
}
