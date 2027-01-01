//! Connection to the Windows host and message dispatch.

use crate::clipboard;
use crate::displays;
use crate::ffi::*;
use crate::inject::Injector;
use glide_core::config::Config;
use glide_core::layout::Rect;
use glide_core::net;
use glide_core::proto::{self, AgentMsg, HostMsg};
use glide_core::{info, warn};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Default, Clone)]
pub struct Status {
    pub connected: bool,
    pub control_here: bool,
    pub hotkeys: Vec<(String, u8, u16)>,
    pub error: Option<String>,
    pub host_status: String,
    pub audio: glide_core::audio::Routes,
}

pub struct Agent {
    pub cfg: Config,
    pub cfg_path: PathBuf,
    pub dir: PathBuf,
    pub inj: Mutex<Injector>,
    /// Non-blocking outbound channel to the dedicated `net-writer` thread.
    pub out: Mutex<Option<mpsc::Sender<AgentMsg>>>,
    /// Cloned TCP stream so `set_network` / drop can shut down the session immediately.
    pub stream: Mutex<Option<TcpStream>>,
    pub status: Mutex<Status>,
    /// (visible, hidden) display rects for the confine tap.
    pub confine: Mutex<(Vec<Rect>, Vec<Rect>)>,
    /// Preferred primary display EDID id (with aliases) and physical layout from Windows.
    pub host_primary: Mutex<String>,
    pub host_layout: Mutex<Vec<(String, f64, f64, f64, f64)>>,
    pub clip_seen: AtomicU64,
    pub clip_echo: Mutex<Option<String>>,
    pub quitting: AtomicBool,
}

static AGENT: OnceLock<Arc<Agent>> = OnceLock::new();

pub fn try_get() -> Option<&'static Arc<Agent>> {
    AGENT.get()
}

pub fn get() -> &'static Arc<Agent> {
    AGENT.get().expect("agent")
}

pub fn is_connected() -> bool {
    get().out.lock().unwrap().is_some()
}

/// Windows' keyboard and mouse drive this Mac right now.
pub fn control_here() -> bool {
    try_get().is_some_and(|a| a.status.lock().unwrap().control_here)
}

/// Windows says that at least one monitor shows this Mac right now.
pub fn shows_mac() -> bool {
    try_get().is_some_and(|a| !a.inj.lock().unwrap().visible.is_empty())
}

/// Queue a message for the Windows host without blocking on TCP I/O (safe to
/// call directly from high-priority CGEventTap callbacks).
pub fn send(m: AgentMsg) {
    let a = get();
    if let Some(tx) = a.out.lock().unwrap().as_ref() {
        let _ = tx.send(m);
    }
}

pub fn init(cfg: Config, cfg_path: PathBuf, dir: PathBuf) -> Arc<Agent> {
    let inj = Injector::new(cfg.mac.clone(), &cfg.input, Box::new(send));
    let a = Arc::new(Agent {
        cfg,
        cfg_path,
        dir,
        inj: Mutex::new(inj),
        out: Mutex::new(None),
        stream: Mutex::new(None),
        status: Mutex::new(Status::default()),
        confine: Mutex::new((Vec::new(), Vec::new())),
        host_primary: Mutex::new(String::new()),
        host_layout: Mutex::new(Vec::new()),
        clip_seen: AtomicU64::new(clipboard::change_count()),
        clip_echo: Mutex::new(None),
        quitting: AtomicBool::new(false),
    });
    let _ = AGENT.set(a.clone());
    refresh_displays(false);
    a
}

pub fn host_layout() -> Vec<(String, f64, f64, f64, f64)> {
    get().host_layout.lock().unwrap().clone()
}

/// Preferred main display EDID id: Windows' configured primary (with full
/// aliases) if known, else local `mac.primary`, else the learned primary.
pub fn preferred_primary(all: &[displays::MacDisplay]) -> String {
    let a = get();
    let hp = a.host_primary.lock().unwrap().clone();
    if !hp.trim().is_empty() {
        return hp;
    }
    configured_primary(all)
}

/// Re-read displays and sync internal state without modifying macOS display
/// origins (used after `winmove` already called `ensure_primary`).
pub fn refresh_displays_only(send_now: bool) {
    let a = get();
    let ds: Vec<_> = displays::enumerate().into_iter().map(|d| d.os).collect();
    info!("displays: {}", ds.iter().map(|d| format!("{} {:?}", d.key, d.rect)).collect::<Vec<_>>().join(", "));
    {
        let mut inj = a.inj.lock().unwrap();
        inj.displays = ds.clone();
        if inj.active {
            inj.sync_pos();
        }
        inj.repark();
    }
    update_confine();
    crate::ui::refresh_status_rect();
    if send_now {
        send(AgentMsg::Displays { displays: ds });
    }
}

