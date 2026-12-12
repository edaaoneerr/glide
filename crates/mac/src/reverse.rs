//! Reverse direction: the Mac's OWN mouse/trackpad and keyboard drive Windows.
//!
//! * The listen-only confine tap (ui.rs) notices the Mac's own cursor pushing
//!   an outer edge and reports AgentMsg::LocalEdge.  Windows decides whether
//!   that edge leads to a monitor showing Windows (same layout as always).
//! * On HostMsg::Remote { on: true } an *active* HID-level tap swallows the
//!   Mac's local input and forwards it (RMove/RButton/RWheel/RKey); the Mac
//!   cursor is frozen and hidden.  The tap lives on its own high-priority
//!   thread and is disabled the rest of the time, so it costs nothing while
//!   this mode is off.
//! * Ends on Enter (the cursor came back to the Mac), Remote { on: false }
//!   (the Windows mouse was touched), disconnect or quit.

use crate::agent;
use crate::ffi::*;
use glide_core::keymap::{self, *};
use glide_core::layout::{Dir, Rect};
use glide_core::proto::AgentMsg;
use glide_core::{info, warn};
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// kCGEventSourceUserData stamped on every event Glide posts.
pub const MAGIC: i64 = 0x4D4B_564D;

static ON: AtomicBool = AtomicBool::new(false);
static TAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static BUTTONS: AtomicU8 = AtomicU8::new(0);
static KEYS: Mutex<Option<HashSet<u16>>> = Mutex::new(None);
static DISPS: Mutex<Vec<(String, Rect, bool)>> = Mutex::new(Vec::new());
static LAST_EDGE: Mutex<Option<Instant>> = Mutex::new(None);
static WHEEL_REST: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0));

pub fn available() -> bool {
    true
}

pub fn set_displays(d: Vec<(String, Rect, bool)>) {
    *DISPS.lock().unwrap() = d;
}

/// Create the forwarding tap (disabled) on its own run loop thread.
pub fn init() {
    std::thread::Builder::new()
        .name("reverse".into())
        .spawn(|| unsafe {
            pthread_set_qos_class_self_np(0x21, 0); // QOS_CLASS_USER_INTERACTIVE
            let mask: u64 = (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7)
                | (1 << 10) | (1 << 11) | (1 << 12) | (1 << 22) | (1 << 25) | (1 << 26) | (1 << 27);
            let tap = CGEventTapCreate(kCGHIDEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault, mask, fwd_cb, null_mut());
            if tap.is_null() {
                warn!("Mac mouse/keyboard -> Windows unavailable (Accessibility permission?)");
                return;
            }
            CGEventTapEnable(tap, false);
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            TAP.store(tap, Ordering::Release);
            CFRunLoopRun();
        })
        .ok();
}

pub fn start() {
    let tap = TAP.load(Ordering::Acquire);
    if tap.is_null() || ON.swap(true, Ordering::AcqRel) {
        return;
    }
    // Cancel any guard_park warp loop from a preceding HostMsg::Leave so it
    // never calls CGWarpMouseCursorPosition while the Mac's mouse drives Windows.
    crate::inject::PARKED.store(false, Ordering::Relaxed);
    BUTTONS.store(0, Ordering::Relaxed);
    *KEYS.lock().unwrap() = Some(HashSet::new());
    *WHEEL_REST.lock().unwrap() = (0.0, 0.0);
    unsafe {
        CGAssociateMouseAndMouseCursorPosition(0); // cursor stays put; deltas still come
        CGEventTapEnable(tap, true);
    }
    crate::inject::hide_cursor();
    info!("Mac's own mouse/keyboard -> Windows");
}

pub fn stop() {
    if !ON.swap(false, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let tap = TAP.load(Ordering::Acquire);
        if !tap.is_null() {
            CGEventTapEnable(tap, false);
        }
        CGAssociateMouseAndMouseCursorPosition(1);
    }
    *KEYS.lock().unwrap() = None;
    info!("Mac's own mouse/keyboard back on the Mac");
}

fn push(key: &str, x: f64, y: f64, dir: Dir) {
    if ON.load(Ordering::Relaxed) || TAP.load(Ordering::Relaxed).is_null() {
        return;
    }
    // Rate limit: Windows answers each push.
    {
        let Ok(mut l) = LAST_EDGE.try_lock() else { return };
        if l.map_or(false, |t| t.elapsed() < Duration::from_millis(30)) {
            return;
        }
        *l = Some(Instant::now());
    }
    agent::send(AgentMsg::LocalEdge { display: key.to_string(), x, y, dir });
}

/// Listen-only confine tap, main thread: a local mouse move (no button held)
/// pushing past an outer edge of a display that shows the Mac.
pub fn check_edge(ty: u32, e: CGEventRef, x: f64, y: f64) {
    if ty != 5 || ON.load(Ordering::Relaxed) {
        return;
    }
    let (dx, dy) = unsafe { (CGEventGetDoubleValueField(e, 4), CGEventGetDoubleValueField(e, 5)) };
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let Ok(d) = DISPS.try_lock() else { return };
    let Some((key, r, _)) = d.iter().find(|(_, r, v)| *v && r.contains(x, y)) else { return };
    let any_at = |x: f64, y: f64| d.iter().any(|(_, r, _)| r.contains(x, y));
    let mut cand: Option<(Dir, f64)> = None;
    if dx < 0.0 && x <= r.x + 1.0 && !any_at(r.x - 1.0, y) {
        cand = Some((Dir::Left, -dx));
    } else if dx > 0.0 && x >= r.right() - 1.5 && !any_at(r.right() + 0.5, y) {
        cand = Some((Dir::Right, dx));
    }
    if dy < 0.0 && y <= r.y + 1.0 && !any_at(x, r.y - 1.0) && cand.map_or(true, |c| -dy > c.1) {
        cand = Some((Dir::Up, -dy));
    } else if dy > 0.0 && y >= r.bottom() - 1.5 && !any_at(x, r.bottom() + 0.5) && cand.map_or(true, |c| dy > c.1) {
        cand = Some((Dir::Down, dy));
    }
    if let Some((dir, _)) = cand {
        let key = key.clone();
        drop(d);
        push(&key, x, y, dir);
    }
}

