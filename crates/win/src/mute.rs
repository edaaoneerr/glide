//! "Sadece Mac" headset mode: Windows' own app sounds are muted (per app, in
//! the Windows volume mixer) so only the Mac is heard.  monkvm's own playback
//! of the Mac sound is never muted.
//!
//! Everything we mute is written to `muted.txt` first, and unmuted again when
//! the mode ends, on quit, and on the next start if monkvm was killed while the
//! mode was on.  Sessions the user had muted themselves are left alone.

use monkvm_core::{info, warn};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::{Interface, PWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static FILE: OnceLock<PathBuf> = OnceLock::new();
/// Session identifiers (stable per app) that we muted and must unmute.
static MUTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the watcher.  Restores anything left muted by a previous run.
pub fn init(dir: PathBuf) {
    let file = dir.join("muted.txt");
    let prev: HashSet<String> = std::fs::read_to_string(&file)
        .map(|s| s.lines().filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default();
    if !prev.is_empty() {
        info!("mute: {} app(s) left muted by the last run, restoring", prev.len());
    }
    *MUTED.lock().unwrap() = Some(prev);
    let _ = FILE.set(file);
    if !STARTED.swap(true, Ordering::SeqCst) {
        let _ = std::thread::Builder::new().name("mute".into()).spawn(run);
    }
}

/// Turn "only Mac sound" on or off.
pub fn set(on: bool) {
    if ACTIVE.swap(on, Ordering::SeqCst) != on {
        info!("mute: Windows app sounds {}", if on { "muted (only Mac)" } else { "restored" });
    }
}

/// Unmute everything right away (on quit).
pub fn restore_now() {
    ACTIVE.store(false, Ordering::SeqCst);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = pass(false, &mut HashSet::new());
    }
}

fn save(set: &HashSet<String>) {
    if let Some(f) = FILE.get() {
        let r = if set.is_empty() {
            match std::fs::remove_file(f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            std::fs::write(f, set.iter().cloned().collect::<Vec<_>>().join("\n"))
        };
        if let Err(e) = r {
            warn!("mute: saving {}: {e}", f.display());
        }
    }
}

fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // Instances already handled in this "only Mac" period: a session the user
    // unmutes by hand is not muted again.
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        let on = ACTIVE.load(Ordering::SeqCst);
        if !on {
            seen.clear();
        }
        let pending = MUTED.lock().unwrap().as_ref().is_some_and(|m| !m.is_empty());
        if on || pending {
            if let Err(e) = unsafe { pass(on, &mut seen) } {
                warn!("mute: {e}");
            }
        }
        std::thread::sleep(Duration::from_millis(if on { 1000 } else { 2000 }));
    }
}

unsafe fn take_str(p: PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// One sweep over the sessions of the default playback device.
unsafe fn pass(mute: bool, seen: &mut HashSet<String>) -> windows::core::Result<()> {
    let me = std::process::id();
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
    let list = mgr.GetSessionEnumerator()?;
    let mut guard = MUTED.lock().unwrap();
    let muted = guard.get_or_insert_with(HashSet::new);
    let mut changed = false;
    for i in 0..list.GetCount()? {
        let Ok(c) = list.GetSession(i) else { continue };
        let Ok(c2) = c.cast::<IAudioSessionControl2>() else { continue };
        let Ok(vol) = c.cast::<ISimpleAudioVolume>() else { continue };
        if c2.GetProcessId().unwrap_or(0) == me {
            continue;
        }
        let Ok(id) = c2.GetSessionIdentifier().map(|p| take_str(p)) else { continue };
        let inst = c2.GetSessionInstanceIdentifier().map(|p| take_str(p)).unwrap_or_else(|_| id.clone());
        let is_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        if mute {
            if !seen.insert(inst) || is_muted {
                continue; // handled already, or muted by the user
            }
            // Record before muting, so a crash can never leave it muted for good.
            if muted.insert(id.clone()) {
                save(muted);
            }
            if vol.SetMute(true, std::ptr::null()).is_ok() {
                changed = true;
            }
        } else if muted.contains(&id) {
            if is_muted {
                let _ = vol.SetMute(false, std::ptr::null());
            }
            muted.remove(&id);
            changed = true;
        }
    }
    if changed {
        save(muted);
    }
    Ok(())
}
