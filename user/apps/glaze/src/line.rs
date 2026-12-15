//! Reading a command line from the console, with simple editing.

use crate::*;

/// Read a line with simple editing. Returns None if cancelled with ^C.
pub(crate) fn read_line(line: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    let mut chunk = [0u8; 32];
    loop {
        let n = console::read(&mut chunk);
        let mut echo = console::Writer::console();
        use core::fmt::Write;
        for &c in &chunk[..n] {
            match c {
                b'\n' => {
                    let _ = echo.write_str("\n");
                    echo.flush();
                    return Some(len);
                }
                8 | 0x7F => {
                    if len > 0 {
                        len -= 1;
                        let _ = echo.write_str("\x08 \x08");
                    }
                }
                3 => {
                    let _ = echo.write_str("^C\n");
                    echo.flush();
                    return None;
                }
                12 => {
                    // ^L: clear screen, redraw the prompt and line
                    echo.flush();
                    console::clear();
                    console::write(PROMPT.as_bytes());
                    console::write(&line[..len]);
                }
                0x20..=0x7E if len < line.len() => {
                    line[len] = c;
                    len += 1;
                    let _ = echo.write_char(c as char);
                }
                _ => {}
            }
        }
        echo.flush();
    }
}