/// The local cursor went onto a display the Mac sees but that shows Windows
/// and was put back at (x, y).
pub fn hidden_push(px: f64, py: f64, x: f64, y: f64) {
    let (ddx, ddy) = (px - x, py - y);
    let dir = if ddx.abs() >= ddy.abs() {
        if ddx < 0.0 { Dir::Left } else { Dir::Right }
    } else if ddy < 0.0 {
        Dir::Up
    } else {
        Dir::Down
    };
    let key = {
        let Ok(d) = DISPS.try_lock() else { return };
        let Some((k, _, _)) = d.iter().find(|(_, r, v)| *v && r.contains(x, y)) else { return };
        k.clone()
    };
    push(&key, x, y, dir);
}

fn modifier_mask(hid: u16) -> u64 {
    match hid {
        HID_LCTRL => NX_DEVICELCTLKEYMASK,
        HID_RCTRL => NX_DEVICERCTLKEYMASK,
        HID_LSHIFT => NX_DEVICELSHIFTKEYMASK,
        HID_RSHIFT => NX_DEVICERSHIFTKEYMASK,
        HID_LALT => NX_DEVICELALTKEYMASK,
        HID_RALT => NX_DEVICERALTKEYMASK,
        HID_LGUI => NX_DEVICELCMDKEYMASK,
        HID_RGUI => NX_DEVICERCMDKEYMASK,
        _ => 0,
    }
}

/// true = forwarded (swallow), false = let the Mac have it.
fn key(hid: u16, down: bool) -> bool {
    let mut k = KEYS.lock().unwrap();
    let Some(set) = k.as_mut() else { return false };
    if down {
        set.insert(hid);
    } else if !set.remove(&hid) {
        return false; // pressed before crossing: its release belongs to the Mac
    }
    drop(k);
    agent::send(AgentMsg::RKey { hid, down });
    true
}

unsafe extern "C" fn fwd_cb(_p: *mut c_void, ty: u32, e: CGEventRef, _u: *mut c_void) -> CGEventRef {
    if ty == 0xFFFF_FFFE || ty == 0xFFFF_FFFF {
        if ON.load(Ordering::Relaxed) {
            CGEventTapEnable(TAP.load(Ordering::Acquire), true);
        }
        return e;
    }
    if !ON.load(Ordering::Relaxed) || CGEventGetIntegerValueField(e, kCGEventSourceUserData) == MAGIC {
        return e;
    }
    match ty {
        // moved / dragged
        5 | 6 | 7 | 27 => {
            let dx = CGEventGetDoubleValueField(e, 4) as f32;
            let dy = CGEventGetDoubleValueField(e, 5) as f32;
            if dx != 0.0 || dy != 0.0 {
                agent::send(AgentMsg::RMove { dx, dy });
            }
        }
        1 | 2 | 3 | 4 | 25 | 26 => {
            let button = match ty {
                1 | 2 => 1,
                3 | 4 => 2,
                _ => match CGEventGetIntegerValueField(e, 3) {
                    2 => 3,
                    3 => 4,
                    4 => 5,
                    _ => return null_mut(),
                },
            };
            let down = matches!(ty, 1 | 3 | 25);
            let bit = 1u8 << (button - 1);
            if down {
                BUTTONS.fetch_or(bit, Ordering::Relaxed);
            } else if BUTTONS.fetch_and(!bit, Ordering::Relaxed) & bit == 0 {
                return e; // pressed before crossing
            }
            agent::send(AgentMsg::RButton { button, down });
        }
        22 => {
            // Fixed-point (16.16) line deltas; fractions (trackpads) carried over.
            let fy = CGEventGetIntegerValueField(e, 93) as f64 / 65536.0;
            let fx = CGEventGetIntegerValueField(e, 94) as f64 / 65536.0;
            let mut rest = WHEEL_REST.lock().unwrap();
            rest.0 += -fx * 120.0;
            rest.1 += fy * 120.0;
            let (wx, wy) = (rest.0.trunc(), rest.1.trunc());
            rest.0 -= wx;
            rest.1 -= wy;
            drop(rest);
            if wx != 0.0 || wy != 0.0 {
                agent::send(AgentMsg::RWheel { dx: wx as i32, dy: wy as i32 });
            }
        }
        10 | 11 => {
            let code = CGEventGetIntegerValueField(e, 9) as u16;
            let Some(hid) = keymap::mac_to_hid(code) else { return e };
            if !key(hid, ty == 10) {
                return e;
            }
        }
        12 => {
            let code = CGEventGetIntegerValueField(e, 9) as u16;
            let Some(hid) = keymap::mac_to_hid(code) else { return e }; // Fn stays on the Mac
            if hid == HID_CAPS {
                // Caps Lock toggles: one press on Windows.
                agent::send(AgentMsg::RKey { hid, down: true });
                agent::send(AgentMsg::RKey { hid, down: false });
                return null_mut();
            }
            let mask = modifier_mask(hid);
            if mask == 0 {
                return e;
            }
            let down = CGEventGetFlags(e) & mask != 0;
            if !key(hid, down) {
                return e;
            }
        }
        _ => return e,
    }
    null_mut()
}