/// Re-read displays (on start and on every display reconfiguration).
pub fn refresh_displays(send_now: bool) {
    let a = get();
    let want = {
        let inj = a.inj.lock().unwrap();
        let all = displays::enumerate();
        let primary = preferred_primary(&all);
        let ds: Vec<_> = all.into_iter().map(|d| d.os).collect();
        if a.cfg.mac.primary_follows {
            crate::winmove::desired_primary(&primary, &inj.visible, &ds)
        } else {
            primary
        }
    };
    let layout = host_layout();
    if displays::ensure_primary(&want, &layout) {
        info!("made {want} the main display");
    }
    refresh_displays_only(send_now);
}

static LEARNED_PRIMARY: Mutex<Option<String>> = Mutex::new(None);

/// `mac.primary`, or (when empty) the display that is main while the Mac
/// sees two or more external monitors, remembered once in config.toml.
fn configured_primary(all: &[displays::MacDisplay]) -> String {
    let a = get();
    if !a.cfg.mac.primary.is_empty() {
        return a.cfg.mac.primary.clone();
    }
    let mut learned = LEARNED_PRIMARY.lock().unwrap();
    if let Some(p) = learned.as_ref() {
        return p.clone();
    }
    let ext: Vec<_> = all.iter().filter(|d| !d.os.builtin).collect();
    if ext.len() < 2 {
        return String::new();
    }
    let main = unsafe { crate::ffi::CGMainDisplayID() };
    let Some(m) = ext.iter().find(|d| d.id == main) else { return String::new() };
    let key = m.os.key.clone();
    info!("main display remembered: {key}");
    let mut cfg = Config::load(&a.cfg_path).unwrap_or_else(|_| a.cfg.clone());
    cfg.mac.primary = key.clone();
    if let Err(e) = cfg.save(&a.cfg_path) {
        warn!("saving main display: {e}");
    }
    *learned = Some(key.clone());
    key
}

fn update_confine() {
    let a = get();
    let inj = a.inj.lock().unwrap();
    *a.confine.lock().unwrap() = (inj.visible_rects(), inj.hidden_rects());
    crate::reverse::set_displays(inj.display_list());
}

fn set_status(f: impl FnOnce(&mut Status)) {
    f(&mut get().status.lock().unwrap());
    crate::ui::refresh_title();
}

/// Host address and key in use (they change when pairing from the panel).
static NET: Mutex<Option<(String, String)>> = Mutex::new(None);

fn net_settings() -> (String, String) {
    let a = get();
    NET.lock()
        .unwrap()
        .get_or_insert_with(|| (a.cfg.network.host.clone(), a.cfg.network.key.clone()))
        .clone()
}

/// Save a new host/key (after pairing) and reconnect with it.
pub fn set_network(host: String, key: String) {
    let a = get();
    let mut cfg = Config::load(&a.cfg_path).unwrap_or_else(|_| a.cfg.clone());
    cfg.network.host = host.clone();
    cfg.network.key = key.clone();
    if let Err(e) = cfg.save(&a.cfg_path) {
        warn!("saving pairing: {e}");
    }
    *NET.lock().unwrap() = Some((host, key));
    // Drop the current connection (if any): the loop reconnects with the new settings.
    *a.out.lock().unwrap() = None;
    if let Some(s) = a.stream.lock().unwrap().take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

pub fn run() {
    crate::micbridge::start();
    crate::power::watch_displays();
    let a = get();
    unsafe {
        pthread_set_qos_class_self_np(0x21, 0); // QOS_CLASS_USER_INTERACTIVE
    }
    let hb = a.cfg.network.heartbeat_ms.clamp(100, 5000);
    let mut backoff = Duration::from_millis(250);
    let mut warned = false;
    loop {
        if a.quitting.load(Ordering::Relaxed) {
            return;
        }
        let (host, key) = net_settings();
        let key = match net::parse_key(&key) {
            Ok(k) => k,
            Err(_) => {
                if !warned {
                    warn!("no key configured: waiting for pairing");
                    warned = true;
                    set_status(|s| s.error = Some("Eşleşme gerekli: menü çubuğundaki panelden Windows'u seç".into()));
                }
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        match session(&host, &key, hb) {
            Ok(()) => backoff = Duration::from_millis(250),
            Err(e) => {
                set_status(|s| {
                    s.connected = false;
                    s.control_here = false;
                    s.error = Some(format!("Bağlantı: {e}"));
                });
            }
        }
        crate::audio::set_host_ip(None);
        crate::panel::remote_state(None);
        // Safety: whatever happened, nothing stays pressed on the Mac and
        // its own mouse/keyboard work locally again.
        crate::reverse::stop();
        crate::power::keep_awake(false);
        {
            let mut inj = a.inj.lock().unwrap();
            inj.release_all();
            inj.active = false;
        }
        // Windows is gone (asleep, off, restarting): the monitors that showed
        // it may switch to the Mac on their own, so stop keeping the Mac's own
        // cursor off them.  Windows sends the real picture again on reconnect.
        let was_limited = !a.inj.lock().unwrap().visible.is_empty();
        if was_limited {
            a.inj.lock().unwrap().visible.clear();
            update_confine();
            info!("Windows gone: all displays usable on the Mac");
            // Gone for good, not a hiccup: the main display goes back to
            // the configured (or the only) monitor.
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(10));
                if !is_connected() {
                    refresh_displays(false);
                }
            });
        }
        *a.out.lock().unwrap() = None;
        if let Some(s) = a.stream.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        std::thread::sleep(backoff);
        let most = if crate::lock::just_woke() { Duration::from_millis(500) } else { Duration::from_secs(3) };
        backoff = (backoff * 2).min(most);
    }
}

