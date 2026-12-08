//! Key translation.  Keys travel as USB HID usages (keyboard page 0x07):
//! they describe the *physical position* of a key, not a character.  The Mac
//! then applies its own layout (Turkish Q), so ğ ü ş ı ö ç and AltGr/Option
//! characters come out exactly as printed on the keyboard — no character
//! mapping, no layout guessing.
//!
//! Media keys (consumer page) use pseudo usages >= 0x0100.

pub const HID_LCTRL: u16 = 0xE0;
pub const HID_LSHIFT: u16 = 0xE1;
pub const HID_LALT: u16 = 0xE2;
pub const HID_LGUI: u16 = 0xE3;
pub const HID_RCTRL: u16 = 0xE4;
pub const HID_RSHIFT: u16 = 0xE5;
pub const HID_RALT: u16 = 0xE6;
pub const HID_RGUI: u16 = 0xE7;
pub const HID_CAPS: u16 = 0x39;

// Pseudo usages for consumer keys.
pub const MEDIA_PLAY_PAUSE: u16 = 0x0100;
pub const MEDIA_NEXT: u16 = 0x0101;
pub const MEDIA_PREV: u16 = 0x0102;
pub const MEDIA_STOP: u16 = 0x0103;
pub const MEDIA_MUTE: u16 = 0x7F;
pub const MEDIA_VOL_UP: u16 = 0x80;
pub const MEDIA_VOL_DOWN: u16 = 0x81;

pub fn is_modifier(hid: u16) -> bool {
    (0xE0..=0xE7).contains(&hid)
}

/// HID usage -> (set-1 scancode, extended), for injecting keys typed on the
/// Mac's own keyboard into Windows.  Table built once (no per-key search).
pub fn hid_to_scancode(hid: u16) -> Option<(u16, bool)> {
    static T: std::sync::OnceLock<std::collections::HashMap<u16, (u16, bool)>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut m = std::collections::HashMap::new();
        for ext in [false, true] {
            for scan in 1u16..0x80 {
                if let Some(h) = scancode_to_hid(scan, ext) {
                    m.entry(h).or_insert((scan, ext));
                }
            }
        }
        m
    })
    .get(&hid)
    .copied()
}

/// Set-1 scancode (as reported by Windows low level hooks) -> HID usage.
pub fn scancode_to_hid(scan: u16, extended: bool) -> Option<u16> {
    let h = if !extended {
        match scan {
            0x01 => 0x29,
            0x02..=0x0A => 0x1E + (scan - 0x02), // 1..9
            0x0B => 0x27,                        // 0
            0x0C => 0x2D,
            0x0D => 0x2E,
            0x0E => 0x2A,
            0x0F => 0x2B,
            0x10 => 0x14, // Q
            0x11 => 0x1A, // W
            0x12 => 0x08, // E
            0x13 => 0x15, // R
            0x14 => 0x17, // T
            0x15 => 0x1C, // Y
            0x16 => 0x18, // U
            0x17 => 0x0C, // I
            0x18 => 0x12, // O
            0x19 => 0x13, // P
            0x1A => 0x2F,
            0x1B => 0x30,
            0x1C => 0x28,
            0x1D => HID_LCTRL,
            0x1E => 0x04, // A
            0x1F => 0x16, // S
            0x20 => 0x07, // D
            0x21 => 0x09, // F
            0x22 => 0x0A, // G
            0x23 => 0x0B, // H
            0x24 => 0x0D, // J
            0x25 => 0x0E, // K
            0x26 => 0x0F, // L
            0x27 => 0x33,
            0x28 => 0x34,
            0x29 => 0x35,
            0x2A => HID_LSHIFT,
            0x2B => 0x31,
            0x2C => 0x1D, // Z
            0x2D => 0x1B, // X
            0x2E => 0x06, // C
            0x2F => 0x19, // V
            0x30 => 0x05, // B
            0x31 => 0x11, // N
            0x32 => 0x10, // M
            0x33 => 0x36,
            0x34 => 0x37,
            0x35 => 0x38,
            0x36 => HID_RSHIFT,
            0x37 => 0x55,
            0x38 => HID_LALT,
            0x39 => 0x2C,
            0x3A => HID_CAPS,
            0x3B..=0x44 => 0x3A + (scan - 0x3B), // F1..F10
            0x45 => 0x53,                        // NumLock (see vk fix-up)
            0x46 => 0x47,                        // ScrollLock
            0x47 => 0x5F,
            0x48 => 0x60,
            0x49 => 0x61,
            0x4A => 0x56,
            0x4B => 0x5C,
            0x4C => 0x5D,
            0x4D => 0x5E,
            0x4E => 0x57,
            0x4F => 0x59,
            0x50 => 0x5A,
            0x51 => 0x5B,
            0x52 => 0x62,
            0x53 => 0x63,
            0x54 => 0x46, // Alt+PrintScreen (SysRq)
            0x56 => 0x64, // ISO key left of Z ( < > | on Turkish Q )
            0x57 => 0x44, // F11
            0x58 => 0x45, // F12
            0x59 => 0x67, // keypad =
            0x64..=0x6E => 0x68 + (scan - 0x64), // F13..F23
            0x70 => 0x88, // Katakana/Hiragana
            0x73 => 0x87, // Ro
            0x76 => 0x73, // F24
            0x79 => 0x8A, // Henkan
            0x7B => 0x8B, // Muhenkan
            0x7D => 0x89, // Yen
            0x7E => 0x85, // keypad , (Brazil)
            _ => return None,
        }
    } else {
        match scan {
            0x10 => MEDIA_PREV,
            0x19 => MEDIA_NEXT,
            0x1C => 0x58, // keypad enter
            0x1D => HID_RCTRL,
            0x20 => MEDIA_MUTE,
            0x22 => MEDIA_PLAY_PAUSE,
            0x24 => MEDIA_STOP,
            0x2E => MEDIA_VOL_DOWN,
            0x30 => MEDIA_VOL_UP,
            0x35 => 0x54, // keypad /
            0x37 => 0x46, // PrintScreen
            0x38 => HID_RALT,
            0x45 => 0x53, // NumLock
            0x46 => 0x48, // Ctrl+Pause (Break)
            0x47 => 0x4A,
            0x48 => 0x52,
            0x49 => 0x4B,
            0x4B => 0x50,
            0x4D => 0x4F,
            0x4F => 0x4D,
            0x50 => 0x51,
            0x51 => 0x4E,
            0x52 => 0x49,
            0x53 => 0x4C,
            0x5B => HID_LGUI,
            0x5C => HID_RGUI,
            0x5D => 0x65,
            0x5E => 0x66,
            _ => return None,
        }
    };
    Some(h)
}

