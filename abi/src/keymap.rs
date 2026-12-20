//! Keys to characters: the US layout, for HID usages (page 7), as the USB
//! keyboard driver types into the console and the terminal into glaze.

/// The modifier bits of a HID keyboard report (key `0xE0 + i` is bit `i`):
/// left and right Ctrl, left and right Shift.
pub const MOD_CTRL: u8 = 0x11;
pub const MOD_SHIFT: u8 = 0x22;
/// Either Alt.
pub const MOD_ALT: u8 = 0x44;
/// The first modifier key's usage (`0xE0` to `0xE7`: Ctrl, Shift, Alt, GUI;
/// left, then right).
pub const KEY_MODS: u16 = 0xE0;
pub const KEY_CAPS_LOCK: u8 = 0x39;

/// The character for HID usage `key` with modifiers `mods` (and caps lock),
/// if it has one: ASCII, `^A` to `^Z` with Ctrl, `\n` for Enter, 8 for
/// Backspace, ESC, tab.
pub fn key_char(key: u8, mods: u8, caps: bool) -> Option<u8> {
    let shift = mods & MOD_SHIFT != 0;
    let c = match key {
        0x04..=0x1D => {
            let c = b'a' + (key - 0x04);
            if mods & MOD_CTRL != 0 {
                return Some(c - b'a' + 1); // ^A .. ^Z
            }
            return Some(if shift != caps { c.to_ascii_uppercase() } else { c });
        }
        0x1E..=0x27 => {
            let i = (key - 0x1E) as usize;
            if shift { b"!@#$%^&*()"[i] } else { b"1234567890"[i] }
        }
        0x28 | 0x58 => b'\n',
        0x29 => 0x1B,
        0x2A => 0x08,
        0x2B => b'\t',
        0x2C => b' ',
        0x2D..=0x38 => {
            let i = (key - 0x2D) as usize;
            let (plain, shifted) = (b"-=[]\\#;'`,./", b"_+{}|~:\"~<>?");
            if shift { shifted[i] } else { plain[i] }
        }
        0x54 => b'/',
        0x55 => b'*',
        0x56 => b'-',
        0x57 => b'+',
        0x59..=0x61 => b'1' + (key - 0x59),
        0x62 => b'0',
        0x63 => b'.',
        _ => return None,
    };
    Some(c)
}

/// A keyboard's state, from its key events: the modifiers held and caps
/// lock.
#[derive(Clone, Copy, Debug, Default)]
pub struct Keys {
    pub mods: u8,
    pub caps: bool,
}

impl Keys {
    /// Key `code` went down (or up): the character it types, if any.
    pub fn key(&mut self, code: u16, down: bool) -> Option<u8> {
        if (KEY_MODS..KEY_MODS + 8).contains(&code) {
            let bit = 1 << (code - KEY_MODS);
            if down { self.mods |= bit } else { self.mods &= !bit }
            return None;
        }
        if !down || code > 0xFF {
            return None;
        }
        if code as u8 == KEY_CAPS_LOCK {
            self.caps = !self.caps;
            return None;
        }
        key_char(code as u8, self.mods, self.caps)
    }
}