fn session(host: &str, key: &[u8; 32], hb: u64) -> Result<(), String> {
    let a = get();
    let addr = host.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("adres yok")?;
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let (mut reader, mut writer) = net::connect(s, key).map_err(|e| e.to_string())?;
    let name = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "Mac".into());
    writer
        .send_msg(&AgentMsg::Hello { version: glide_core::PROTOCOL_VERSION, name })
        .map_err(|e| e.to_string())?;
    let ds = a.inj.lock().unwrap().displays.clone();
    writer.send_msg(&AgentMsg::Displays { displays: ds }).map_err(|e| e.to_string())?;
    if !crate::ui::accessibility_ok(false) {
        let _ = writer.send_msg(&AgentMsg::PermissionMissing { what: "Erişilebilirlik (Accessibility)".into() });
    }
    crate::power::reset_report();
    *a.stream.lock().unwrap() = writer.try_clone_stream().ok();
    let (tx, rx) = mpsc::channel::<AgentMsg>();
    *a.out.lock().unwrap() = Some(tx);
    // Dedicated writer thread: drains outbound messages without blocking
    // CGEventTap callbacks, coalescing queued RMove bursts so Bluetooth mouse
    // motion stays silky smooth on Windows.
    std::thread::Builder::new()
        .name("net-writer".into())
        .spawn(move || {
            unsafe {
                pthread_set_qos_class_self_np(0x21, 0); // QOS_CLASS_USER_INTERACTIVE
            }
            let mut pending: Option<AgentMsg> = None;
            loop {
                let first = match pending.take() {
                    Some(m) => m,
                    None => match rx.recv() {
                        Ok(m) => m,
                        Err(_) => break,
                    },
                };
                let msg = match first {
                    AgentMsg::RMove { mut dx, mut dy } => {
                        while let Ok(next) = rx.try_recv() {
                            if let AgentMsg::RMove { dx: nx, dy: ny } = next {
                                dx += nx;
                                dy += ny;
                            } else {
                                pending = Some(next);
                                break;
                            }
                        }
                        AgentMsg::RMove { dx, dy }
                    }
                    other => other,
                };
                if let Err(e) = writer.send_msg(&msg) {
                    warn!("send: {e}");
                    writer.shutdown();
                    break;
                }
            }
            writer.shutdown();
        })
        .ok();
    crate::audio::set_host_ip(Some(addr.ip()));
    info!("connected to {host}");
    set_status(|s| {
        s.connected = true;
        s.error = None;
    });
    loop {
        let b = reader.recv(Some(Duration::from_millis(hb * 4))).map_err(|e| {
            warn!("connection lost: {e}");
            crate::audio::set_host_ip(None);
            e.to_string()
        })?;
        // Unknown messages (a newer Windows build) are skipped, not fatal.
        match proto::decode::<HostMsg>(&b) {
            Ok(m) => handle(m),
            Err(e) => warn!("skipped message: {e}"),
        }
    }
}