/// Windows virtual-key -> HID, used when a key arrives without a scancode
/// (macro software, some gaming keyboards) and for a few keys whose scancode is
/// ambiguous in low level hooks (Pause vs NumLock).
pub fn vk_to_hid(vk: u32) -> Option<u16> {
    let h = match vk {
        0x08 => 0x2A,
        0x09 => 0x2B,
        0x0D => 0x28,
        0x10 | 0xA0 => HID_LSHIFT,
        0xA1 => HID_RSHIFT,
        0x11 | 0xA2 => HID_LCTRL,
        0xA3 => HID_RCTRL,
        0x12 | 0xA4 => HID_LALT,
        0xA5 => HID_RALT,
        0x13 => 0x48, // Pause
        0x14 => HID_CAPS,
        0x1B => 0x29,
        0x20 => 0x2C,
        0x21 => 0x4B,
        0x22 => 0x4E,
        0x23 => 0x4D,
        0x24 => 0x4A,
        0x25 => 0x50,
        0x26 => 0x52,
        0x27 => 0x4F,
        0x28 => 0x51,
        0x2C => 0x46,
        0x2D => 0x49,
        0x2E => 0x4C,
        0x30 => 0x27,
        0x31..=0x39 => 0x1E + (vk as u16 - 0x31),
        0x41..=0x5A => 0x04 + (vk as u16 - 0x41),
        0x5B => HID_LGUI,
        0x5C => HID_RGUI,
        0x5D => 0x65,
        0x60 => 0x62,
        0x61..=0x69 => 0x59 + (vk as u16 - 0x61),
        0x6A => 0x55,
        0x6B => 0x57,
        0x6D => 0x56,
        0x6E => 0x63,
        0x6F => 0x54,
        0x70..=0x7B => 0x3A + (vk as u16 - 0x70), // F1..F12
        0x7C..=0x87 => 0x68 + (vk as u16 - 0x7C), // F13..F24
        0x90 => 0x53,
        0x91 => 0x47,
        0xAD => MEDIA_MUTE,
        0xAE => MEDIA_VOL_DOWN,
        0xAF => MEDIA_VOL_UP,
        0xB0 => MEDIA_NEXT,
        0xB1 => MEDIA_PREV,
        0xB2 => MEDIA_STOP,
        0xB3 => MEDIA_PLAY_PAUSE,
        _ => return None,
    };
    Some(h)
}

