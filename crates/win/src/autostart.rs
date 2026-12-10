//! Start with Windows.
//!
//! * Default: HKCU\...\Run (no admin needed).
//! * `glide.exe --install-task` (run as admin once): a logon scheduled task
//!   with highest privileges.  Recommended: a non-elevated app cannot see
//!   keyboard input while an elevated window (Task Manager, installers, some
//!   games' launchers) is focused — this is a Windows rule (UIPI).

use std::ptr::null_mut;
use windows_sys::Win32::System::Registry::*;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "glide";
/// The Run value from before the rename (monkvm).
const LEGACY_NAME: &str = "monkvm";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Windows privacy blocks microphone access for desktop apps (then glide
/// captures only silence).  Checks the user and machine switches.
pub fn mic_blocked() -> bool {
    const K: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let deny = |root: HKEY, path: &str| unsafe {
        let mut buf = [0u16; 16];
        let mut size = (buf.len() * 2) as u32;
        RegGetValueW(root, wide(path).as_ptr(), wide("Value").as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as _, &mut size) == 0
            && String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]).eq_ignore_ascii_case("Deny")
    };
    let np = format!("{K}\\NonPackaged");
    deny(HKEY_LOCAL_MACHINE, K) || deny(HKEY_CURRENT_USER, K) || deny(HKEY_CURRENT_USER, &np)
}

pub fn enabled() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(NAME).as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0
    }
}

/// "Start with Windows" was on under the old name (monkvm).
pub fn legacy_enabled() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(LEGACY_NAME).as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0
    }
}

pub fn remove_legacy() {
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(LEGACY_NAME).as_ptr());
    }
}

pub fn set(on: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    set_path(on, &exe)
}

pub fn set_path(on: bool, exe: &std::path::Path) -> Result<(), String> {
    unsafe {
        if on {
            let v = wide(&format!("\"{}\"", exe.display()));
            let r = RegSetKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(NAME).as_ptr(), REG_SZ, v.as_ptr() as _, (v.len() * 2) as u32);
            if r != 0 {
                return Err(format!("RegSetKeyValue {r}"));
            }
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(NAME).as_ptr());
            if r != 0 && r != 2 {
                return Err(format!("RegDeleteKeyValue {r}"));
            }
        }
    }
    Ok(())
}

pub fn install_task() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let st = std::process::Command::new("schtasks")
        .args(["/Create", "/F", "/TN", "glide", "/SC", "ONLOGON", "/RL", "HIGHEST", "/TR"])
        .arg(format!("\"{}\"", exe.display()))
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("schtasks failed (run this once as administrator)".into());
    }
    let _ = set(false); // avoid starting twice
    Ok(())
}

pub fn uninstall_task() -> Result<(), String> {
    let st = std::process::Command::new("schtasks").args(["/Delete", "/F", "/TN", "glide"]).status().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else {
        Err("schtasks /Delete failed".into())
    }
}

// ------------------------------------------------- tray icon on the taskbar --
//
// Windows 11 keeps per-icon settings under HKCU\Control Panel\
// NotifyIconSettings\<id> (ExecutablePath, IsPromoted).  IsPromoted = 1 shows
// the icon next to the clock instead of in the overflow ("^") menu.  The key
// appears once the icon has been shown; Windows 10 has no such key.

const NOTIFY: &str = r"Control Panel\NotifyIconSettings";

unsafe fn our_icon_keys() -> Vec<String> {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name = std::path::Path::new(&exe).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    icon_keys(&exe, &name, "glide")
}

/// Was the old (monkvm) tray icon set to show next to the clock?
pub fn legacy_tray_pinned() -> bool {
    unsafe { icon_keys("", "monkvm.exe", "monkvm").iter().any(|k| promoted(k)) }
}

unsafe fn promoted(k: &str) -> bool {
    let mut v = 0u32;
    let mut size = 4u32;
    RegGetValueW(HKEY_CURRENT_USER, wide(k).as_ptr(), wide("IsPromoted").as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut _ as _, &mut size) == 0 && v == 1
}

unsafe fn icon_keys(exe: &str, name: &str, folder: &str) -> Vec<String> {
    let mut root: HKEY = null_mut();
    if RegOpenKeyExW(HKEY_CURRENT_USER, wide(NOTIFY).as_ptr(), 0, KEY_READ, &mut root) != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 128];
        let mut len = buf.len() as u32;
        if RegEnumKeyExW(root, i, buf.as_mut_ptr(), &mut len, null_mut(), null_mut(), null_mut(), null_mut()) != 0 {
            break;
        }
        i += 1;
        let sub = String::from_utf16_lossy(&buf[..len as usize]);
        let mut val = [0u16; 1024];
        let mut size = (val.len() * 2) as u32;
        let path = format!(r"{NOTIFY}\{sub}");
        if RegGetValueW(HKEY_CURRENT_USER, wide(&path).as_ptr(), wide("ExecutablePath").as_ptr(), RRF_RT_REG_SZ, null_mut(), val.as_mut_ptr() as _, &mut size) == 0 {
            let p = String::from_utf16_lossy(&val[..(size as usize / 2).saturating_sub(1)]).to_lowercase();
            // Exact path, or (known-folder prefixed paths) the same file name
            // in our folder.
            if (!exe.is_empty() && p == exe) || (p.ends_with(&format!(r"\{name}")) && p.contains(folder)) {
                out.push(path);
            }
        }
    }
    RegCloseKey(root);
    out
}

/// None = Windows has no setting for it (Windows 10, or not shown yet).
pub fn tray_pinned() -> Option<bool> {
    unsafe {
        let keys = our_icon_keys();
        if keys.is_empty() {
            return None;
        }
        Some(keys.iter().any(|k| promoted(k)))
    }
}

pub fn set_tray_pinned(on: bool) -> Result<(), String> {
    unsafe {
        let keys = our_icon_keys();
        if keys.is_empty() {
            return Err("Windows has no taskbar setting for this icon (Windows 10?)".into());
        }
        let v: u32 = on as u32;
        for k in keys {
            let r = RegSetKeyValueW(HKEY_CURRENT_USER, wide(&k).as_ptr(), wide("IsPromoted").as_ptr(), REG_DWORD, &v as *const _ as _, 4);
            if r != 0 {
                return Err(format!("RegSetKeyValue {r}"));
            }
        }
        Ok(())
    }
}
