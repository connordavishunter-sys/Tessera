//! kstd's copy of the system call interface (kstd/overlay/.../pal/kiln/abi.rs,
//! which std can't get from this crate) says what this crate says: every
//! number, and the size of every structure the kernel fills in.

use std::collections::HashMap;
use std::path::Path;

fn source(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../kstd/overlay/library/std/src/sys").join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The value of a constant's expression, for the few shapes the file uses.
fn eval(e: &str) -> u64 {
    let e = e.trim();
    if let Some((a, b)) = e.split_once("<<") {
        return eval(a) << eval(b);
    }
    if let Some(n) = e.strip_suffix("as u64") {
        let n = n.trim();
        return match n.strip_suffix("i64") {
            Some(n) => n.trim().parse::<i64>().unwrap() as u64,
            None => eval(n),
        };
    }
    match e {
        "u64::MAX" => u64::MAX,
        _ => e.parse().unwrap_or_else(|_| panic!("kstd abi.rs: can't read the value {e:?}")),
    }
}

/// The `const NAME: u64 = value;` lines, by the module they are in (""
/// for the file's own level, "console" for `pub mod console { ... }`).
fn constants(text: &str) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    let mut module = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(m) = line.strip_prefix("pub mod ") {
            module = m.trim_end_matches(" {").to_string();
        } else if line == "}" {
            module.clear();
        } else if let Some(rest) = line.strip_prefix("pub const ").or_else(|| line.strip_prefix("const ")) {
            let Some((name, rest)) = rest.split_once(':') else { continue };
            let Some((ty, value)) = rest.split_once('=') else { continue };
            if ty.trim() == "u64" || ty.trim() == "usize" {
                let key = if module.is_empty() { name.to_string() } else { format!("{module}::{name}") };
                out.insert(key, eval(value.trim().trim_end_matches(';')));
            }
        }
    }
    out
}

/// The size of the `pub struct name { ... }` in `text`, as rustc would lay
/// it out (all its fields are 8-byte numbers or byte arrays).
fn struct_size(text: &str, name: &str) -> usize {
    let start = text.find(&format!("pub struct {name} {{")).unwrap_or_else(|| panic!("no struct {name}"));
    let body = &text[start..];
    let body = &body[..body.find("\n}").unwrap()];
    let mut size = 0;
    for field in body.lines().skip(1) {
        let Some((_, ty)) = field.trim().split_once(':') else { continue };
        let ty = ty.trim().trim_end_matches(',');
        size += match ty {
            "u64" | "i64" => 8,
            t if t.starts_with("[u8; ") => t[5..t.len() - 1].parse::<usize>().unwrap_or_else(|_| panic!("{t}")),
            t => panic!("{name}: a field of type {t}"),
        };
    }
    size
}

