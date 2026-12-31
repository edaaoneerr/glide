//! In-app updates on the Mac from GitHub Releases (same channels as
//! Windows).  The zip is fetched with the system curl, so it carries no
//! quarantine flag; the signed app replaces the running bundle after this
//! process exits (a small shell helper waits for it), then opens again.
//! Accessibility permission stays: the Developer ID signature is the same.

use crate::agent;
use crate::ffi::on_main;
use glide_core::releases::{self, Release};
use glide_core::{info, warn};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Default)]
struct Status {
    available: Option<Release>,
    list: Vec<Release>,
    busy: bool,
    note: Option<String>,
}

static STATUS: Mutex<Status> = Mutex::new(Status { available: None, list: Vec::new(), busy: false, note: None });

pub fn state_json() -> serde_json::Value {
    let s = STATUS.lock().unwrap().clone();
    serde_json::json!({
        "available": s.available.as_ref().map(|a| a.version.clone()),
        "busy": s.busy,
        "note": s.note,
        "beta": glide_core::prefs::load(&agent::get().dir).beta,
        "versions": releases::menu(&s.list, 12),
    })
}

fn refresh() {
    on_main(Box::new(|| unsafe { crate::panel::render() }));
}

fn tr(en: &str, trk: &str) -> String {
    glide_core::prefs::pick(crate::ui::turkish(), en, trk).to_string()
}

fn fetch() -> Result<Vec<Release>, String> {
    let out = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", "-A", "glide-updater", releases::LIST_URL])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("curl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    releases::parse(&out.stdout, releases::MAC_ASSETS)
}

/// False if GitHub could not be asked.
pub fn check() -> bool {
    let beta = glide_core::prefs::load(&agent::get().dir).beta;
    let got = fetch();
    let ok = got.is_ok();
    match got {
        Ok(list) => {
            let a = releases::pick(&list, glide_core::VERSION, beta).cloned();
            if let Some(r) = &a {
                info!("update: v{} available", r.version);
            }
            let mut s = STATUS.lock().unwrap();
            s.available = a;
            s.list = list;
        }
        Err(e) => info!("update check: {e}"),
    }
    refresh();
    ok
}

pub fn check_async() {
    std::thread::spawn(check);
}

pub fn set_beta(beta: bool) {
    glide_core::prefs::set_beta(&agent::get().dir, beta);
    check_async();
}

/// Look once after start (the network may need a moment after signing in).
pub fn run() {
    std::thread::sleep(Duration::from_secs(5));
    for wait in [15, 60, 0] {
        if check() || wait == 0 {
            return;
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// The panel was opened: look again (once a minute at most, never on a timer).
pub fn panel_opened() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut l = LAST.lock().unwrap();
        if l.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        *l = Some(std::time::Instant::now());
    }
    check_async();
}

fn q(p: &std::path::Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

/// The app always lives in Glide.app: if this copy runs from a bundle with
/// another name (an older build's name), move it to Glide.app next to it
/// and start it from there (after this process exits).  True = this process
/// should quit.
pub fn ensure_bundle_name(dir: &std::path::Path) -> bool {
    let Some(app) = bundle() else { return false };
    let name = app.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    if name == "Glide.app" {
        return false;
    }
    let dest = app.with_file_name("Glide.app");
    let failed = dir.join("rename-failed");
    // A case-only change (glide.app) is the same folder on a case-insensitive disk.
    if (!name.eq_ignore_ascii_case("Glide.app") && dest.exists()) || failed.exists() {
        return false;
    }
    let script = format!(
        "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done\n\
         if mv {app} {dest}; then open {dest}; else touch {failed}; open {app}; fi\n",
        pid = std::process::id(),
        app = q(&app),
        dest = q(&dest),
        failed = q(&failed),
    );
    match Command::new("/bin/sh").arg("-c").arg(script).spawn() {
        Ok(_) => {
            info!("moving {} to {}", app.display(), dest.display());
            true
        }
        Err(e) => {
            warn!("rename to Glide.app: {e}");
            false
        }
    }
}

/// The .app bundle this process runs from.
fn bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.parent()?.parent()?.parent()?.to_path_buf();
    (app.extension().and_then(|e| e.to_str()) == Some("app")).then_some(app)
}

pub fn install(version: Option<String>) {
    {
        let mut s = STATUS.lock().unwrap();
        if s.busy {
            return;
        }
        s.busy = true;
        s.note = Some(tr("Downloading…", "İndiriliyor…"));
    }
    refresh();
    std::thread::spawn(move || {
        let r = do_install(version);
        let mut s = STATUS.lock().unwrap();
        s.busy = false;
        match r {
            Ok(()) => s.note = Some(tr("Restarting…", "Yeniden başlatılıyor…")),
            Err(e) => {
                warn!("update: {e}");
                s.note = Some(format!("{}: {e}", tr("Update failed", "Güncellenemedi")));
            }
        }
        drop(s);
        refresh();
    });
}

fn do_install(version: Option<String>) -> Result<(), String> {
    let list = {
        let l = STATUS.lock().unwrap().list.clone();
        if l.is_empty() {
            fetch()?
        } else {
            l
        }
    };
    let rel = match version {
        Some(v) => releases::find(&list, &v).cloned().ok_or(format!("v{v} not found"))?,
        None => {
            let beta = glide_core::prefs::load(&agent::get().dir).beta;
            releases::pick(&list, glide_core::VERSION, beta).cloned().ok_or("up to date")?
        }
    };
    let app = bundle().ok_or("not running from an .app bundle")?;
    let work = std::env::temp_dir().join(format!("glide-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let zip = work.join("glide-mac.zip");
    let st = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--max-time", "300", "-o"])
        .arg(&zip)
        .arg(&rel.url)
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("download failed".into());
    }
    let st = Command::new("/usr/bin/ditto").arg("-x").arg("-k").arg(&zip).arg(&work).status().map_err(|e| e.to_string())?;
    let new_app = work.join("Glide.app");
    if !st.success() || !new_app.join("Contents/MacOS/glide").exists() {
        return Err("the download is not a Glide.app".into());
    }
    let _ = Command::new("/usr/bin/xattr").args(["-dr", "com.apple.quarantine"]).arg(&new_app).status();
    releases::backup_config(&agent::get().dir, glide_core::VERSION, &rel.version);
    // Swap after we exit; keep the old bundle if anything fails.  The new
    // version always lives in Glide.app.
    let dest = app.with_file_name("Glide.app");
    let old = app.with_extension("app.old");
    let script = format!(
        "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done\n\
         rm -rf {old}\n\
         if mv {app} {old}; then\n\
           if mv {new} {dest}; then rm -rf {old}; else mv {old} {app}; fi\n\
         fi\n\
         if [ -d {dest} ]; then open {dest}; else open {app}; fi\n\
         rm -rf {work}\n",
        pid = std::process::id(),
        old = q(&old),
        app = q(&app),
        dest = q(&dest),
        new = q(&new_app),
        work = q(&work),
    );
    Command::new("/bin/sh").arg("-c").arg(script).spawn().map_err(|e| format!("helper: {e}"))?;
    info!("update: v{} -> v{}, restarting", glide_core::VERSION, rel.version);
    on_main(Box::new(crate::ui::quit));
    Ok(())
}
