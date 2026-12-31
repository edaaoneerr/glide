#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Glide for Windows (the host: keyboard and mouse are attached here).

#[cfg(not(windows))]
fn main() {
    eprintln!("glide-win only runs on Windows");
}

#[cfg(windows)]
mod arrange;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod audiotest;
#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod blehid;
#[cfg(windows)]
mod ddc;
#[cfg(windows)]
mod diag;
#[cfg(windows)]
mod displays;
#[cfg(windows)]
mod editor;
#[cfg(windows)]
mod hub;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod mute;
#[cfg(windows)]
mod vcable;
#[cfg(windows)]
mod procloop;
#[cfg(windows)]
mod net_host;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod shared;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod update;

#[cfg(windows)]
pub use app::{detected_config, quit, reload_config, save_state};

#[cfg(windows)]
mod app {
    use crate::shared::*;
    use glide_core::config::{config_dir, Config};
    use glide_core::layout::{Computer, World};
    use glide_core::{error, info, warn};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
    use std::sync::{mpsc, Arc, Mutex, RwLock};
    use std::time::Instant;

    fn attach_console() {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
        }
    }

    fn state_path(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join("state.toml")
    }

    pub fn save_state(sh: &Shared) {
        let w = sh.world.lock().unwrap();
        let mut m = BTreeMap::new();
        for (i, mon) in w.monitors.iter().enumerate() {
            if let Some(c) = w.sources[i] {
                m.insert(mon.name.clone(), if c == Computer::Mac { "mac" } else { "win" }.to_string());
            }
        }
        drop(w);
        let _ = std::fs::write(state_path(&sh.dir), toml::to_string(&m).unwrap_or_default());
    }

    fn load_state(dir: &std::path::Path, w: &mut World) {
        let Ok(s) = std::fs::read_to_string(state_path(dir)) else { return };
        let Ok(m) = toml::from_str::<BTreeMap<String, String>>(&s) else { return };
        for (name, src) in m {
            if let (Some(i), Some(c)) = (w.monitor_index(&name), Computer::parse(&src)) {
                if w.monitors[i].fixed.is_none() {
                    w.sources[i] = Some(c);
                }
            }
        }
    }

    /// A configuration built from the monitors Windows sees now.  `keep`:
    /// network/audio/input settings to carry over (re-detection).
    pub fn detected_config(keep: Option<&Config>) -> Config {
        let ds = crate::displays::enumerate();
        let found: Vec<_> = ds
            .iter()
            .filter(|d| !d.os.key.starts_with("GDI:"))
            .map(|d| {
                let p = if d.os.builtin { Default::default() } else { crate::ddc::probe(d) };
                glide_core::config::DetectedMonitor {
                    key: d.os.key.clone(),
                    friendly: d.os.name.clone(),
                    x: d.os.rect.x,
                    y: d.os.rect.y,
                    w: d.os.rect.w,
                    h: d.os.rect.h,
                    builtin: d.os.builtin,
                    primary: d.os.rect.x == 0.0 && d.os.rect.y == 0.0,
                    input: p.current,
                    inputs: p.inputs,
                }
            })
            .collect();
        let mut c = Config::from_detected(&found);
        if let Some(k) = keep {
            c.network = k.network.clone();
            c.input = k.input.clone();
            c.audio = k.audio.clone();
            c.windows = k.windows.clone();
            c.power = k.power.clone();
            c.detect = k.detect.clone();
            c.layout_editor = k.layout_editor.clone();
            let primary = c.mac.primary.clone();
            c.mac = k.mac.clone();
            c.mac.primary = primary;
        }
        c
    }

    /// Older configs (and blank ones) have no `mac.primary`: remember the
    /// monitor that is Windows' main display now, but only while every
    /// configured monitor is visible (otherwise "main" is just the survivor).
    fn learn_primary(mut cfg: Config, path: &std::path::Path) -> Config {
        let ext: Vec<_> = cfg.monitors.iter().filter(|m| m.fixed.is_none()).collect();
        if !cfg.mac.primary.is_empty() || ext.len() < 2 {
            return cfg;
        }
        let ds = crate::displays::enumerate();
        if !ext.iter().all(|m| ds.iter().any(|d| glide_core::edid::key_matches(&m.id, &d.os.key))) {
            return cfg;
        }
        let Some(main) = ds.iter().find(|d| d.os.rect.x == 0.0 && d.os.rect.y == 0.0) else { return cfg };
        let Some(m) = ext.iter().find(|m| glide_core::edid::key_matches(&m.id, &main.os.key)) else { return cfg };
        cfg.mac.primary = m.id.clone();
        info!("main display remembered: {} ({})", m.name, m.id);
        if let Err(e) = cfg.save(path) {
            warn!("save: {e}");
        }
        cfg
    }

    pub fn reload_config(sh: &Arc<Shared>) {
        match Config::load(&sh.cfg_path) {
            Ok(c) => {
                let (b, errs) = c.bindings();
                for e in &errs {
                    error!("config: {e}");
                }
                {
                    let mut w = sh.world.lock().unwrap();
                    let old: Vec<_> = w
                        .monitors
                        .iter()
                        .map(|m| (m.name.clone(), m.id.clone()))
                        .zip(w.sources.clone())
                        .collect();
                    let mut nw = World::new(c.monitors());
                    nw.displays = w.displays.clone();
                    nw.mac_connected = w.mac_connected;
                    for ((n, id), s) in old {
                        let idx = nw.monitor_index(&n).or_else(|| {
                            nw.monitors.iter().position(|m| {
                                m.id.split('|')
                                    .any(|part| !part.trim().is_empty() && glide_core::edid::key_matches(&id, part.trim()))
                            })
                        });
                        if let Some(i) = idx {
                            if nw.monitors[i].fixed.is_none() {
                                nw.sources[i] = s;
                            }
                        }
                    }
                    *w = nw;
                }
                *sh.bindings.write().unwrap() = b;
                *sh.cfg.write().unwrap() = c;
                sh.set_error(errs.first().cloned());
                info!("config reloaded");
                crate::hub::send_primary(sh);
                crate::hub::send_visible(sh);
                crate::hub::send_hotkeys(sh);
                sh.input(InputCmd::Refresh);
            }
            Err(e) => {
                error!("config reload failed: {e}");
                sh.set_error(Some(format!("Ayar hatası: {e}")));
            }
        }
    }

    pub fn quit(sh: &Arc<Shared>) {
        info!("quit");
        sh.quitting.store(true, Ordering::Relaxed);
        sh.input(InputCmd::Quit);
        sh.event(Event::Quit);
        let h = sh.tray_hwnd.load(Ordering::Acquire);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h as _, windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE, 0, 0);
        }
    }

    fn usage() -> &'static str {
        "Glide [seçenek]\n\
         (seçeneksiz)              tepside çalıştır\n\
         --diag                    ekran/DDC teşhis raporu yazdır\n\
         --switch <monitör> <win|mac>   tek bir monitörün girişini değiştir (test)\n\
         --print-key               Mac için eşleştirme anahtarını yazdır\n\
         --install-task            yönetici olarak: oturum açılışında yüksek yetkiyle başlat\n\
         --uninstall-task\n\
         --version\n"
    }

    pub fn main() {
        unsafe {
            windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(|s| s.as_str()) == Some("--after-update") {
            // Started by the updater: wait for the old version to exit.
            args.clear();
            crate::install::wait_other(std::time::Duration::from_secs(15));
        }
        let dir = config_dir();
        let cfg_path = dir.join("config.toml");
        if args.is_empty() {
            glide_core::logger::init(dir.clone());
            if crate::install::ensure_installed() {
                return; // the installed copy was started instead
            }
        }
        if !args.is_empty() {
            attach_console();
        }
        if !cfg_path.exists() {
            let c = detected_config(None);
            match c.save(&cfg_path) {
                Ok(()) => info!("first start: config created for {} monitor(s)", c.monitors.len()),
                Err(e) => warn!("first start: {e}"),
            }
        }
        let cfg = match Config::load_or_create(&cfg_path, true) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("config: {e}");
                std::process::exit(2);
            }
        };
        match args.first().map(|s| s.as_str()) {
            None => {}
            Some("--version") => {
                println!("Glide {}", glide_core::VERSION);
                return;
            }
            Some("--diag") => {
                println!("{}", crate::diag::hardware_report(&cfg));
                return;
            }
            Some("--print-key") => {
                println!("{}", cfg.network.key);
                return;
            }
            Some("--switch") if args.len() == 3 => {
                glide_core::logger::init(dir.clone());
                let to = Computer::parse(&args[2]).expect("win|mac");
                let Some(m) = cfg.monitors.iter().find(|m| m.name.eq_ignore_ascii_case(&args[1])) else {
                    eprintln!("monitör yok: {}", args[1]);
                    std::process::exit(2);
                };
                let ds = crate::displays::enumerate();
                let Some(d) = ds.iter().find(|d| glide_core::edid::key_matches(&m.id, &d.os.key)) else {
                    eprintln!("{} ({}) Windows'ta bulunamadı", m.name, m.id);
                    std::process::exit(1);
                };
                let methods: Vec<_> = m.switches.iter().filter(|s| Computer::parse(&s.to) == Some(to)).collect();
                let t = Instant::now();
                match crate::ddc::switch(d, &methods) {
                    Ok(how) => println!("{} -> {} OK ({how}, {} ms)", m.name, to.name(), t.elapsed().as_millis()),
                    Err(e) => {
                        eprintln!("HATA: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            Some("--rename-audio") if args.len() == 3 => {
                // Elevated (one administrator prompt): VB-CABLE -> the Mac headset's name.
                let r = crate::vcable::rename_elevated(&args[1]);
                let _ = std::fs::write(&args[2], match &r {
                    Ok(()) => format!("ok {}", args[1]),
                    Err(e) => format!("error {e}"),
                });
                return;
            }
            Some("--install-task") => {
                match crate::autostart::install_task() {
                    Ok(()) => println!("ok"),
                    Err(e) => eprintln!("{e}"),
                }
                return;
            }
            Some("--uninstall-task") => {
                match crate::autostart::uninstall_task() {
                    Ok(()) => println!("ok"),
                    Err(e) => eprintln!("{e}"),
                }
                return;
            }
            Some(_) => {
                print!("{}", usage());
                return;
            }
        }

        // Single instance.
        unsafe {
            let name: Vec<u16> = "Local\\glide-single-instance\0".encode_utf16().collect();
            windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 1, name.as_ptr());
            if windows_sys::Win32::Foundation::GetLastError() == windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS {
                return;
            }
        }
        let cfg = learn_primary(cfg, &cfg_path);
        crate::mute::init(dir.clone());
        info!("Glide {} starting, config {}", glide_core::VERSION, cfg_path.display());
        let (bindings, errs) = cfg.bindings();
        for e in &errs {
            warn!("config: {e}");
        }
        let mut world = World::new(cfg.monitors());
        load_state(&dir, &mut world);
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            cfg_path,
            dir,
            cfg: RwLock::new(cfg),
            bindings: RwLock::new(bindings),
            world: Mutex::new(world),
            win_displays: Mutex::new(Vec::new()),
            control: AtomicU8::new(0),
            out: Mutex::new(None),
            peer: Mutex::new(None),
            hub: Mutex::new(tx),
            input_hwnd: AtomicIsize::new(0),
            tray_hwnd: AtomicIsize::new(0),
            mac_cursor: Mutex::new(None),
            last_error: Mutex::new(errs.first().cloned()),
            clipboard_echo: Mutex::new(None),
            audio_note: Mutex::new(None),
            stats: Stats::default(),
            started: Instant::now(),
            quitting: AtomicBool::new(false),
        });

        let s = shared.clone();
        let input = std::thread::Builder::new().name("input".into()).spawn(move || crate::input::run(s)).unwrap();
        while shared.input_hwnd.load(Ordering::Acquire) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let s = shared.clone();
        std::thread::Builder::new().name("hub".into()).spawn(move || crate::hub::run(s, rx)).unwrap();
        let s = shared.clone();
        std::thread::Builder::new().name("net".into()).spawn(move || crate::net_host::run(s)).unwrap();
        let s = shared.clone();
        std::thread::Builder::new().name("pairing".into()).spawn(move || crate::net_host::run_pairing(s)).unwrap();
        let s = shared.clone();
        std::thread::Builder::new().name("update".into()).spawn(move || crate::update::run(s)).unwrap();
        let s = shared.clone();
        std::thread::Builder::new().name("power".into()).spawn(move || crate::power::run(s)).unwrap();

        crate::tray::run(shared.clone()); // returns on quit
        quit(&shared);
        crate::mute::restore_now();
        let _ = input.join();
        info!("bye");
    }
}

#[cfg(windows)]
fn main() {
    app::main()
}
