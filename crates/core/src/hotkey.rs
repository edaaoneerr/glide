//! Hotkey strings: "Ctrl+Alt+F1", "Ctrl+Shift+XButton2", "F13", "Mouse5".
//! Modifiers are side-agnostic (either Ctrl key counts).  AltGr is *not*
//! Ctrl+Alt: the Windows host drops the fake LCtrl that AltGr generates, so
//! typing AltGr characters never triggers a Ctrl+Alt hotkey.

use crate::keymap::{self, hid_from_name};

pub const MOD_CTRL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// HID usage
    Key(u16),
    /// 1 left, 2 right, 3 middle, 4 XButton1 (back), 5 XButton2 (forward)
    Mouse(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hotkey {
    pub mods: u8,
    pub trigger: Trigger,
}

impl Hotkey {
    pub fn parse(s: &str) -> Result<Hotkey, String> {
        let mut mods = 0u8;
        let mut trigger = None;
        for part in s.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let l = part.to_ascii_lowercase();
            match l.as_str() {
                "ctrl" | "control" => mods |= MOD_CTRL,
                "alt" | "option" | "opt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                "win" | "cmd" | "command" | "super" | "meta" => mods |= MOD_WIN,
                _ => {
                    if trigger.is_some() {
                        return Err(format!("more than one key in '{s}'"));
                    }
                    let t = match l.as_str() {
                        "xbutton1" | "mouse4" | "mouseback" => Trigger::Mouse(4),
                        "xbutton2" | "mouse5" | "mouseforward" => Trigger::Mouse(5),
                        "middlebutton" | "mouse3" | "mbutton" => Trigger::Mouse(3),
                        _ => match hid_from_name(&l) {
                            Some(h) if !keymap::is_modifier(h) => Trigger::Key(h),
                            _ => return Err(format!("unknown key '{part}'")),
                        },
                    };
                    trigger = Some(t);
                }
            }
        }
        let trigger = trigger.ok_or_else(|| format!("no key in '{s}'"))?;
        if let Trigger::Mouse(b) = trigger {
            if b == 3 && mods == 0 {
                return Err("plain middle click cannot be a hotkey".into());
            }
        }
        Ok(Hotkey { mods, trigger })
    }

    /// Collapse HID modifier bits (LCtrl..RGui) to side agnostic MOD_* bits.
    pub fn mods_from_hid_bits(bits: u8) -> u8 {
        let mut m = 0;
        if bits & 0x11 != 0 {
            m |= MOD_CTRL;
        }
        if bits & 0x22 != 0 {
            m |= MOD_SHIFT;
        }
        if bits & 0x44 != 0 {
            m |= MOD_ALT;
        }
        if bits & 0x88 != 0 {
            m |= MOD_WIN;
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse() {
        let h = Hotkey::parse("Ctrl+Alt+F1").unwrap();
        assert_eq!(h, Hotkey { mods: MOD_CTRL | MOD_ALT, trigger: Trigger::Key(0x3A) });
        assert_eq!(Hotkey::parse("XButton2").unwrap().trigger, Trigger::Mouse(5));
        assert_eq!(Hotkey::parse("ctrl + shift + f24").unwrap().trigger, Trigger::Key(0x73));
        assert!(Hotkey::parse("Ctrl+Alt").is_err());
        assert!(Hotkey::parse("Ctrl+F1+F2").is_err());
        assert!(Hotkey::parse("MiddleButton").is_err());
        // HID bits: LCtrl=0x01, LShift=0x02, LAlt=0x04, RAlt=0x40
        assert_eq!(Hotkey::mods_from_hid_bits(0x01 | 0x04), MOD_CTRL | MOD_ALT);
        assert_eq!(Hotkey::mods_from_hid_bits(0x40), MOD_ALT);
    }
}