#[test]
fn numbers_agree() {
    let k = constants(&source("pal/kiln/abi.rs"));
    let want: &[(&str, u64)] = &[
        ("SYS_SEND", abi::SYS_SEND),
        ("SYS_RECV", abi::SYS_RECV),
        ("SYS_CALL", abi::SYS_CALL),
        ("SYS_YIELD", abi::SYS_YIELD),
        ("SYS_EXIT", abi::SYS_EXIT),
        ("SYS_TASK_INFO", abi::SYS_TASK_INFO),
        ("SYS_SYSINFO", abi::SYS_SYSINFO),
        ("SYS_SLEEP", abi::SYS_SLEEP),
        ("SYS_HANDLE_CLOSE", abi::SYS_HANDLE_CLOSE),
        ("SYS_HANDLE_INFO", abi::SYS_HANDLE_INFO),
        ("SYS_MEM_ALLOC", abi::SYS_MEM_ALLOC),
        ("SYS_TASK_WAIT", abi::SYS_TASK_WAIT),
        ("SYS_TASK_ARGS", abi::SYS_TASK_ARGS),
        ("SYS_HANDLE_FIND", abi::SYS_HANDLE_FIND),
        ("SYS_THREAD_CREATE", abi::SYS_THREAD_CREATE),
        ("SYS_THREAD_EXIT", abi::SYS_THREAD_EXIT),
        ("SYS_FUTEX_WAIT", abi::SYS_FUTEX_WAIT),
        ("SYS_FUTEX_WAKE", abi::SYS_FUTEX_WAKE),
        ("SYS_SET_TLS", abi::SYS_SET_TLS),
        ("E_INVAL", abi::E_INVAL),
        ("E_DEAD", abi::E_DEAD),
        ("E_FAULT", abi::E_FAULT),
        ("E_PERM", abi::E_PERM),
        ("E_NOT_WAITING", abi::E_NOT_WAITING),
        ("E_TIMEOUT", abi::E_TIMEOUT),
        ("E_BADHANDLE", abi::E_BADHANDLE),
        ("E_PROTOCOL", abi::E_PROTOCOL),
        ("E_NOSPACE", abi::E_NOSPACE),
        ("E_TRAP", abi::E_TRAP),
        ("E_UNSUPPORTED", abi::E_UNSUPPORTED),
        ("E_NOENT", abi::E_NOENT),
        ("E_EXIST", abi::E_EXIST),
        ("E_NOTEMPTY", abi::E_NOTEMPTY),
        ("E_FULL", abi::E_FULL),
        ("E_IO", abi::E_IO),
        ("E_LIMIT", abi::E_LIMIT),
        ("E_AGAIN", abi::E_AGAIN),
        ("TIMEOUT_NEVER", abi::TIMEOUT_NEVER),
        ("TASK_SELF", abi::TASK_SELF),
        ("ARGS_MAX", abi::ARGS_MAX as u64),
        ("MSG_DATA", abi::MSG_DATA as u64),
        ("MAX_THREADS", abi::MAX_THREADS as u64),
        ("THREAD_STACK_MAX_PAGES", abi::THREAD_STACK_MAX_PAGES),
        ("HEAP_MAX", abi::HEAP_MAX),
        ("console::WRITE", abi::proto::console::WRITE),
        ("console::READ", abi::proto::console::READ),
        ("pipe::DATA", abi::proto::pipe::DATA),
        ("pipe::OPEN", abi::proto::pipe::OPEN),
        ("pipe::END", abi::proto::pipe::END),
    ];
    for (name, value) in want {
        assert_eq!(k.get(*name), Some(value), "kstd's abi.rs: {name}");
    }
    // Every number the copy has is one of those checked above.
    for name in k.keys() {
        assert!(want.iter().any(|(n, _)| n == name), "kstd's abi.rs has {name}, which this test doesn't check");
    }
}

#[test]
fn structures_agree() {
    let text = source("pal/kiln/abi.rs");
    assert_eq!(struct_size(&text, "HandleInfo"), size_of::<abi::HandleInfo>());
    assert_eq!(struct_size(&text, "TaskInfo"), size_of::<abi::TaskInfo>());
    assert_eq!(struct_size(&text, "SysInfo"), size_of::<abi::SysInfo>());
    // The fields std reads: where they are, so the order is the same.
    assert_eq!(std::mem::offset_of!(abi::HandleInfo, protocol), 32);
    assert!(text.contains("pub kind: u64,\n    pub rights: u64,\n    pub badge: u64,\n    pub object: u64,\n    pub protocol: [u8; 16],"));
    assert_eq!(std::mem::offset_of!(abi::TaskInfo, name), 8);
    assert_eq!(std::mem::offset_of!(abi::TaskInfo, thread), size_of::<abi::TaskInfo>() - 8);
    assert_eq!(std::mem::offset_of!(abi::SysInfo, uptime_ns), 0);
    assert_eq!(std::mem::offset_of!(abi::SysInfo, rtc_secs), size_of::<abi::SysInfo>() - 16);
    assert_eq!(size_of::<abi::Message>(), 256);
}

#[test]
fn rng_label_agrees() {
    let k = constants(&source("random/kiln.rs"));
    assert_eq!(k.get("READ"), Some(&abi::proto::rng::READ));
}

#[test]
fn pipes_are_named_pipe() {
    // stdio opens a pipe's stream when the console handle's protocol is "pipe".
    assert_eq!(abi::proto::pipe::PROTOCOL.name, "pipe");
    assert!(source("stdio/kiln.rs").contains(r#"starts_with(b"pipe\0")"#));
}
