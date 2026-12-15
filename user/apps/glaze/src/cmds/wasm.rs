//! wasm: run WebAssembly modules in the wasm runtime server.

use crate::*;

/// Modules glaze carries (assembled from user/apps/wasm/samples/*.wat by tools/wat2wasm.py).
pub(crate) const WASM_MODULES: [(&str, &[u8], &str); 5] = [
    ("hello", include_bytes!("../../../wasm/samples/hello.wasm"), "prints a greeting"),
    ("fib", include_bytes!("../../../wasm/samples/fib.wasm"), "fib <n>: the n-th Fibonacci number, recursively"),
    ("primes", include_bytes!("../../../wasm/samples/primes.wasm"), "primes [n]: prints the primes below n, returns the count"),
    ("traps", include_bytes!("../../../wasm/samples/traps.wasm"), "oob, unreachable, div0, spin, deep, grow: ways to fail"),
    ("ops", include_bytes!("../../../wasm/samples/ops.wasm"), "374 integer operations checked against V8's answers (0: all match)"),
];

pub(crate) fn wasm(mut args: core::str::SplitWhitespace) {
    match args.next() {
        None | Some("list") => {
            for (name, bytes, what) in WASM_MODULES {
                println!("  {:<7} {:>4} bytes  {}", name, bytes.len(), what);
            }
        }
        Some("run") => {
            let Some(target) = args.next() else {
                println!("usage: wasm run <module>[.<function>] [args...] [fuel=n]");
                return;
            };
            let (module, func) = target.split_once('.').unwrap_or((target, ""));
            let Some(&(_, bytes, _)) = WASM_MODULES.iter().find(|m| m.0 == module) else {
                println!("wasm: no module '{}' (try 'wasm list')", module);
                return;
            };
            if wasm_send(bytes) {
                wasm_call(func, args);
            }
        }
        Some("load") => wasm_load(),
        Some("call") => {
            let mut rest = args.clone();
            let func = match rest.next() {
                Some(f) if f.parse::<i64>().is_err() && !f.starts_with("fuel=") => {
                    args.next();
                    f
                }
                _ => "",
            };
            wasm_call(func, args);
        }
        Some(other) => println!("wasm: unknown subcommand '{}' (list, run, load, call)", other),
    }
}

/// Send a module to the wasm server: BEGIN, then CHUNKs.
pub(crate) fn wasm_send(bytes: &[u8]) -> bool {
    let h = handle("wasm");
    if let Err(e) = proto::wasm::begin(h) {
        println!("wasm: BEGIN: {}", e.name());
        return false;
    }
    for chunk in bytes.chunks(MSG_DATA) {
        if let Err(e) = proto::wasm::chunk(h, chunk) {
            println!("wasm: {}: {}", e.name(), e.why);
            return false;
        }
    }
    true
}

/// RUN `func` (empty: main) of the module the server has, with integer
/// arguments and `fuel=n`. What the module prints goes to my output (so a
/// module can feed a pipeline); the result goes to the console.
pub(crate) fn wasm_call(func: &str, args: core::str::SplitWhitespace) {
    let (mut fuel, mut values, mut n) = (0, [0u64; 3], 0);
    for a in args {
        if let Some(f) = a.strip_prefix("fuel=").and_then(|f| f.parse().ok()) {
            fuel = f;
        } else if let Ok(v) = a.parse::<i64>() {
            if n == 3 {
                println!("wasm: at most three arguments");
                return;
            }
            values[n] = v as u64;
            n += 1;
        } else {
            println!("wasm: '{}' is not a number", a);
            return;
        }
    }
    // The server gets a copy of my output handle without POWER or WIRE: it
    // may only write.
    let out = output_copy();
    let r = proto::wasm::run(handle("wasm"), func, &values[..n], fuel, if is_err(out) { 0 } else { out });
    if !is_err(out) {
        handle_close(out);
    }
    let name = if func.is_empty() { "main" } else { func };
    let mut w = console::Writer::console();
    use core::fmt::Write;
    match r {
        Err(e) => {
            let _ = writeln!(w, "wasm: {}: {} ({})", name, e.why, e.name());
        }
        Ok(proto::wasm::Ran { result: Some((v, ty)), fuel }) => {
            let v = if ty == 0x7F { v as u32 as i32 as i64 } else { v as i64 };
            let _ = writeln!(w, "wasm: {} returned {} ({} instructions)", name, v, fuel);
        }
        Ok(ran) => {
            let _ = writeln!(w, "wasm: {} done ({} instructions)", name, ran.fuel);
        }
    }
    w.flush();
}

/// `wasm load`: read a module as base64 from the console, up to an empty
/// line, and send it to the wasm server as it comes.
pub(crate) fn wasm_load() {
    console::write(b"(paste the module as base64, then an empty line; ^C cancels)\n");
    if let Err(e) = proto::wasm::begin(handle("wasm")) {
        println!("wasm: BEGIN: {}", e.name());
        return;
    }
    let mut chunk = Chunk { data: [0; MSG_DATA], len: 0 };
    let (mut acc, mut nbits, mut total) = (0u32, 0, 0usize);
    let mut last_newline = true;
    let mut buf = [0u8; 32];
    let mut failed = false;
    'read: loop {
        let n = console::read(&mut buf);
        for &c in &buf[..n] {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'\n' if last_newline => break 'read,
                b'\n' => {
                    last_newline = true;
                    continue;
                }
                3 => {
                    console::write(b"^C\n");
                    return;
                }
                _ => continue, // '=' padding, spaces
            };
            last_newline = false;
            acc = acc << 6 | v as u32;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                total += 1;
                if failed {
                    continue; // read the rest of the paste, but send nothing
                }
                chunk.data[chunk.len] = (acc >> nbits) as u8;
                chunk.len += 1;
                if chunk.len == MSG_DATA {
                    failed = !wasm_chunk(&mut chunk);
                }
            }
        }
    }
    if chunk.len > 0 && !failed {
        failed = !wasm_chunk(&mut chunk);
    }
    if !failed {
        println!("wasm: sent {} bytes; 'wasm call [function] [args]' runs it", total);
    }
}

/// Bytes of a module on their way to the wasm server.
pub(crate) struct Chunk {
    data: [u8; MSG_DATA],
    len: usize,
}

pub(crate) fn wasm_chunk(chunk: &mut Chunk) -> bool {
    let r = proto::wasm::chunk(handle("wasm"), &chunk.data[..chunk.len]);
    chunk.len = 0;
    if let Err(e) = &r {
        println!("wasm: {}: {}", e.name(), e.why);
    }
    r.is_ok()
}
