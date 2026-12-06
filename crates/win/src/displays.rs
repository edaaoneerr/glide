//! Enumerate Windows displays with their EDID identity.
//!
//! QueryDisplayConfig gives the EDID manufacturer/product of every active
//! target and the GDI name (\\.\DISPLAYn) of its source; EnumDisplayMonitors
//! gives the HMONITOR and rectangle per GDI name.  The process is per-monitor
//! DPI aware (v2), so rectangles are physical pixels.

use monkvm_core::edid;
use monkvm_core::layout::{OsDisplay, Rect};
use std::ptr::null_mut;
use windows_sys::Win32::Devices::Display::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;

#[derive(Clone, Debug)]
pub struct WinDisplay {
    pub os: OsDisplay,
    pub gdi_name: String,
    pub hmonitor: isize,
    /// 1-based index winddc/ControlMyMonitor-style tools would use right now.
    pub winddc_index: usize,
}

fn wstr(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

struct Target {
    gdi: String,
    key: String,
    friendly: String,
}

unsafe fn targets() -> Vec<Target> {
    let mut out = Vec::new();
    let mut np = 0u32;
    let mut nm = 0u32;
    if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
        return out;
    }
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
    if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), null_mut())
        != ERROR_SUCCESS
    {
        return out;
    }
    paths.truncate(np as usize);
    for p in &paths {
        let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
            continue;
        }
        let mut tgt: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
        tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        tgt.header.adapterId = p.targetInfo.adapterId;
        tgt.header.id = p.targetInfo.id;
        if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
            continue;
        }
        let internal = p.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL;
        let key = match edid::pnp_from_windows(tgt.edidManufactureId) {
            Some(pnp) => edid::display_key(&pnp, tgt.edidProductCodeId, None),
            None if internal => "BUILTIN".to_string(),
            None => format!("UNKNOWN{}", p.targetInfo.id),
        };
        out.push(Target { gdi: wstr(&src.viewGdiDeviceName), key, friendly: wstr(&tgt.monitorFriendlyDeviceName) });
    }
    out
}

struct Mon {
    h: HMONITOR,
    gdi: String,
    rect: RECT,
}

unsafe extern "system" fn enum_cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    let v = &mut *(lp as *mut Vec<Mon>);
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO) != 0 {
        v.push(Mon { h, gdi: wstr(&mi.szDevice), rect: mi.monitorInfo.rcMonitor });
    }
    1
}

fn physical_count(h: HMONITOR) -> usize {
    let mut n = 0u32;
    unsafe {
        if windows_sys::Win32::Devices::Display::GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n) == 0 {
            return 0;
        }
    }
    n as usize
}

pub fn enumerate() -> Vec<WinDisplay> {
    unsafe {
        let tg = targets();
        let mut mons: Vec<Mon> = Vec::new();
        EnumDisplayMonitors(null_mut(), std::ptr::null(), Some(enum_cb), &mut mons as *mut _ as LPARAM);
        let mut out = Vec::new();
        let mut ddc_index = 0usize;
        for m in &mons {
            let first_ddc = ddc_index + 1;
            ddc_index += physical_count(m.h);
            let rect = Rect::new(
                m.rect.left as f64,
                m.rect.top as f64,
                (m.rect.right - m.rect.left) as f64,
                (m.rect.bottom - m.rect.top) as f64,
            );
            let ts: Vec<&Target> = tg.iter().filter(|t| t.gdi.eq_ignore_ascii_case(&m.gdi)).collect();
            if ts.is_empty() {
                out.push(WinDisplay {
                    os: OsDisplay { key: format!("GDI:{}", m.gdi), name: m.gdi.clone(), rect, scale: 1.0, builtin: false },
                    gdi_name: m.gdi.clone(),
                    hmonitor: m.h as isize,
                    winddc_index: first_ddc,
                });
            }
            for (i, t) in ts.iter().enumerate() {
                out.push(WinDisplay {
                    os: OsDisplay {
                        key: t.key.clone(),
                        name: if t.friendly.is_empty() { m.gdi.clone() } else { t.friendly.clone() },
                        rect,
                        scale: 1.0,
                        builtin: t.key == "BUILTIN",
                    },
                    gdi_name: m.gdi.clone(),
                    hmonitor: m.h as isize,
                    winddc_index: first_ddc + i,
                });
            }
        }
        out
    }
}
