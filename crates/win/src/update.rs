//! In-app updates from GitHub Releases.  monkvm downloads the new exe itself,
//! so it carries no "downloaded from the internet" mark (no SmartScreen
//! prompt), and swaps it in at the fixed install path (no new firewall prompt).

use crate::shared::Shared;
use monkvm_core::{info, warn};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Networking::WinHttp::*;

pub const REPO: &str = "edaaoneerr/monkvm";

#[derive(Clone, Default)]
pub struct Status {
    /// Newer version on GitHub, with its download URL.
    pub available: Option<(String, String)>,
    pub busy: bool,
    pub note: Option<String>,
}

static STATUS: Mutex<Status> = Mutex::new(Status { available: None, busy: false, note: None });

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

pub fn state_json() -> serde_json::Value {
    let s = status();
    serde_json::json!({
        "available": s.available.as_ref().map(|a| a.0.clone()),
        "busy": s.busy,
        "note": s.note,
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
        let ses = WinHttpOpen(wide("monkvm-updater").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0);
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

/// Latest release: (version, monkvm.exe URL).
fn latest() -> Result<Option<(String, String)>, String> {
    let body = http_get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), "application/vnd.github+json")?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
    if tag.is_empty() || !monkvm_core::version_newer(&tag, monkvm_core::VERSION) {
        return Ok(None);
    }
    let url = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == "monkvm.exe"))
        .and_then(|x| x["browser_download_url"].as_str())
        .map(String::from);
    Ok(url.map(|u| (tag, u)))
}

pub fn check(shared: &Arc<Shared>) {
    match latest() {
        Ok(a) => {
            let mut s = STATUS.lock().unwrap();
            if let Some((v, _)) = &a {
                if s.available.as_ref().map(|x| &x.0) != Some(v) {
                    info!("update: v{v} available");
                }
            }
            s.available = a;
        }
        Err(e) => info!("update check: {e}"),
    }
    shared.tray_refresh();
}

/// Background checker: shortly after start, then every 6 hours.
pub fn run(shared: Arc<Shared>) {
    std::thread::sleep(Duration::from_secs(20));
    loop {
        check(&shared);
        std::thread::sleep(Duration::from_secs(6 * 3600));
    }
}

/// Download, swap the exe and restart (from the panel's "Güncelle").
pub fn install(shared: Arc<Shared>) {
    {
        let mut s = STATUS.lock().unwrap();
        if s.busy {
            return;
        }
        s.busy = true;
        s.note = Some("İndiriliyor…".into());
    }
    shared.tray_refresh();
    std::thread::spawn(move || {
        let r = do_install(&shared);
        let mut s = STATUS.lock().unwrap();
        s.busy = false;
        match r {
            Ok(()) => s.note = Some("Yeniden başlatılıyor…".into()),
            Err(e) => {
                warn!("update: {e}");
                s.note = Some(format!("Güncellenemedi: {e}"));
            }
        }
        drop(s);
        shared.tray_refresh();
    });
}

fn do_install(shared: &Arc<Shared>) -> Result<(), String> {
    let (ver, url) = match status().available {
        Some(a) => a,
        None => latest()?.ok_or("zaten güncel")?,
    };
    let data = http_get(&url, "application/octet-stream")?;
    if data.len() < 1_000_000 || &data[..2] != b"MZ" {
        return Err("indirilen dosya geçersiz".into());
    }
    let dir = crate::install::dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let new = dir.join("monkvm.new.exe");
    std::fs::write(&new, &data).map_err(|e| format!("yazılamadı: {e}"))?;
    let target = crate::install::exe();
    let old = dir.join("monkvm.old.exe");
    let _ = std::fs::remove_file(&old);
    // A running exe can be renamed (not overwritten): move it aside.
    if target.exists() {
        std::fs::rename(&target, &old).map_err(|e| format!("eski sürüm taşınamadı: {e}"))?;
    }
    if let Err(e) = std::fs::rename(&new, &target) {
        let _ = std::fs::rename(&old, &target);
        return Err(format!("yeni sürüm yerleştirilemedi: {e}"));
    }
    info!("update: v{} -> v{ver}, restarting", monkvm_core::VERSION);
    let _ = std::fs::write(dir.join("version.txt"), &ver);
    if !crate::install::launch(&target, &["--after-update"]) {
        return Err("yeni sürüm başlatılamadı".into());
    }
    crate::quit(shared);
    Ok(())
}
