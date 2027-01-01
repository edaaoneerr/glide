//! Glide for macOS (the agent: receives keyboard/mouse from Windows).

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("glide-mac only runs on macOS");
}

#[cfg(target_os = "macos")]
mod agent;
#[cfg(target_os = "macos")]
mod audio;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "macos")]
mod engines;
#[cfg(target_os = "macos")]
#[macro_use]
mod ffi;
#[cfg(target_os = "macos")]
mod hidpost;
#[cfg(target_os = "macos")]
mod inject;
#[cfg(target_os = "macos")]
mod lock;
#[cfg(target_os = "macos")]
mod micbridge;
#[cfg(target_os = "macos")]
mod pairing;
#[cfg(target_os = "macos")]
mod panel;
#[cfg(target_os = "macos")]
mod power;
#[cfg(target_os = "macos")]
mod reverse;
#[cfg(target_os = "macos")]
mod ui;
#[cfg(target_os = "macos")]
mod update;
#[cfg(target_os = "macos")]
mod winmove;

#[cfg(target_os = "macos")]
fn plist_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    home.join("Library/LaunchAgents/com.glide.agent.plist")
}

/// Other launch agents that start this app (left behind when the bundle id
/// changed): remove them and keep only ours.  Returns true if any was found.
#[cfg(target_os = "macos")]
fn adopt_other_login_items() -> bool {
    let ours = plist_path();
    let Some(dir) = ours.parent() else { return false };
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let mut found = false;
    for e in rd.flatten() {
        let p = e.path();
        if p == ours || p.extension().and_then(|x| x.to_str()) != Some("plist") {
            continue;
        }
        let Ok(t) = std::fs::read_to_string(&p) else { continue };
        if t.to_ascii_lowercase().contains("/contents/macos/glide</string>") && std::fs::remove_file(&p).is_ok() {
            glide_core::info!("removed old login item {}", p.display());
            found = true;
        }
    }
    found
}

#[cfg(target_os = "macos")]
pub fn login_item_enabled() -> bool {
    plist_path().exists()
}

#[cfg(target_os = "macos")]
pub fn set_login_item(on: bool) -> Result<(), String> {
    let p = plist_path();
    if !on {
        return std::fs::remove_file(&p).map_err(|e| e.to_string());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.glide.agent</string>
<key>ProgramArguments</key><array><string>{}</string></array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#,
        exe.display()
    );
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, plist).map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
pub fn diag() -> String {
    use std::fmt::Write;
    let mut s = format!("glide-mac {}\n", glide_core::VERSION);
    let _ = writeln!(s, "accessibility: {}", ui::accessibility_ok(false));
    let _ = writeln!(s, "post-event access: {}", unsafe { ffi::CGPreflightPostEventAccess() });
    for d in displays::enumerate() {
        let _ = writeln!(s, "display {} id {} {:?} scale {} builtin {}", d.os.key, d.id, d.os.rect, d.os.scale, d.os.builtin);
    }
    s.push_str(&engines::report());
    unsafe {
        let e = ffi::CGEventCreate(std::ptr::null_mut());
        let p = ffi::CGEventGetLocation(e);
        ffi::CFRelease(e as _);
        let _ = writeln!(s, "cursor at ({:.1},{:.1}) visible(CGCursorIsVisible) {}", p.x, p.y, ffi::CGCursorIsVisible());
    }
    let _ = writeln!(s, "{}", inject::diag_state());
    let _ = writeln!(s, "mic driver: {} installed, {}", audio::mic_driver_state(), micbridge::state_json());
    let _ = writeln!(s, "mic name: {:?}  windows mic level now: {:?}", micbridge::name(), audio::mic_level());
    let _ = writeln!(s, "default input: {}", audio::default_input_name());
    let _ = writeln!(s, "{}", audio::headset_diag());
    let _ = writeln!(s, "{}", audio::probe_our_mic(2000));
    if let Some(a) = agent::try_get() {
        if let Ok(inj) = a.inj.try_lock() {
            let _ = writeln!(s, "injector: active {} visible {:?} park {:?}", inj.active, inj.visible, inj.park);
        }
        let log = a.dir.join("log.txt");
        if let Ok(t) = std::fs::read_to_string(&log) {
            let lines: Vec<&str> = t.lines().collect();
            let _ = writeln!(s, "--- last log lines ---");
            for l in &lines[lines.len().saturating_sub(80)..] {
                let _ = writeln!(s, "{l}");
            }
        }
    }
    s
}

#[cfg(target_os = "macos")]
fn main() {
    use glide_core::config::{config_dir, Config};
    let dir = config_dir();
    let cfg_path = dir.join("config.toml");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = match Config::load_or_create(&cfg_path, false) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            std::process::exit(2);
        }
    };
    match args.first().map(|s| s.as_str()) {
        Some("--version") => {
            println!("glide-mac {}", glide_core::VERSION);
            return;
        }
        Some("--diag") => {
            print!("{}", diag());
            return;
        }
        Some("--engines") => {
            print!("{}", engines::report());
            return;
        }
        Some("--engines-reset") => {
            print!("{}", engines::reset(&dir));
            return;
        }
        Some("--set-key") if args.len() == 2 => {
            if let Err(e) = glide_core::net::parse_key(&args[1]) {
                eprintln!("{e}");
                std::process::exit(2);
            }
            cfg.network.key = glide_core::net::clean_key(&args[1]);
            cfg.save(&cfg_path).expect("save");
            println!("ok");
            return;
        }
        Some("--set-host") if args.len() == 2 => {
            cfg.network.host = args[1].trim().to_string();
            cfg.save(&cfg_path).expect("save");
            println!("ok");
            return;
        }
        Some(a) if !a.starts_with("-psn") => {
            println!("glide-mac [--diag | --engines | --engines-reset | --set-key <anahtar> | --set-host <ip:port> | --version]");
            return;
        }
        _ => {}
    }
    glide_core::logger::init(dir.clone());
    glide_core::info!("glide-mac {} starting, config {}", glide_core::VERSION, cfg_path.display());
    if update::ensure_bundle_name(&dir) {
        return; // started again from Glide.app
    }
    // Keep the login item pointing at this copy (the app moved or its
    // executable was renamed).
    if adopt_other_login_items() || login_item_enabled() {
        let _ = set_login_item(true);
    }
    if !ui::accessibility_ok(true) {
        glide_core::warn!("Accessibility permission missing; prompting");
    }
    if cfg.mac.share_engines {
        engines::watch(&dir);
    }
    agent::init(cfg, cfg_path, dir);
    std::thread::Builder::new().name("net".into()).spawn(agent::run).unwrap();
    reverse::init();
    std::thread::Builder::new().name("update".into()).spawn(update::run).unwrap();
    ui::run_app();
}
