//! macOS displays with EDID identity (vendor/model numbers are the same EDID
//! fields Windows reports, so "GSM5CEC" is the LG on both computers).

use crate::ffi::*;
use glide_core::edid;
use glide_core::layout::{OsDisplay, Rect};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LAST_CONFIG: Mutex<Option<Instant>> = Mutex::new(None);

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

/// Make the display matching `want` (EDID id, e.g. "GSM5CEC|GSM5CEB") the main
/// display by moving it to (0,0) and aligning other displays to match the
/// user's physical desk layout (`phys_layout`: `(edid_id, x, y, w, h)`).
/// Built-in panels not in `phys_layout` are kept out of the way (below the
/// primary) so they never sit between two external monitors.
/// Returns true if any display origin actually changed.
pub fn ensure_primary(want: &str, phys_layout: &[(String, f64, f64, f64, f64)]) -> bool {
    if want.trim().is_empty() {
        return false;
    }
    let ds = enumerate();
    let Some(target_idx) = ds.iter().position(|d| edid::key_matches(want, &d.os.key)) else {
        return false;
    };
    let target = &ds[target_idx];
    let (ox, oy) = (target.os.rect.x, target.os.rect.y);

    // Start with every display shifted so `target` sits at (0, 0).
    let mut origins: Vec<(i32, i32)> = ds
        .iter()
        .map(|d| ((d.os.rect.x - ox).round() as i32, (d.os.rect.y - oy).round() as i32))
        .collect();
    origins[target_idx] = (0, 0);

    // If the host sent a physical desk layout containing `target`, place every
    // other matched display directly adjacent to `target` in the same physical
    // direction (left/right/above/below) so dual-monitor macOS matches the desk.
    let mut placed: Vec<usize> = vec![target_idx];
    if let Some((_, tx, ty, tw, th)) = phys_layout.iter().find(|(id, ..)| edid::key_matches(id, &target.os.key)) {
        let tw_m = tw.max(1.0);
        let th_m = th.max(1.0);
        let snap0 = |v: f64| if v.abs() <= 30.0 { 0 } else { v.round() as i32 };
        for (i, d) in ds.iter().enumerate() {
            if i == target_idx {
                continue;
            }
            let Some((_, dx, dy, dw, dh)) = phys_layout.iter().find(|(id, ..)| {
                if id.eq_ignore_ascii_case("BUILTIN") {
                    d.os.builtin
                } else {
                    edid::key_matches(id, &d.os.key)
                }
            }) else {
                continue;
            };
            let (nx, ny) = if dx + dw <= tx + tw_m * 0.1 {
                // Physically left of target
                (
                    -(d.os.rect.w.round() as i32),
                    snap0((dy - ty) / th_m * target.os.rect.h),
                )
            } else if *dx >= tx + tw_m - tw_m * 0.1 {
                // Physically right of target
                (
                    target.os.rect.w.round() as i32,
                    snap0((dy - ty) / th_m * target.os.rect.h),
                )
            } else if dy + dh <= ty + th_m * 0.1 {
                // Physically above target
                (
                    snap0((dx - tx) / tw_m * target.os.rect.w),
                    -(d.os.rect.h.round() as i32),
                )
            } else if *dy >= ty + th_m - th_m * 0.1 {
                // Physically below target
                (
                    snap0((dx - tx) / tw_m * target.os.rect.w),
                    target.os.rect.h.round() as i32,
                )
            } else {
                origins[i]
            };
            origins[i] = (nx, ny);
            placed.push(i);
        }

        // Keep any unconfigured display (e.g. MacBook built-in panel) from
        // overlapping or sitting between the arranged external monitors.
        for (i, d) in ds.iter().enumerate() {
            if placed.contains(&i) {
                continue;
            }
            let r = Rect::new(origins[i].0 as f64, origins[i].1 as f64, d.os.rect.w, d.os.rect.h);
            let overlaps_placed = placed.iter().any(|&p| {
                let pr = Rect::new(origins[p].0 as f64, origins[p].1 as f64, ds[p].os.rect.w, ds[p].os.rect.h);
                r.intersects(&pr)
            });
            if overlaps_placed {
                let bx = ((target.os.rect.w - d.os.rect.w) / 2.0).round() as i32;
                let by = target.os.rect.h.round() as i32;
                origins[i] = (bx, by);
            }
        }
    }

    // Avoid re-entering CGCompleteDisplayConfiguration on the reconfiguration
    // callback triggered by our own change (prevents black-screen loops).
    if LAST_CONFIG.lock().unwrap().map_or(false, |t| t.elapsed() < Duration::from_secs(4)) {
        return false;
    }

    // Only apply when the primary display actually needs to move to (0, 0) OR
    // another placed display is genuinely misaligned (> 50 pt) — never for tiny
    // 1-2 px snapping adjustments macOS applies itself.
    let target_moved = target.os.rect.x.abs() > 1.0 || target.os.rect.y.abs() > 1.0;
    let layout_wrong = placed.iter().any(|&i| {
        let cur_x = ds[i].os.rect.x.round() as i32;
        let cur_y = ds[i].os.rect.y.round() as i32;
        (cur_x - origins[i].0).abs() > 50 || (cur_y - origins[i].1).abs() > 50
    });
    if !target_moved && !layout_wrong {
        return false;
    }
    *LAST_CONFIG.lock().unwrap() = Some(Instant::now());
    unsafe {
        let mut cfg = std::ptr::null_mut();
        if CGBeginDisplayConfiguration(&mut cfg) != 0 {
            return false;
        }
        for (d, &(nx, ny)) in ds.iter().zip(&origins) {
            CGConfigureDisplayOrigin(cfg, d.id, nx, ny);
        }
        // kCGConfigureForSession: until logout, like the Displays settings pane
        CGCompleteDisplayConfiguration(cfg, 1) == 0
    }
}
