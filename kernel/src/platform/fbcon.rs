//! The kernel's log on the framebuffer, for machines without a serial port.
//!
//! Every kernel log line goes into a grid of character cells. Until the
//! console task maps the framebuffer, each change is drawn at once; after
//! that the screen is the console's, and lines only go into the grid. A
//! panic takes the screen back: it redraws the whole grid (the boot log and
//! everything since), then the panic message in red.
//!
//! The loader maps the framebuffer at `FB_KERNEL_VIRT` (write-combining once
//! the PAT is set), so this works from the kernel's first line on. Drawing
//! never reads the framebuffer: on real hardware it is video memory across
//! PCIe, and reads from it are very slow.

use crate::KCell;
use abi::{FB_KERNEL_VIRT, Framebuffer, PixelFormat};

#[path = "../../../user/drivers/console/src/font.rs"]
mod font;
use font::{FIRST, GLYPHS, LAST};

const CW: usize = 8;
const CH: usize = 16;
const MAX_COLS: usize = 480;
const MAX_ROWS: usize = 135;
const BG: u32 = 0x101820;
const LOG: u8 = 0;
#[cfg_attr(target_os = "linux", allow(dead_code))]
const PANIC: u8 = 1;
const COLORS: [u32; 2] = [0xC8C8C8, 0xF14C4C];

struct Con {
    /// None: no framebuffer.
    base: Option<*mut u32>,
    stride: usize,
    bgr: bool,
    cols: usize,
    rows: usize,
    cx: usize,
    cy: usize,
    /// Draw changes as they happen (false while the console task owns the screen).
    live: bool,
    color: u8,
    /// colour << 8 | character, per cell; 0 is a blank (so this is in .bss).
    cells: [u16; MAX_COLS * MAX_ROWS],
}

static CON: KCell<Con> = KCell::new(Con {
    base: None,
    stride: 0,
    bgr: false,
    cols: 0,
    rows: 0,
    cx: 0,
    cy: 0,
    live: false,
    color: LOG,
    cells: [0; MAX_COLS * MAX_ROWS],
});

/// Start drawing the log on `fb` (as the loader mapped it), from a clear screen.
pub fn init(fb: &Framebuffer) {
    let c = CON.get();
    if fb.width < CW as u32 || fb.height < CH as u32 {
        return;
    }
    c.base = Some((FB_KERNEL_VIRT + fb.phys % 4096) as *mut u32);
    c.stride = fb.stride as usize;
    c.bgr = fb.format == PixelFormat::Bgr;
    c.cols = (fb.width as usize / CW).min(MAX_COLS);
    c.rows = (fb.height as usize / CH).min(MAX_ROWS);
    c.live = true;
    c.redraw_all();
}

/// A 24x24 square in slot `n` of the top row (boot progress; see the loader).
pub fn progress_square(fb: &Framebuffer, n: u64, rgb: u32) {
    let px = if fb.format == PixelFormat::Bgr {
        rgb
    } else {
        (rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16 & 0xFF)
    };
    let x0 = 8 + n * 32;
    if x0 + 24 > fb.width as u64 || fb.height < 32 {
        return;
    }
    let base = (FB_KERNEL_VIRT + fb.phys % 4096) as *mut u32;
    for y in 8..32u64 {
        for x in x0..x0 + 24 {
            unsafe { base.add((y * fb.stride as u64 + x) as usize).write_volatile(px) };
        }
    }
}

/// The console task has the screen now: keep the log, stop drawing it.
pub fn release() {
    CON.get().live = false;
}

/// For the panic handler: take the screen back, show the log so far, and
/// draw what follows in red.
#[cfg_attr(target_os = "linux", allow(dead_code))] // the panic handler's
pub fn take_over() {
    let c = CON.get();
    c.color = PANIC;
    if c.base.is_some() && !c.live {
        c.live = true;
        c.redraw_all();
    }
}

pub fn write(s: &str) {
    let c = CON.get();
    if c.base.is_none() {
        return;
    }
    for b in s.bytes() {
        c.put(b);
    }
}

impl Con {
    fn pixel(&self, rgb: u32) -> u32 {
        if self.bgr {
            rgb
        } else {
            let (r, g, b) = (rgb >> 16 & 0xFF, rgb >> 8 & 0xFF, rgb & 0xFF);
            b << 16 | g << 8 | r
        }
    }

    fn draw_cell(&self, x: usize, y: usize) {
        let Some(base) = self.base else { return };
        let cell = self.cells[y * self.cols + x];
        let ch = cell as u8;
        let glyph = if (FIRST..=LAST).contains(&ch) { GLYPHS[(ch - FIRST) as usize] } else { [0; 16] };
        let (fg, bg) = (self.pixel(COLORS[(cell >> 8) as usize & 1]), self.pixel(BG));
        for (row, bits) in glyph.iter().enumerate() {
            let p = unsafe { base.add((y * CH + row) * self.stride + x * CW) };
            for i in 0..CW {
                let v = if bits & (0x80 >> i) != 0 { fg } else { bg };
                unsafe { p.add(i).write_volatile(v) };
            }
        }
    }

    /// Clear the screen (including the margins the grid doesn't cover) and
    /// draw every cell.
    fn redraw_all(&self) {
        let Some(base) = self.base else { return };
        let bg = self.pixel(BG);
        for y in 0..self.rows * CH {
            let row = unsafe { base.add(y * self.stride) };
            for x in 0..self.cols * CW {
                unsafe { row.add(x).write_volatile(bg) };
            }
        }
        for y in 0..self.rows {
            for x in 0..self.cols {
                if self.cells[y * self.cols + x] != 0 {
                    self.draw_cell(x, y);
                }
            }
        }
    }

    fn newline(&mut self) {
        self.cx = 0;
        self.cy += 1;
        if self.cy < self.rows {
            return;
        }
        // Scroll: move the grid up a line, redrawing only the cells that change.
        let cols = self.cols;
        for y in 0..self.rows - 1 {
            for x in 0..cols {
                let below = self.cells[(y + 1) * cols + x];
                if self.cells[y * cols + x] != below {
                    self.cells[y * cols + x] = below;
                    if self.live {
                        self.draw_cell(x, y);
                    }
                }
            }
        }
        self.cy = self.rows - 1;
        for x in 0..cols {
            if self.cells[self.cy * cols + x] != 0 {
                self.cells[self.cy * cols + x] = 0;
                if self.live {
                    self.draw_cell(x, self.cy);
                }
            }
        }
    }

    fn put(&mut self, b: u8) {
        match b {
            b'\n' => self.newline(),
            b'\r' => self.cx = 0,
            b'\t' => {
                for _ in 0..(4 - self.cx % 4) {
                    self.put(b' ');
                }
            }
            0x20..=0x7E => {
                self.cells[self.cy * self.cols + self.cx] = (self.color as u16) << 8 | b as u16;
                if self.live {
                    self.draw_cell(self.cx, self.cy);
                }
                self.cx += 1;
                if self.cx == self.cols {
                    self.newline();
                }
            }
            _ => {}
        }
    }
}
