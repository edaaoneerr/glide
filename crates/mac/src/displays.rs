//! macOS displays with EDID identity (vendor/model numbers are the same EDID
//! fields Windows reports, so "GSM5CEC" is the LG on both computers).

use crate::ffi::*;
use monkvm_core::edid;
use monkvm_core::layout::{OsDisplay, Rect};

#[derive(Clone, Debug)]
pub struct MacDisplay {
    pub id: CGDirectDisplayID,
    pub os: OsDisplay,
}

pub fn enumerate() -> Vec<MacDisplay> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe {
        if CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) != 0 {
            return Vec::new();
        }
    }
    let mut out = Vec::new();
    for &id in &ids[..n as usize] {
        unsafe {
            if CGDisplayMirrorsDisplay(id) != 0 {
                continue; // mirrored: the primary of the mirror set represents it
            }
            let b = CGDisplayBounds(id);
            let vendor = CGDisplayVendorNumber(id);
            let model = CGDisplayModelNumber(id);
            let serial = CGDisplaySerialNumber(id);
            let builtin = CGDisplayIsBuiltin(id) != 0;
            let key = match edid::pnp_from_u16(vendor as u16) {
                Some(p) if vendor != 0 && vendor != 0xFFFF_FFFF => edid::display_key(&p, model as u16, Some(serial)),
                _ if builtin => "BUILTIN".to_string(),
                _ => format!("CG{id}"),
            };
            let px = CGDisplayPixelsWide(id) as f64;
            out.push(MacDisplay {
                id,
                os: OsDisplay {
                    key,
                    name: if builtin { "Built-in".into() } else { format!("{vendor:04X}:{model:04X}") },
                    rect: Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height),
                    scale: if b.size.width > 0.0 { px / b.size.width } else { 1.0 },
                    builtin,
                },
            });
        }
    }
    out
}

/// Make the display matching `want` (EDID id, e.g. "GSM5CEC") the main
/// display by moving it to (0,0) and shifting the others, keeping their
/// relative arrangement.  Returns true if something was changed.
pub fn ensure_primary(want: &str) -> bool {
    if want.trim().is_empty() {
        return false;
    }
    let ds = enumerate();
    let Some(target) = ds.iter().find(|d| edid::key_matches(want, &d.os.key)) else { return false };
    let (ox, oy) = (target.os.rect.x, target.os.rect.y);
    if ox == 0.0 && oy == 0.0 {
        return false; // already main
    }
    unsafe {
        let mut cfg = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return false;
        }
        for d in &ds {
            CGConfigureDisplayOrigin(cfg, d.id, (d.os.rect.x - ox) as i32, (d.os.rect.y - oy) as i32);
        }
        // kCGConfigureForSession: until logout, like the Displays settings pane
        CGCompleteDisplayConfiguration(cfg, 1) == 0
    }
}
