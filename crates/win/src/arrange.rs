//! Keep Windows usable when a monitor shows the Mac:
//! * the main (primary) display moves to a monitor Windows can actually see
//!   (the configured primary when visible, else the remaining one), and back;
//! * windows left on a monitor that now shows the Mac are moved to a visible
//!   one, and moved back when that monitor returns to Windows.
//!
//! Runs on its own short-lived thread after an input switch, never in the
//! input path.

use crate::shared::*;
use glide_core::layout::{Computer, Rect};
use glide_core::{info, warn};
use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Windows we moved: hwnd -> (display key it came from, its normal rect there).
static MOVED: Mutex<Option<HashMap<isize, (String, RECT)>>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());
const PRIMARY_ENABLED: bool = true;

pub fn after_switch(shared: &Arc<Shared>) {
    arrange(shared, Duration::from_millis(300), false);
}

/// Glide started or Windows woke up: also ask the monitors whether they are
/// on.  A monitor switched off with its button can stay in Windows' layout,
/// and the main display with it.  (Only then: right after an input switch a
/// monitor does not answer and would look off.)
pub fn after_start(shared: &Arc<Shared>, delay: Duration) {
    arrange(shared, delay, true);
}

/// Keys of the Windows displays whose monitor is off.  Only monitors
/// that answer standard DDC while on can tell.
fn switched_off(sh: &Shared) -> Vec<String> {
    let vis: Vec<String> = displays(sh).into_iter().filter(|d| d.3).map(|d| d.0).collect();
    if vis.len() < 2 {
        return Vec::new(); // nothing to choose from
    }
    let cfg = sh.cfg.read().unwrap().clone();
    let cache = sh.win_displays.lock().unwrap().clone();
    let mut off = Vec::new();
    for d in cache.iter().filter(|d| vis.contains(&d.os.key)) {
        let speaks_ddc = cfg
            .monitors
            .iter()
            .find(|m| glide_core::edid::key_matches(&m.id, &d.os.key))
            .is_some_and(|m| m.switches.iter().any(|s| s.method == "ddc"));
        if d.os.builtin || !speaks_ddc {
            continue;
        }
        // 1 = on, 2..5 = standby, off.
        let mut state = crate::ddc::ddc_get(d, 0xD6);
        if state.is_none() {
            std::thread::sleep(Duration::from_millis(1500));
            state = crate::ddc::ddc_get(d, 0xD6).or_else(|| crate::ddc::ddc_get(d, 0x60).map(|_| 1));
        }
        info!("monitor {}: power state {state:?}", d.os.key);
        if state.map_or(true, |s| (2..=5).contains(&(s & 0xFF))) {
            off.push(d.os.key.clone());
        }
    }
    if off.len() == vis.len() {
        off.clear();
    }
    off
}

fn arrange(shared: &Arc<Shared>, delay: Duration, ask_power: bool) {
    if crate::lockscreen::is_helper() {
        return;
    }
    let sh = shared.clone();
    std::thread::spawn(move || {
        let _g = BUSY.lock().unwrap();
        // Let the monitors settle (the switch itself is ~60 ms).
        std::thread::sleep(delay);
        let cfg = sh.cfg.read().unwrap().clone();
        // (The first version used ChangeDisplaySettingsEx per display and could
        // leave the layout half-applied; this one is a single SetDisplayConfig.)
        if cfg.windows.primary_follows && PRIMARY_ENABLED {
            let want = cfg.primary_id();
            let off = if ask_power { switched_off(&sh) } else { Vec::new() };
            if set_primary(&sh, &want, &off) {
                crate::hub::note_own_switch();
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
fn set_primary(sh: &Shared, want: &str, off: &[String]) -> bool {
    let ds = displays(sh);
    let vis: Vec<_> = ds.iter().filter(|d| d.3 && !off.contains(&d.0)).collect();
    if vis.is_empty() {
        return false; // everything shows the Mac: leave Windows alone
    }
    let target = vis
        .iter()
        .find(|d| glide_core::edid::key_matches(want, &d.0))
        .or_else(|| vis.first())
        .copied();
    let Some(t) = target else { return false };
    if t.1.is_empty() {
        return false;
    }
    unsafe { make_primary(&t.1, &t.0) }
}

/// Make a display primary with SetDisplayConfig: the new primary must sit at
/// 0,0, so every active display is shifted by the same amount in one atomic
/// change (the relative layout stays exactly as the user arranged it).
unsafe fn make_primary(gdi: &str, key: &str) -> bool {
    use windows_sys::Win32::Devices::Display::*;
    let (mut np, mut nm) = (0u32, 0u32);
    if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 {
        return false;
    }
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
    let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), null_mut());
    if r != 0 {
        warn!("primary: QueryDisplayConfig = {r}");
        return false;
    }
    paths.truncate(np as usize);
    modes.truncate(nm as usize);
    let mut origin = None;
    for p in &paths {
        let mut sn: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
        sn.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        sn.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        sn.header.adapterId = p.sourceInfo.adapterId;
        sn.header.id = p.sourceInfo.id;
        if DisplayConfigGetDeviceInfo(&mut sn.header) != 0 {
            continue;
        }
        let n = sn.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(sn.viewGdiDeviceName.len());
        let name = String::from_utf16_lossy(&sn.viewGdiDeviceName[..n]);
        if !name.eq_ignore_ascii_case(gdi) {
            continue;
        }
        let idx = p.sourceInfo.Anonymous.modeInfoIdx as usize;
        if let Some(m) = modes.get(idx) {
            if m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                origin = Some(m.Anonymous.sourceMode.position);
            }
        }
        break;
    }
    let Some(o) = origin else {
        warn!("primary: {gdi} not found in the active display config");
        return false;
    };
    if o.x == 0 && o.y == 0 {
        return false; // already primary
    }
    for m in modes.iter_mut() {
        if m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            m.Anonymous.sourceMode.position.x -= o.x;
            m.Anonymous.sourceMode.position.y -= o.y;
        }
    }
    let r = SetDisplayConfig(
        np,
        paths.as_ptr(),
        nm,
        modes.as_mut_ptr(),
        SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES,
    );
    info!("main display -> {key} ({gdi}) shift {},{} result={r}", -o.x, -o.y);
    r == 0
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
