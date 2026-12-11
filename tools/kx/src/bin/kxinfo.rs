//! kxinfo: validate KX images and describe them, above all the authority
//! each program asks for.
//!
//!   kxinfo <program.kx>...

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: kxinfo <program.kx>...");
        std::process::exit(2);
    }
    let mut failed = false;
    for (i, f) in files.iter().enumerate() {
        if files.len() > 1 {
            println!("{}== {f}", if i > 0 { "\n" } else { "" });
        }
        let bytes = match std::fs::read(f) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("kxinfo: {f}: {e}");
                failed = true;
                continue;
            }
        };
        match abi::kx::validate(&bytes) {
            Ok(k) => print!("{}", kx::describe(&k)),
            Err(e) => {
                eprintln!("kxinfo: {f}: {}", kx::error_text(e));
                failed = true;
            }
        }
    }
    std::process::exit(failed as i32);
}
