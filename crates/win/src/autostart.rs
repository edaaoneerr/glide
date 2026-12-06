//! Start with Windows.
//!
//! * Default: HKCU\...\Run (no admin needed).
//! * `monkvm.exe --install-task` (run as admin once): a logon scheduled task
//!   with highest privileges.  Recommended: a non-elevated app cannot see
//!   keyboard input while an elevated window (Task Manager, installers, some
//!   games' launchers) is focused — this is a Windows rule (UIPI).

use std::ptr::null_mut;
use windows_sys::Win32::System::Registry::*;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "monkvm";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn enabled() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN).as_ptr(), wide(NAME).as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0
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
        .args(["/Create", "/F", "/TN", "monkvm", "/SC", "ONLOGON", "/RL", "HIGHEST", "/TR"])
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
    let st = std::process::Command::new("schtasks").args(["/Delete", "/F", "/TN", "monkvm"]).status().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else {
        Err("schtasks /Delete failed".into())
    }
}
