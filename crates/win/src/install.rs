//! monkvm lives in one fixed place: %LOCALAPPDATA%\Programs\monkvm\monkvm.exe
//! (per user, no admin).  Windows remembers the firewall answer for a path,
//! so keeping the path fixed means the "allow on networks" question is asked
//! once, not after every update.
//!
//! Started from anywhere else (Downloads), monkvm copies itself there, drops
//! the "downloaded from the internet" mark, points "start with Windows" and a
//! Start menu shortcut at it, starts that copy and exits.  Settings stay in
//! %APPDATA%\monkvm and are not touched.

use monkvm_core::{info, warn};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MUTEX: &str = "Local\\monkvm-single-instance";

pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join("monkvm")
}

pub fn exe() -> PathBuf {
    dir().join("monkvm.exe")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    n(a) == n(b)
}

/// Is another monkvm running?
pub fn other_instance() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        let h = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(MUTEX).as_ptr());
        if h.is_null() {
            false
        } else {
            CloseHandle(h);
            true
        }
    }
}

/// Ask a running monkvm to quit and wait until it has.
pub fn stop_other(timeout: Duration) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
    let t = Instant::now();
    unsafe {
        let h = FindWindowW(wide("monkvm_tray").as_ptr(), std::ptr::null());
        if !h.is_null() {
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
    }
    while other_instance() {
        if t.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Wait for the previous instance to exit (after an update restart).
pub fn wait_other(timeout: Duration) {
    let t = Instant::now();
    while other_instance() && t.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Remove the "downloaded from the internet" mark (Zone.Identifier stream).
pub fn unblock(p: &Path) {
    let s = format!("{}:Zone.Identifier", p.display());
    unsafe {
        windows_sys::Win32::Storage::FileSystem::DeleteFileW(wide(&s).as_ptr());
    }
}

fn installed_version() -> Option<String> {
    std::fs::read_to_string(dir().join("version.txt")).ok().map(|s| s.trim().to_string())
}

pub fn write_version() {
    let _ = std::fs::write(dir().join("version.txt"), monkvm_core::VERSION);
}

/// Called first thing on a normal start.  Returns true if this process
/// should exit because the installed copy was started instead.
pub fn ensure_installed() -> bool {
    if std::env::var_os("MONKVM_PORTABLE").is_some() {
        return false;
    }
    let Ok(me) = std::env::current_exe() else { return false };
    let target = exe();
    if same_path(&me, &target) {
        // Leftover from an update.
        let _ = std::fs::remove_file(dir().join("monkvm.old.exe"));
        if installed_version().as_deref() != Some(monkvm_core::VERSION) {
            write_version();
        }
        return false;
    }
    // Never replace a newer installed copy with an older download.
    if target.exists() {
        if let Some(v) = installed_version() {
            if v == monkvm_core::VERSION || monkvm_core::version_newer(&v, monkvm_core::VERSION) {
                info!("install: v{v} already installed, starting it");
                return launch(&target, &[]);
            }
        }
    }
    match install_from(&me) {
        Ok(()) => launch(&target, &[]),
        Err(e) => {
            warn!("install: {e}; running from {}", me.display());
            false
        }
    }
}

fn install_from(me: &Path) -> Result<(), String> {
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    if other_instance() && !stop_other(Duration::from_secs(8)) {
        return Err("the running monkvm did not quit".into());
    }
    let target = exe();
    let tmp = d.join("monkvm.new.exe");
    std::fs::copy(me, &tmp).map_err(|e| format!("copy: {e}"))?;
    unblock(&tmp);
    // A just-exited exe can stay locked for a moment.
    let mut last = String::new();
    for _ in 0..30 {
        match std::fs::rename(&tmp, &target) {
            Ok(()) => {
                last.clear();
                break;
            }
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    if !last.is_empty() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("replace {}: {last}", target.display()));
    }
    write_version();
    info!("install: installed v{} to {}", monkvm_core::VERSION, target.display());
    after_install(&target);
    Ok(())
}

/// Point autostart and the Start menu at the installed copy.
fn after_install(target: &Path) {
    if crate::autostart::enabled() {
        if let Err(e) = crate::autostart::set_path(true, target) {
            warn!("install: autostart: {e}");
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let lnk = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\monkvm.lnk");
        let ps = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Save()",
            lnk.display().to_string().replace('\'', "''"),
            target.display().to_string().replace('\'', "''"),
            dir().display().to_string().replace('\'', "''"),
        );
        let r = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if !matches!(r, Ok(s) if s.success()) {
            warn!("install: Start menu shortcut not created");
        }
    }
}

pub fn launch(exe: &Path, args: &[&str]) -> bool {
    match std::process::Command::new(exe).args(args).current_dir(dir()).spawn() {
        Ok(_) => true,
        Err(e) => {
            warn!("install: start {}: {e}", exe.display());
            false
        }
    }
}
