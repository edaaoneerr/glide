//! Mac side of "keep the desktop usable when a monitor shows Windows":
//! the main display follows the monitors the Mac can see, and app windows
//! on a display that shows Windows move to a visible one (and back later).
//! Uses the Accessibility API, which monkvm already has permission for.

use crate::agent;
use crate::displays;
use crate::ffi::*;
use monkvm_core::edid::key_matches;
use monkvm_core::layout::{OsDisplay, Rect};
use monkvm_core::info;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Duration;

type AXUIElementRef = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(el: AXUIElementRef, attr: Id, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(el: AXUIElementRef, attr: Id, v: CFTypeRef) -> i32;
    fn AXValueCreate(kind: u32, ptr: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, ptr: *mut c_void) -> bool;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> bool;
}
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

struct Moved {
    win: AXUIElementRef, // retained
    from: String,
}
unsafe impl Send for Moved {}

static MOVED: Mutex<Vec<Moved>> = Mutex::new(Vec::new());
static BUSY: Mutex<()> = Mutex::new(());

/// The display that should be main: the configured primary if the Mac can
/// see it, else the first visible one.  `visible` empty = no restriction.
pub fn desired_primary(cfg_primary: &str, visible: &[String], ds: &[OsDisplay]) -> String {
    let vis: Vec<&OsDisplay> = ds.iter().filter(|d| visible.iter().any(|k| k == &d.key)).collect();
    if vis.is_empty() || vis.iter().any(|d| key_matches(cfg_primary, &d.key)) {
        return cfg_primary.to_string();
    }
    vis.iter().find(|d| !d.builtin).or(vis.first()).map(|d| d.key.clone()).unwrap_or_default()
}

/// After the host told us which displays are visible.
pub fn after_visible_change() {
    std::thread::spawn(|| {
        let _g = BUSY.lock().unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let a = agent::get();
        let (visible, ds) = {
            let inj = a.inj.lock().unwrap();
            (inj.visible.clone(), inj.displays.clone())
        };
        if a.cfg.mac.primary_follows {
            let want = desired_primary(&a.cfg.mac.primary, &visible, &ds);
            if displays::ensure_primary(&want) {
                info!("main display -> {want}");
                std::thread::sleep(Duration::from_millis(600));
                agent::refresh_displays(true);
            }
        }
        if a.cfg.mac.move_windows && !visible.is_empty() {
            let (visible, ds) = {
                let inj = a.inj.lock().unwrap();
                (inj.visible.clone(), inj.displays.clone())
            };
            unsafe { move_windows(&visible, &ds) };
        }
    });
}

unsafe fn get_point(w: AXUIElementRef, attr: &str, kind: u32) -> Option<(f64, f64)> {
    let mut v: CFTypeRef = std::ptr::null();
    if AXUIElementCopyAttributeValue(w, nsstring(attr), &mut v) != 0 || v.is_null() {
        return None;
    }
    let mut p = CGPoint::default();
    let ok = AXValueGetValue(v, kind, &mut p as *mut _ as _);
    CFRelease(v);
    ok.then_some((p.x, p.y))
}

unsafe fn set_pos(w: AXUIElementRef, x: f64, y: f64) -> bool {
    let p = CGPoint { x, y };
    let v = AXValueCreate(AX_POINT, &p as *const _ as _);
    let r = AXUIElementSetAttributeValue(w, nsstring("AXPosition"), v);
    CFRelease(v);
    r == 0
}

fn map(x: f64, y: f64, w: f64, h: f64, a: &Rect, b: &Rect) -> (f64, f64) {
    let fx = ((x - a.x) / (a.w - w).max(1.0)).clamp(0.0, 1.0);
    let fy = ((y - a.y) / (a.h - h).max(1.0)).clamp(0.0, 1.0);
    (b.x + fx * (b.w - w).max(0.0), b.y + fy * (b.h - h).max(0.0))
}

unsafe fn move_windows(visible: &[String], ds: &[OsDisplay]) {
    let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
    let is_vis = |d: &OsDisplay| visible.iter().any(|k| k == &d.key);
    let Some(home) = ds.iter().find(|d| is_vis(d) && d.rect.x == 0.0 && d.rect.y == 0.0).or_else(|| ds.iter().find(|d| is_vis(d)))
    else {
        msg!((); pool, "drain");
        return;
    };
    let apps = msg!(Id; msg!(Id; class("NSWorkspace"), "sharedWorkspace"), "runningApplications");
    let n = msg!(usize; apps, "count");
    let me = std::process::id() as i32;
    let mut moved = MOVED.lock().unwrap();
    let (mut out, mut back) = (0, 0);
    for i in 0..n {
        let app = msg!(Id; apps, "objectAtIndex:", i => usize);
        if msg!(isize; app, "activationPolicy") != 0 {
            continue; // regular apps only
        }
        let pid = msg!(i32; app, "processIdentifier");
        if pid == me {
            continue;
        }
        let ax = AXUIElementCreateApplication(pid);
        if ax.is_null() {
            continue;
        }
        let mut wins: CFTypeRef = std::ptr::null();
        if AXUIElementCopyAttributeValue(ax, nsstring("AXWindows"), &mut wins) == 0 && !wins.is_null() {
            for j in 0..CFArrayGetCount(wins) {
                let w = CFArrayGetValueAtIndex(wins, j);
                let (Some((x, y)), Some((ww, wh))) = (get_point(w, "AXPosition", AX_POINT), get_point(w, "AXSize", AX_SIZE)) else {
                    continue;
                };
                let (cx, cy) = (x + ww / 2.0, y + wh / 2.0);
                let Some(on) = ds.iter().find(|d| d.rect.contains(cx, cy)) else { continue };
                let rec = moved.iter().position(|m| CFEqual(m.win, w));
                if !is_vis(on) {
                    let (nx, ny) = map(x, y, ww, wh, &on.rect, &home.rect);
                    if set_pos(w, nx, ny) {
                        out += 1;
                        if rec.is_none() {
                            moved.push(Moved { win: CFRetain(w), from: on.key.clone() });
                        }
                    }
                } else if let Some(k) = rec {
                    if let Some(src) = ds.iter().find(|d| d.key == moved[k].from && is_vis(d)) {
                        if src.key != on.key {
                            let (nx, ny) = map(x, y, ww, wh, &on.rect, &src.rect);
                            if set_pos(w, nx, ny) {
                                back += 1;
                            }
                        }
                        let m = moved.remove(k);
                        CFRelease(m.win);
                    }
                }
            }
            CFRelease(wins);
        }
        CFRelease(ax);
    }
    // Forget windows whose source display no longer exists at all.
    moved.retain(|m| {
        let keep = ds.iter().any(|d| d.key == m.from);
        if !keep {
            CFRelease(m.win);
        }
        keep
    });
    if out + back > 0 {
        info!("windows: {out} moved to {}, {back} moved back", home.key);
    }
    msg!((); pool, "drain");
}
