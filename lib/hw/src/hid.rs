//! HID report descriptors: where a pointing device puts its buttons, X, Y
//! and wheel in the reports it sends, and decoding those reports.
//!
//! A boot-protocol mouse sends a fixed 3-byte report; anything else (QEMU's
//! `usb-tablet`, most real mice in report protocol) describes its reports
//! with a descriptor. This reads the parts a pointer needs: short items,
//! the global state (usage page, logical range, report size, count and
//! ID, push and pop), local usages and usage ranges, and Input items.
//! Output and Feature reports, and long items, are skipped.

/// One value in a report: `size` bits at bit `bit`, from `min` to `max`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Field {
    pub bit: u16,
    pub size: u8,
    pub min: i32,
    pub max: i32,
}

impl Field {
    /// Its value in `r` (the report without its ID byte); `None` if `r`
    /// is too short. Signed if its range goes below 0.
    pub fn get(&self, r: &[u8]) -> Option<i32> {
        let (bit, size) = (self.bit as usize, self.size as usize);
        if size == 0 || size > 32 || bit + size > r.len() * 8 {
            return None;
        }
        let mut v: u64 = 0;
        for i in 0..size {
            let b = bit + i;
            v |= (((r[b / 8] >> (b % 8)) & 1) as u64) << i;
        }
        if self.min < 0 && size < 64 && v & (1 << (size - 1)) != 0 {
            v |= !0u64 << size; // sign-extend
        }
        Some(v as i64 as i32)
    }
}

/// Where a pointer's report keeps what it says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    /// The report's ID (its first byte), 0 if reports have none.
    pub report_id: u8,
    /// The first button's bit, and how many buttons (one bit each).
    pub buttons: Option<(u16, u8)>,
    pub x: Field,
    pub y: Field,
    pub wheel: Option<Field>,
    /// X and Y are positions (a tablet), not motion (a mouse).
    pub absolute: bool,
}

/// What one report says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Bit n: button n + 1 is down.
    pub buttons: u32,
    pub x: i32,
    pub y: i32,
    pub wheel: i32,
}

impl Pointer {
    /// A boot-protocol mouse: buttons, then X and Y motion, a byte each.
    pub const BOOT_MOUSE: Pointer = Pointer {
        report_id: 0,
        buttons: Some((0, 3)),
        x: Field { bit: 8, size: 8, min: -127, max: 127 },
        y: Field { bit: 16, size: 8, min: -127, max: 127 },
        wheel: None,
        absolute: false,
    };

    /// Decode report `r` as received (with its ID byte, if it has one).
    /// `None` if it is another report (another ID) or too short.
    pub fn decode(&self, r: &[u8]) -> Option<State> {
        let r = if self.report_id != 0 {
            match r.split_first() {
                Some((&id, rest)) if id == self.report_id => rest,
                _ => return None,
            }
        } else {
            r
        };
        let mut s = State { x: self.x.get(r)?, y: self.y.get(r)?, ..State::default() };
        if let Some((bit, n)) = self.buttons {
            for i in 0..n.min(32) {
                let f = Field { bit: bit + i as u16, size: 1, min: 0, max: 1 };
                if f.get(r)? != 0 {
                    s.buttons |= 1 << i;
                }
            }
        }
        if let Some(w) = self.wheel {
            s.wheel = w.get(r)?;
        }
        Some(s)
    }
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u16,
    min: i32,
    max: i32,
    /// The logical maximum's raw value and size in bytes: 0..255 is often
    /// written as one byte, 0xFF, which read as signed is -1.
    max_raw: u32,
    max_bytes: u8,
    size: u8,
    count: u16,
    id: u8,
}

impl Globals {
    fn max(&self) -> i32 {
        if self.max < self.min && self.max_bytes < 4 { self.max_raw as i32 } else { self.max }
    }
}

const PAGE_DESKTOP: u16 = 0x01;
const PAGE_BUTTON: u16 = 0x09;
const USAGE_X: u32 = 0x30;
const USAGE_Y: u32 = 0x31;
const USAGE_WHEEL: u32 = 0x38;
const MAX_USAGES: usize = 16;

