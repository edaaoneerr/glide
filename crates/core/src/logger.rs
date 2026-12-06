//! Minimal rotating file logger.  Local only: no network, no telemetry.
//! log.txt is rotated to log.1.txt at 2 MB.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static LOG: Mutex<Option<(PathBuf, File, u64)>> = Mutex::new(None);
const MAX: u64 = 2 * 1024 * 1024;

pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    // If log.txt cannot be opened (locked, or created by another account with
    // different permissions) fall back to a per-process file instead of
    // silently logging nothing.
    let candidates = [dir.join("log.txt"), dir.join(format!("log-{}.txt", std::process::id()))];
    for p in candidates {
        match OpenOptions::new().create(true).append(true).open(&p) {
            Ok(f) => {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                *LOG.lock().unwrap() = Some((p, f, len));
                return;
            }
            Err(e) => eprintln!("log {}: {e}", p.display()),
        }
    }
}

pub fn path() -> Option<PathBuf> {
    LOG.lock().unwrap().as_ref().map(|l| l.0.clone())
}

fn stamp() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let s = d.as_secs();
    let (h, m, sec) = ((s / 3600) % 24, (s / 60) % 60, s % 60);
    format!("{} {:02}:{:02}:{:02}.{:03}Z", s / 86400, h, m, sec, d.subsec_millis())
}

pub fn write(level: &str, msg: &str) {
    let line = format!("{} {level} {msg}\n", stamp());
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    let mut g = LOG.lock().unwrap();
    if let Some((p, f, len)) = g.as_mut() {
        let _ = f.write_all(line.as_bytes());
        *len += line.len() as u64;
        if *len > MAX {
            let old = p.with_file_name("log.1.txt");
            let _ = std::fs::rename(&*p, old);
            if let Ok(nf) = OpenOptions::new().create(true).append(true).open(&*p) {
                *f = nf;
                *len = 0;
            }
        }
    }
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::logger::write("INFO", &format!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::logger::write("WARN", &format!($($t)*)) } }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::logger::write("ERROR", &format!($($t)*)) } }