/// HID usage -> macOS virtual keycode (kVK_*).
pub fn hid_to_mac(hid: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, // A..M
        0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06, // N..Z
    ];
    const DIGITS: [u16; 10] = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D]; // 1..0
    const FKEYS: [u16; 12] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
    const F13_20: [u16; 8] = [0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A];
    let k = match hid {
        0x04..=0x1D => LETTERS[(hid - 0x04) as usize],
        0x1E..=0x27 => DIGITS[(hid - 0x1E) as usize],
        0x28 => 0x24,
        0x29 => 0x35,
        0x2A => 0x33,
        0x2B => 0x30,
        0x2C => 0x31,
        0x2D => 0x1B,
        0x2E => 0x18,
        0x2F => 0x21,
        0x30 => 0x1E,
        0x31 | 0x32 => 0x2A,
        0x33 => 0x29,
        0x34 => 0x27,
        0x35 => 0x32, // ` (below Esc; " é on Turkish Q)
        0x36 => 0x2B,
        0x37 => 0x2F,
        0x38 => 0x2C,
        0x39 => 0x39,
        0x3A..=0x45 => FKEYS[(hid - 0x3A) as usize],
        0x46 => 0x69, // PrintScreen -> F13
        0x47 => 0x6B, // ScrollLock  -> F14
        0x48 => 0x71, // Pause       -> F15
        0x49 => 0x72, // Insert      -> Help
        0x4A => 0x73,
        0x4B => 0x74,
        0x4C => 0x75,
        0x4D => 0x77,
        0x4E => 0x79,
        0x4F => 0x7C,
        0x50 => 0x7B,
        0x51 => 0x7D,
        0x52 => 0x7E,
        0x53 => 0x47, // NumLock -> keypad Clear
        0x54 => 0x4B,
        0x55 => 0x43,
        0x56 => 0x4E,
        0x57 => 0x45,
        0x58 => 0x4C,
        0x59 => 0x53,
        0x5A => 0x54,
        0x5B => 0x55,
        0x5C => 0x56,
        0x5D => 0x57,
        0x5E => 0x58,
        0x5F => 0x59,
        0x60 => 0x5B,
        0x61 => 0x5C,
        0x62 => 0x52,
        0x63 => 0x41,
        0x64 => 0x0A, // ISO key left of Z (kVK_ISO_Section)
        0x65 => 0x6E, // Menu/Apps
        0x67 => 0x51,
        0x68..=0x6F => F13_20[(hid - 0x68) as usize],
        0x7F => 0x4A,
        0x80 => 0x48,
        0x81 => 0x49,
        0x85 => 0x5F,
        0x87 => 0x5E,
        0x88 => 0x68,
        0x89 => 0x5D,
        HID_LCTRL => 0x3B,
        HID_LSHIFT => 0x38,
        HID_LALT => 0x3A,
        HID_LGUI => 0x37,
        HID_RCTRL => 0x3E,
        HID_RSHIFT => 0x3C,
        HID_RALT => 0x3D,
        HID_RGUI => 0x36,
        _ => return None,
    };
    Some(k)
}

/// macOS keycode -> HID usage (for Mac-local hotkeys).  Built by inverting
/// `hid_to_mac` over the keyboard page.
pub fn mac_to_hid(mac: u16) -> Option<u16> {
    (0x04u16..=0xE7).find(|&h| h != 0x32 && hid_to_mac(h) == Some(mac))
}

/// Human readable names, used by hotkey strings and the remap table.
pub fn hid_from_name(name: &str) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    if n.len() == 1 {
        let c = n.as_bytes()[0];
        return match c {
            b'a'..=b'z' => Some(0x04 + (c - b'a') as u16),
            b'1'..=b'9' => Some(0x1E + (c - b'1') as u16),
            b'0' => Some(0x27),
            _ => None,
        };
    }
    if let Some(num) = n.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
        return match num {
            1..=12 => Some(0x3A + num - 1),
            13..=24 => Some(0x68 + num - 13),
            _ => None,
        };
    }
    if let Some(num) = n.strip_prefix("num").and_then(|s| s.parse::<u16>().ok()) {
        return match num {
            0 => Some(0x62),
            1..=9 => Some(0x59 + num - 1),
            _ => None,
        };
    }
    Some(match n.as_str() {
        "enter" | "return" => 0x28,
        "esc" | "escape" => 0x29,
        "backspace" => 0x2A,
        "tab" => 0x2B,
        "space" => 0x2C,
        "capslock" => HID_CAPS,
        "printscreen" | "prtsc" => 0x46,
        "scrolllock" => 0x47,
        "pause" | "break" => 0x48,
        "insert" | "ins" => 0x49,
        "home" => 0x4A,
        "pageup" | "pgup" => 0x4B,
        "delete" | "del" => 0x4C,
        "end" => 0x4D,
        "pagedown" | "pgdn" => 0x4E,
        "right" => 0x4F,
        "left" => 0x50,
        "down" => 0x51,
        "up" => 0x52,
        "numlock" => 0x53,
        "apps" | "menu" => 0x65,
        "lctrl" => HID_LCTRL,
        "lshift" => HID_LSHIFT,
        "lalt" => HID_LALT,
        "lgui" | "lwin" | "lcmd" => HID_LGUI,
        "rctrl" => HID_RCTRL,
        "rshift" => HID_RSHIFT,
        "ralt" | "altgr" => HID_RALT,
        "rgui" | "rwin" | "rcmd" => HID_RGUI,
        "mute" => MEDIA_MUTE,
        "volumeup" => MEDIA_VOL_UP,
        "volumedown" => MEDIA_VOL_DOWN,
        "playpause" => MEDIA_PLAY_PAUSE,
        "nexttrack" => MEDIA_NEXT,
        "prevtrack" => MEDIA_PREV,
        _ => return None,
    })
}