/// The pointer a report descriptor describes: the first report with both
/// an X and a Y (with the buttons and wheel in that report). `None` if it
/// has none (a keyboard), or the descriptor is malformed.
pub fn parse_pointer(d: &[u8]) -> Option<Pointer> {
    let mut g = Globals::default();
    let mut stack = [Globals::default(); 4];
    let mut depth = 0;
    // Local usages: (page << 16 | usage) when given with a page, else the usage.
    let mut usages = [0u32; MAX_USAGES];
    let mut nusages = 0;
    let mut range: Option<(u32, u32)> = None;
    // Bits so far, per report ID.
    let mut offset = [0u16; 256];
    // The report being looked at: its ID once it has an input field.
    let mut p = Pointer::default();
    let mut started = false;
    let (mut have_x, mut have_y) = (false, false);
    let mut i = 0;
    while i < d.len() {
        let b = d[i];
        if b == 0xFE {
            // A long item: its data size is the next byte.
            let len = *d.get(i + 1)? as usize;
            i += 3 + len;
            continue;
        }
        let size = [0, 1, 2, 4][(b & 3) as usize];
        let (kind, tag) = ((b >> 2) & 3, b >> 4);
        let data = d.get(i + 1..i + 1 + size)?;
        let mut u: u32 = 0;
        for (k, &x) in data.iter().enumerate() {
            u |= (x as u32) << (8 * k);
        }
        let s: i32 = match size {
            0 => 0,
            1 => u as u8 as i8 as i32,
            2 => u as u16 as i16 as i32,
            _ => u as i32,
        };
        i += 1 + size;
        match (kind, tag) {
            // Global items.
            (1, 0) => g.page = u as u16,
            (1, 1) => g.min = s,
            (1, 2) => (g.max, g.max_raw, g.max_bytes) = (s, u, size as u8),
            (1, 7) => g.size = u.min(32) as u8,
            (1, 8) => g.id = u as u8,
            (1, 9) => g.count = u as u16,
            (1, 10) => {
                *stack.get_mut(depth)? = g;
                depth += 1;
            }
            (1, 11) => {
                depth = depth.checked_sub(1)?;
                g = stack[depth];
            }
            // Local items.
            (2, 0) => {
                if nusages < MAX_USAGES {
                    usages[nusages] = if size == 4 { u } else { u & 0xFFFF };
                    nusages += 1;
                }
            }
            (2, 1) => range = Some((u, range.map_or(u, |r| r.1))),
            (2, 2) => range = Some((range.map_or(u, |r| r.0), u)),
            // Input.
            (0, 8) => {
                let id = g.id;
                let constant = u & 1 != 0;
                // A pointer's fields are all in one report: until X and Y
                // are found, a new report ID starts the search again.
                if !(have_x && have_y) && (!started || id != p.report_id) && !constant {
                    p = Pointer { report_id: id, ..Pointer::default() };
                    started = true;
                }
                let mine = started && id == p.report_id;
                let f0 = Field { bit: 0, size: g.size, min: g.min, max: g.max() };
                for k in 0..g.count {
                    let bit = offset[id as usize];
                    offset[id as usize] = bit.checked_add(g.size as u16)?;
                    if constant || !mine {
                        continue;
                    }
                    let usage = match range {
                        Some((lo, hi)) if lo + (k as u32) <= hi => lo + k as u32,
                        Some(_) => continue,
                        None if nusages > 0 => usages[(k as usize).min(nusages - 1)],
                        None => continue,
                    };
                    let (page, usage) =
                        if usage >> 16 != 0 { ((usage >> 16) as u16, usage & 0xFFFF) } else { (g.page, usage) };
                    let f = Field { bit, ..f0 };
                    match (page, usage) {
                        (PAGE_BUTTON, n) if n >= 1 && g.size == 1 => match p.buttons {
                            None => p.buttons = Some((bit, 1)),
                            Some((b0, c)) if b0 + c as u16 == bit && c < 32 => p.buttons = Some((b0, c + 1)),
                            _ => {}
                        },
                        (PAGE_DESKTOP, USAGE_X) if !have_x => {
                            p.x = f;
                            p.absolute = u & 4 == 0;
                            have_x = true;
                        }
                        (PAGE_DESKTOP, USAGE_Y) if !have_y => {
                            p.y = f;
                            have_y = true;
                        }
                        (PAGE_DESKTOP, USAGE_WHEEL) if p.wheel.is_none() => p.wheel = Some(f),
                        _ => {}
                    }
                }
                nusages = 0;
                range = None;
            }
            // Output, Feature, Collection, End Collection: the locals end.
            (0, _) => {
                nusages = 0;
                range = None;
            }
            _ => {}
        }
    }
    if have_x && have_y { Some(p) } else { None }
}
