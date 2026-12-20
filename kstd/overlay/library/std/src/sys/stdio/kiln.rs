//! Standard input and output are the task's handle called `console`: the
//! console server, or, in a pipeline (`run prog | upper`), the first filter.
//! Standard error goes to the same place.

use crate::io::{self, BorrowedCursor, IoSlice};
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sys::pal::abi::{self, Message, console, pipe};
use crate::sys::io::from_code;

const UNSET: u64 = u64::MAX;
static CONSOLE: AtomicU64 = AtomicU64::new(UNSET);

/// My `console` handle (0: none). A pipe's writers open the stream first.
fn console_handle() -> u64 {
    let h = CONSOLE.load(Ordering::Relaxed);
    if h != UNSET {
        return h;
    }
    let h = abi::handle("console");
    if h != 0 {
        let mut info = abi::HandleInfo::default();
        if abi::syscall(abi::SYS_HANDLE_INFO, h, &mut info as *mut _ as u64) == 0
            && info.protocol.starts_with(b"pipe\0")
        {
            let mut m = Message::new(pipe::OPEN);
            abi::call(h, &mut m);
        }
    }
    CONSOLE.store(h, Ordering::Relaxed);
    h
}

pub struct Stdin;
pub struct Stdout;
pub type Stderr = Stdout;

impl Stdin {
    pub const fn new() -> Stdin {
        Stdin
    }
}

impl io::Read for Stdin {
    /// At least a byte, once there is one; 0 at the end of the input.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let h = console_handle();
        if h == 0 || buf.is_empty() {
            return Ok(0);
        }
        let mut m = Message::new(console::READ);
        m.args[0] = buf.len().min(abi::MSG_DATA) as u64;
        match abi::call(h, &mut m) {
            0 => {
                let n = m.bytes().len().min(buf.len());
                buf[..n].copy_from_slice(&m.bytes()[..n]);
                Ok(n)
            }
            e => Err(from_code(e)),
        }
    }

    fn read_buf(&mut self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let n = io::default_read_buf(|b| self.read(b), cursor.reborrow())?;
        let _ = n;
        Ok(())
    }
}

impl Stdout {
    pub const fn new() -> Stdout {
        Stdout
    }
}

impl io::Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let h = console_handle();
        if h == 0 {
            return Ok(buf.len()); // nowhere to write: as if to /dev/null
        }
        for chunk in buf.chunks(abi::MSG_DATA) {
            let mut m = Message::new(console::WRITE);
            m.set_bytes(chunk);
            match abi::call(h, &mut m) {
                0 => {}
                e => return Err(from_code(e)),
            }
        }
        Ok(buf.len())
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        let mut total = 0;
        for b in bufs {
            total += self.write(b)?;
        }
        Ok(total)
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        true
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub const STDIN_BUF_SIZE: usize = crate::sys::io::DEFAULT_BUF_SIZE;

pub fn is_ebadf(_err: &io::Error) -> bool {
    false
}

pub fn panic_output() -> Option<impl io::Write> {
    Some(Stdout)
}
