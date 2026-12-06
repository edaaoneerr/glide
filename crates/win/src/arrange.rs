//! Keep Windows usable when a monitor shows the Mac:
//! * the main (primary) display moves to a monitor Windows can actually see
//!   (the configured primary when visible, else the remaining one), and back;
//! * windows left on a monitor that now shows the Mac are moved to a visible
//!   one, and moved back when that monitor returns to Windows.
//!
//! Runs on its own short-lived thread after an input switch, never in the
//! input path.

use crate::shared::*;
use monkvm_core::layout::{Computer, Rect};
use monkvm_core::{info, warn};
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Windows we moved: hwnd -> (display key it came from, its normal rect there).
static MOVED: Mutex<Option<HashMap<isize, (String, RECT)>>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());
const PRIMARY_ENABLED: bool = false;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn after_switch(shared: &Arc<Shared>) {
    let sh = shared.clone();
    std::thread::spawn(move || {
        let _g = BUSY.lock().unwrap();
        // Let the monitors settle (the switch itself is ~60 ms).
        std::thread::sleep(Duration::from_millis(300));
        let cfg = sh.cfg.read().unwrap().clone();
        // Changing the Windows main display is switched off: on the real PC
        // it left the layout half-applied (DISP_CHANGE_FAILED going back to
        // the LG) and broke NVAPI switching.  Needs a SetDisplayConfig rework.
        if cfg.windows.primary_follows && PRIMARY_ENABLED {
            if set_primary(&sh, &cfg.mac.primary) {
                // Wait for Windows to apply the new layout, then re-read it.
                std::thread::sleep(Duration::from_millis(700));
                crate::hub::refresh_win_displays(&sh);
            }
        }
        if cfg.windows.move_windows {
            move_windows(&sh);
        }
    });
}

/// Displays of Windows: (key, gdi name, rect, visible).
fn displays(sh: &Shared) -> Vec<(String, String, Rect, bool)> {
    let w = sh.world.lock().unwrap();
    let cache = sh.win_displays.lock().unwrap();
    w.displays[Computer::Win.idx()]
        .iter()
        .map(|d| {
            let gdi = cache.iter().find(|c| c.os.key == d.key).map(|c| c.gdi_name.clone()).unwrap_or_default();
            (d.key.clone(), gdi, d.rect, w.display_visible(Computer::Win, d))
        })
        .collect()
}

/// Make the right visible display primary.  Returns true if it changed.
fn set_primary(sh: &Shared, want: &str) -> bool {
    let ds = displays(sh);
    let vis: Vec<_> = ds.iter().filter(|d| d.3).collect();
    if vis.is_empty() {
        return false; // everything shows the Mac: leave Windows alone
    }
    let target = vis
        .iter()
        .find(|d| monkvm_core::edid::key_matches(want, &d.0))
        .or_else(|| vis.first())
        .copied();
    let Some(t) = target else { return false };
    if t.2.x == 0.0 && t.2.y == 0.0 {
        return false;
    }
    let (ox, oy) = (t.2.x as i32, t.2.y as i32);
    unsafe {
        let mut ok = true;
        for d in &ds {
            if d.1.is_empty() {
                continue;
            }
            let name = wide(&d.1);
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
                ok = false;
                continue;
            }
            dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: d.2.x as i32 - ox, y: d.2.y as i32 - oy };
            dm.dmFields = DM_POSITION;
            let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
            if d.0 == t.0 {
                flags |= CDS_SET_PRIMARY;
            }
            let r = ChangeDisplaySettingsExW(name.as_ptr(), &dm, null_mut(), flags, null());
            if r != DISP_CHANGE_SUCCESSFUL {
                warn!("primary: {} -> {r}", d.1);
                ok = false;
            }
        }
        let r = ChangeDisplaySettingsExW(null(), null(), null_mut(), 0, null());
        info!("main display -> {} ({}) ok={}", t.0, t.1, ok && r == DISP_CHANGE_SUCCESSFUL);
        ok && r == DISP_CHANGE_SUCCESSFUL
    }
}

