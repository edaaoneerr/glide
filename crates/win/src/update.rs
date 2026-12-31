//! In-app updates from GitHub Releases.  Glide downloads the new exe itself,
//! so it carries no "downloaded from the internet" mark (no SmartScreen
//! prompt), and swaps it in at the fixed install path (no new firewall prompt).

use crate::shared::Shared;
use glide_core::{info, warn};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

use glide_core::releases::Release;

#[derive(Clone, Default)]
pub struct Status {
    /// Update to offer (newer, in the chosen channel).
    pub available: Option<Release>,
    /// Every release with a Windows build (for going back / forward on purpose).
    pub list: Vec<Release>,
    pub busy: bool,
    pub note: Option<String>,
}

static STATUS: Mutex<Status> = Mutex::new(Status { available: None, list: Vec::new(), busy: false, note: None });

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

pub fn state_json(shared: &Shared) -> serde_json::Value {
    let s = status();
    serde_json::json!({
        "available": s.available.as_ref().map(|a| a.version.clone()),
        "busy": s.busy,
        "note": s.note,
        "beta": glide_core::prefs::load(&shared.dir).beta,
        "versions": glide_core::releases::menu(&s.list, 12),
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// HTTPS GET with the system's TLS and proxy settings (WinHTTP).
pub fn http_get(url: &str, accept: &str) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("https only")?;
    let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
    unsafe {
        let ses = WinHttpOpen(wide("glide-updater").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0);
        if ses.is_null() {
            return Err("WinHttpOpen".into());
        }
        let _ = WinHttpSetTimeouts(ses, 10_000, 10_000, 20_000, 60_000);
        let con = WinHttpConnect(ses, wide(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT as u16, 0);
        let req = if con.is_null() {
            std::ptr::null_mut()
        } else {
            WinHttpOpenRequest(con, wide("GET").as_ptr(), wide(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE)
        };
        let close = || {
            if !req.is_null() {
                WinHttpCloseHandle(req);
            }
            if !con.is_null() {
                WinHttpCloseHandle(con);
            }
            WinHttpCloseHandle(ses);
        };
        if req.is_null() {
            close();
            return Err(format!("connect {host}"));
        }
        let hdr = wide(&format!("Accept: {accept}\r\n"));
        let ok = WinHttpSendRequest(req, hdr.as_ptr(), u32::MAX, std::ptr::null(), 0, 0, 0) != 0
            && WinHttpReceiveResponse(req, std::ptr::null_mut()) != 0;
        if !ok {
            close();
            return Err(format!("request to {host} failed"));
        }
        let mut code = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut code as *mut u32 as *mut _,
            &mut len,
            std::ptr::null_mut(),
        );
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req, &mut avail) == 0 || avail == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + avail as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(req, body[start..].as_mut_ptr() as *mut _, avail, &mut read) == 0 {
                body.truncate(start);
                break;
            }
            body.truncate(start + read as usize);
            if body.len() > 200 * 1024 * 1024 {
                break;
            }
        }
        close();
        if code != 200 {
            return Err(format!("HTTP {code} from {host}"));
        }
        Ok(body)
    }
}

fn fetch() -> Result<Vec<Release>, String> {
    let body = http_get(glide_core::releases::LIST_URL, "application/vnd.github+json")?;
    glide_core::releases::parse(&body, glide_core::releases::WIN_ASSETS)
}

/// False if GitHub could not be asked.
pub fn check(shared: &Arc<Shared>) -> bool {
    let beta = glide_core::prefs::load(&shared.dir).beta;
    let got = fetch();
    let ok = got.is_ok();
    match got {
        Ok(list) => {
            let a = glide_core::releases::pick(&list, glide_core::VERSION, beta).cloned();
            let mut s = STATUS.lock().unwrap();
            if let Some(r) = &a {
                if s.available.as_ref().map(|x| &x.version) != Some(&r.version) {
                    info!("update: v{} available{}", r.version, if r.prerelease { " (test build)" } else { "" });
                }
            }
            s.available = a;
            s.list = list;
        }
        Err(e) => info!("update check: {e}"),
    }
    shared.tray_refresh();
    ok
}

/// Switch the channel (panel) and look again.
pub fn set_beta(shared: &Arc<Shared>, beta: bool) {
    glide_core::prefs::set_beta(&shared.dir, beta);
    let sh = shared.clone();
    std::thread::spawn(move || check(&sh));
}

/// Look once after start (the network may need a moment after signing in).
pub fn run(shared: Arc<Shared>) {
    std::thread::sleep(Duration::from_secs(5));
    for wait in [15, 60, 0] {
        if check(&shared) || wait == 0 {
            return;
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// The panel was opened (here or on the Mac): look again.  Never on a timer.
pub fn panel_opened(shared: &Arc<Shared>) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut l = LAST.lock().unwrap();
        // Opening it again and again asks GitHub once a minute at most
        // (GitHub allows 60 questions an hour).
        if l.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        *l = Some(std::time::Instant::now());
    }
    let sh = shared.clone();
    std::thread::spawn(move || check(&sh));
}

/// Download, swap the exe and restart.  `version`: a specific release
/// (also older ones, to go back); None = the offered update.
pub fn install(shared: Arc<Shared>, version: Option<String>) {
    {
        let mut s = STATUS.lock().unwrap();
        if s.busy {
            return;
        }
        s.busy = true;
        s.note = Some(tr(&shared, "Downloading…", "İndiriliyor…"));
    }
    shared.tray_refresh();
    std::thread::spawn(move || {
        let r = do_install(&shared, version);
        let mut s = STATUS.lock().unwrap();
        s.busy = false;
        match r {
            Ok(()) => s.note = Some(tr(&shared, "Restarting…", "Yeniden başlatılıyor…")),
            Err(e) => {
                warn!("update: {e}");
                s.note = Some(format!("{}: {e}", tr(&shared, "Update failed", "Güncellenemedi")));
            }
        }
        drop(s);
        shared.tray_refresh();
    });
}

fn tr(sh: &Shared, en: &str, trk: &str) -> String {
    glide_core::prefs::pick(crate::tray::turkish(sh), en, trk).to_string()
}

fn do_install(shared: &Arc<Shared>, version: Option<String>) -> Result<(), String> {
    let rel = match version {
        Some(v) => {
            let list = if status().list.is_empty() { fetch()? } else { status().list };
            glide_core::releases::find(&list, &v).cloned().ok_or(format!("v{v} not found"))?
        }
        None => match status().available {
            Some(a) => a,
            None => {
                let beta = glide_core::prefs::load(&shared.dir).beta;
                glide_core::releases::pick(&fetch()?, glide_core::VERSION, beta).cloned().ok_or("up to date")?
            }
        },
    };
    let (ver, url) = (rel.version.clone(), rel.url.clone());
    let data = http_get(&url, "application/octet-stream")?;
    if data.len() < 1_000_000 || &data[..2] != b"MZ" {
        return Err("downloaded file is not valid".into());
    }
    glide_core::releases::backup_config(&shared.dir, glide_core::VERSION, &ver);
    let dir = crate::install::dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let new = dir.join("glide.new.exe");
    std::fs::write(&new, &data).map_err(|e| format!("write: {e}"))?;
    let target = crate::install::exe();
    let old = dir.join("glide.old.exe");
    let _ = std::fs::remove_file(&old);
    // A running exe can be renamed (not overwritten): move it aside.
    if target.exists() {
        std::fs::rename(&target, &old).map_err(|e| format!("move old version: {e}"))?;
    }
    if let Err(e) = std::fs::rename(&new, &target) {
        let _ = std::fs::rename(&old, &target);
        return Err(format!("place new version: {e}"));
    }
    info!("update: v{} -> v{ver}, restarting", glide_core::VERSION);
    let _ = std::fs::write(dir.join("version.txt"), &ver);
    if !crate::install::launch(&target, &["--after-update"]) {
        return Err("could not start the new version".into());
    }
    crate::quit(shared);
    Ok(())
}
