//! A kiln task's arguments are one string, `task_args`, that its spawner
//! gave it (glaze: what follows the program's name on the command line).
//! They are split at white space; argument 0 is the task's name.

pub use super::common::Args;
use crate::ffi::OsString;
use crate::sys::pal::abi;

pub fn args() -> Args {
    let mut info = abi::TaskInfo::default();
    abi::syscall(abi::SYS_TASK_INFO, abi::TASK_SELF, &mut info as *mut _ as u64);
    let name = info.name.split(|&b| b == 0).next().unwrap_or(&[]);

    let mut buf = [0u8; abi::ARGS_MAX];
    let n = abi::syscall(abi::SYS_TASK_ARGS, buf.as_mut_ptr() as u64, buf.len() as u64);
    let text = if abi::is_err(n) { &[][..] } else { &buf[..(n as usize).min(buf.len())] };

    let os = |b: &[u8]| OsString::from(String::from_utf8_lossy(b).into_owned());
    let mut v = vec![os(name)];
    v.extend(text.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).map(os));
    Args::new(v)
}
