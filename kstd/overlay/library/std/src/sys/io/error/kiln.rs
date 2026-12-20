//! kiln's errors (`abi::E_*`, negative numbers) as std's `raw_os_error`: the
//! same numbers made positive (`E_NOENT`, -12, is 12).

use crate::sys::pal::abi;
use crate::fmt;
use crate::io::ErrorKind;

/// An `io::Error` for the error `code` a system call or a server returned.
pub fn from_code(code: u64) -> crate::io::Error {
    crate::io::Error::from_raw_os_error((code as i64).wrapping_neg() as i32)
}

pub fn errno() -> i32 {
    0
}

pub fn is_interrupted(_code: i32) -> bool {
    false
}

fn code(n: i32) -> u64 {
    (n as i64).wrapping_neg() as u64
}

pub fn decode_error_kind(n: i32) -> ErrorKind {
    match code(n) {
        abi::E_INVAL | abi::E_FAULT | abi::E_BADHANDLE | abi::E_PROTOCOL => ErrorKind::InvalidInput,
        abi::E_DEAD | abi::E_NOT_WAITING => ErrorKind::BrokenPipe,
        abi::E_PERM => ErrorKind::PermissionDenied,
        abi::E_TIMEOUT => ErrorKind::TimedOut,
        abi::E_NOSPACE | abi::E_FULL => ErrorKind::StorageFull,
        abi::E_UNSUPPORTED => ErrorKind::Unsupported,
        abi::E_NOENT => ErrorKind::NotFound,
        abi::E_EXIST => ErrorKind::AlreadyExists,
        abi::E_NOTEMPTY => ErrorKind::DirectoryNotEmpty,
        abi::E_LIMIT => ErrorKind::OutOfMemory,
        _ => ErrorKind::Uncategorized,
    }
}

pub fn format_error(n: i32, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let name = match code(n) {
        abi::E_INVAL => "invalid argument",
        abi::E_DEAD => "the other side is gone",
        abi::E_FAULT => "bad address",
        abi::E_PERM => "permission denied",
        abi::E_NOT_WAITING => "the caller gave up",
        abi::E_TIMEOUT => "timed out",
        abi::E_BADHANDLE => "bad handle",
        abi::E_PROTOCOL => "protocol violation",
        abi::E_NOSPACE => "no space left",
        abi::E_TRAP => "trap",
        abi::E_UNSUPPORTED => "not supported",
        abi::E_NOENT => "no such file or object",
        abi::E_EXIST => "already exists",
        abi::E_NOTEMPTY => "not empty",
        abi::E_FULL => "full",
        abi::E_IO => "input/output error",
        abi::E_LIMIT => "limit reached",
        _ => return write!(f, "kiln error {n}"),
    };
    f.write_str(name)
}