struct Top {
    hwnd: HWND,
    wp: WINDOWPLACEMENT,
    rect: RECT,
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
    let out = &mut *(lp as *mut Vec<Top>);
    if IsWindowVisible(hwnd) == 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
        return 1;
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW != 0 || GetWindowTextLengthW(hwnd) == 0 {
        return 1;
    }
    let mut cloaked: u32 = 0;
    DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
    if cloaked != 0 {
        return 1;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == std::process::id() {
        return 1;
    }
    let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    GetWindowPlacement(hwnd, &mut wp);
    let mut rect: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rect);
    out.push(Top { hwnd, wp, rect });
    1
}

fn display_of(ds: &[(String, String, Rect, bool)], r: &RECT) -> Option<usize> {
    let cx = (r.left + r.right) as f64 / 2.0;
    let cy = (r.top + r.bottom) as f64 / 2.0;
    ds.iter().position(|d| d.2.contains(cx, cy))
}

/// Map rect `r` from display `a` to display `b` keeping its relative position.
fn map(r: &RECT, a: &Rect, b: &Rect) -> RECT {
    let w = (r.right - r.left).min(b.w as i32);
    let h = (r.bottom - r.top).min(b.h as i32);
    let fx = ((r.left as f64 - a.x) / (a.w - w as f64).max(1.0)).clamp(0.0, 1.0);
    let fy = ((r.top as f64 - a.y) / (a.h - h as f64).max(1.0)).clamp(0.0, 1.0);
    let x = (b.x + fx * (b.w - w as f64).max(0.0)) as i32;
    let y = (b.y + fy * (b.h - h as f64).max(0.0)) as i32;
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

unsafe fn place(t: &Top, to: RECT) {
    let mut wp = t.wp;
    let dx = to.left - t.rect.left;
    let dy = to.top - t.rect.top;
    let maximized = wp.showCmd == SW_SHOWMAXIMIZED as u32 || IsZoomed(t.hwnd) != 0;
    let minimized = IsIconic(t.hwnd) != 0;
    if maximized || minimized {
        // Move the restored position; Windows maximizes on the new monitor.
        let n = &mut wp.rcNormalPosition;
        let (w, h) = (n.right - n.left, n.bottom - n.top);
        n.left += dx;
        n.top += dy;
        n.right = n.left + w;
        n.bottom = n.top + h;
        if maximized {
            ShowWindow(t.hwnd, SW_RESTORE);
        }
        SetWindowPlacement(t.hwnd, &wp);
        if maximized {
            ShowWindow(t.hwnd, SW_MAXIMIZE);
        }
    } else {
        SetWindowPos(t.hwnd, null_mut(), to.left, to.top, to.right - to.left, to.bottom - to.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn move_windows(sh: &Shared) {
    let ds = displays(sh);
    let Some(home) = ds.iter().position(|d| d.3 && d.2.x == 0.0 && d.2.y == 0.0).or_else(|| ds.iter().position(|d| d.3)) else {
        return; // nothing visible on Windows
    };
    let mut tops: Vec<Top> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut tops as *mut _ as LPARAM) };
    let mut moved_map = MOVED.lock().unwrap();
    let moved = moved_map.get_or_insert_with(HashMap::new);
    moved.retain(|h, _| unsafe { IsWindow(*h as HWND) } != 0);
    let (mut out, mut back) = (0, 0);
    for t in &tops {
        let Some(on) = display_of(&ds, &t.rect) else { continue };
        let key = t.hwnd as isize;
        if !ds[on].3 {
            // On a monitor that shows the Mac: bring it to the visible one.
            let to = map(&t.rect, &ds[on].2, &ds[home].2);
            moved.entry(key).or_insert((ds[on].0.clone(), t.rect));
            unsafe { place(t, to) };
            out += 1;
        } else if let Some((from, _)) = moved.get(&key).cloned() {
            // It came from a monitor that is visible again: put it back.
            if let Some(src) = ds.iter().position(|d| d.0 == from && d.3) {
                if src != on {
                    let to = map(&t.rect, &ds[on].2, &ds[src].2);
                    unsafe { place(t, to) };
                    back += 1;
                }
                moved.remove(&key);
            }
        }
    }
    if out + back > 0 {
        info!("windows: {out} moved to {}, {back} moved back", ds[home].0);
    }
}