/// Image clipboard to Windows in paced chunks (never stalls input traffic).
fn send_clip_rich(d: glide_core::clip::ClipData) {
    use std::sync::atomic::AtomicU32;
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let size = d.size();
    let Some(parts) = glide_core::clip::split(&d) else {
        warn!("clipboard image too large ({size} bytes), not sent");
        return;
    };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("clip-send".into()).spawn(move || {
        let n = parts.len();
        for (last, data) in parts {
            send(AgentMsg::ClipChunk { id, last, data });
            if !last {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        info!("clipboard image sent ({size} bytes, {n} chunks)");
    });
}

fn handle(m: HostMsg) {
    let a = get();
    match m {
        HostMsg::Move { dx, dy } => a.inj.lock().unwrap().mov(dx, dy),
        HostMsg::Key { hid, down, repeat } => a.inj.lock().unwrap().key(hid, down, repeat),
        HostMsg::Button { button, down } => a.inj.lock().unwrap().button(button, down),
        HostMsg::Wheel { dx, dy } => a.inj.lock().unwrap().wheel(dx, dy),
        HostMsg::Warp { x, y } => a.inj.lock().unwrap().warp(x, y),
        HostMsg::Enter { x, y } => {
            crate::reverse::stop();
            a.inj.lock().unwrap().enter(x, y);
            crate::lock::entered();
            set_status(|s| s.control_here = true);
        }
        HostMsg::Leave => {
            a.inj.lock().unwrap().leave();
            set_status(|s| s.control_here = false);
            // Leaving the Mac: hand our clipboard to Windows if it changed.
            let cc = clipboard::change_count();
            if a.clip_seen.swap(cc, Ordering::Relaxed) != cc {
                if let Some(d) = clipboard::get_rich() {
                    send_clip_rich(d);
                } else if let Some(t) = clipboard::get() {
                    if a.clip_echo.lock().unwrap().as_deref() != Some(t.as_str()) {
                        send(AgentMsg::Clipboard { text: t });
                    }
                }
            }
        }
        HostMsg::Visible { keys, park } => {
            {
                let mut inj = a.inj.lock().unwrap();
                inj.visible = keys;
                inj.park = park;
                inj.repark();
            }
            update_confine();
            crate::winmove::after_visible_change();
        }
        HostMsg::UiState { json } => {
            crate::panel::remote_state(serde_json::from_str(&json).ok());
        }
        HostMsg::Audio { routes, key, port, buffer_ms, mic_device } => {
            set_status(|s| s.audio = routes.clone());
            std::thread::spawn(move || crate::audio::apply(routes, &key, port, buffer_ms, &mic_device));
        }
        HostMsg::ClipChunk { id, last, data } => {
            static ASM: Mutex<Option<glide_core::clip::Assembler>> = Mutex::new(None);
            let done = ASM.lock().unwrap().get_or_insert_with(Default::default).push(id, last, &data);
            if let Some(d) = done {
                clipboard::set_rich(&d);
                if let Some(t) = &d.text {
                    *a.clip_echo.lock().unwrap() = Some(t.clone());
                }
                a.clip_seen.store(clipboard::change_count(), Ordering::Relaxed);
                info!("clipboard image set ({} bytes)", d.size());
            }
        }
        HostMsg::Clipboard { text } => {
            clipboard::set(&text);
            *a.clip_echo.lock().unwrap() = Some(text);
            a.clip_seen.store(clipboard::change_count(), Ordering::Relaxed);
        }
        HostMsg::Ping { seq } => send(AgentMsg::Pong { seq }),
        HostMsg::Pong { .. } | HostMsg::Welcome { .. } => {}
        HostMsg::Hotkeys { list } => {
            set_status(|s| s.hotkeys = list.clone());
            on_main(Box::new(move || crate::ui::register_hotkeys(&list)));
        }
        HostMsg::Status { text } => set_status(|s| s.host_status = text),
        // Off the message thread: the report records the microphone for 2 s.
        HostMsg::DiagRequest => {
            std::thread::spawn(|| send(AgentMsg::Diag { text: crate::diag() }));
        }
        HostMsg::Power { on, idle_secs } => crate::power::handle(on, idle_secs),
        HostMsg::KeepAwake { on } => crate::power::keep_awake(on),
        HostMsg::SleepNow => crate::power::sleep_now(),
        HostMsg::UpdateTo { version } => {
            info!("update to {version} asked by Windows");
            crate::update::install(Some(version));
        }
        HostMsg::MicName { name } => crate::micbridge::set_name(&name),
        HostMsg::Headset { mode } => {
            std::thread::spawn(move || crate::audio::set_headset_mode(mode));
        }
        HostMsg::Remote { on } => {
            if on {
                crate::reverse::start();
            } else {
                crate::reverse::stop();
            }
        }
        HostMsg::Primary { id, layout } => {
            let changed = {
                let mut hp = a.host_primary.lock().unwrap();
                let mut hl = a.host_layout.lock().unwrap();
                let c = *hp != id || *hl != layout;
                *hp = id;
                *hl = layout;
                c
            };
            if changed {
                crate::winmove::after_visible_change();
            }
        }
    }
}