/// Modifier bit for a HID modifier usage (bit 0..7 = LCtrl..RGui).
pub fn modifier_bit(hid: u16) -> u8 {
    if is_modifier(hid) {
        1 << (hid - 0xE0)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scancode_maps_to_mac() {
        for ext in [false, true] {
            for sc in 0..0x80u16 {
                if let Some(h) = scancode_to_hid(sc, ext) {
                    if h >= 0x100 {
                        continue; // media pseudo keys, handled separately on the Mac
                    }
                    if [0x66, 0x8A, 0x8B].contains(&h) || (0x70..=0x73).contains(&h) {
                        continue; // no Mac equivalent (Power, Henkan, F21-F24)
                    }
                    assert!(hid_to_mac(h).is_some(), "scan {sc:#x} ext {ext} hid {h:#x}");
                }
            }
        }
    }

    #[test]
    fn turkish_q_physical_keys() {
        // ğ is the key right of P (scan 0x1A), ü 0x1B, ş 0x27, i 0x28, ö 0x33, ç 0x34,
        // '.' 0x35, '<' 0x56 and '"' 0x29: all must be distinct positions.
        let keys = [0x1A, 0x1B, 0x27, 0x28, 0x33, 0x34, 0x35, 0x56, 0x29, 0x2B, 0x0C, 0x0D];
        let mut macs: Vec<u16> =
            keys.iter().map(|&s| hid_to_mac(scancode_to_hid(s, false).unwrap()).unwrap()).collect();
        macs.sort();
        macs.dedup();
        assert_eq!(macs.len(), keys.len());
        // AltGr is right alt -> Option on the Mac
        assert_eq!(hid_to_mac(scancode_to_hid(0x38, true).unwrap()), Some(0x3D));
    }

    #[test]
    fn known_values() {
        assert_eq!(scancode_to_hid(0x10, false), Some(0x14)); // Q
        assert_eq!(hid_to_mac(0x14), Some(0x0C)); // kVK_ANSI_Q
        assert_eq!(hid_to_mac(scancode_to_hid(0x3B, false).unwrap()), Some(0x7A)); // F1
        assert_eq!(hid_to_mac(scancode_to_hid(0x58, false).unwrap()), Some(0x6F)); // F12
        assert_eq!(hid_to_mac(scancode_to_hid(0x48, true).unwrap()), Some(0x7E)); // Up
        assert_eq!(hid_to_mac(scancode_to_hid(0x5B, true).unwrap()), Some(0x37)); // Win -> Cmd
        assert_eq!(vk_to_hid(0x7C), Some(0x68)); // VK_F13
        assert_eq!(hid_from_name("F12"), Some(0x45));
        assert_eq!(hid_from_name("f13"), Some(0x68));
        assert_eq!(mac_to_hid(0x7A), Some(0x3A));
        assert_eq!(mac_to_hid(0x2A), Some(0x31));
        assert_eq!(hid_to_scancode(0x14), Some((0x10, false))); // Q
        assert_eq!(hid_to_scancode(HID_LCTRL), Some((0x1D, false)));
        assert_eq!(hid_to_scancode(HID_RCTRL), Some((0x1D, true)));
        assert_eq!(hid_to_scancode(scancode_to_hid(0x48, true).unwrap()), Some((0x48, true))); // Up
        // every Mac key that maps to HID maps back to a scancode
        for mac in [0x0Cu16, 0x31, 0x24, 0x35, 0x7A, 0x37, 0x38, 0x3A, 0x3B] {
            let h = mac_to_hid(mac).unwrap();
            assert!(hid_to_scancode(h).is_some(), "mac {mac:#x} hid {h:#x}");
        }
    }
}
