//! Menu-bar panel: a borderless, blurred (NSVisualEffectView) panel under
//! the status item with the shared HTML UI in a WKWebView.  The web view is
//! created when the panel opens and released 30 s after it closes.
//! Everything here runs on the main thread.

use crate::agent;
use crate::ffi::*;
use glide_core::layout::Rect;
use glide_core::proto::AgentMsg;
use glide_core::{info, warn};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HTML: &str = include_str!("../../../packaging/ui/panel.html");
const W: f64 = 360.0;
const H: f64 = 640.0;

#[link(name = "WebKit", kind = "framework")]
extern "C" {}

static PANEL: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static WEB: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static HANDLER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static OPEN: AtomicBool = AtomicBool::new(false);
static CLOSE_GEN: AtomicU64 = AtomicU64::new(0);
/// Last state JSON from Windows (None = not connected).
static REMOTE: Mutex<Option<serde_json::Value>> = Mutex::new(None);
static MIC_NOTE: Mutex<Option<String>> = Mutex::new(None);
/// Driver installation progress for the panel: {step, total} | {done} | {error}.
static MIC_INSTALL: Mutex<serde_json::Value> = Mutex::new(serde_json::Value::Null);
static MANUAL_ERR: Mutex<Option<String>> = Mutex::new(None);
/// Panel and menu-bar button bounds in Quartz (top-left) coordinates so
/// injected clicks on our own status item/panel never deadlock WindowServer
/// and outside clicks dismiss the non-activating panel cleanly.
static PANEL_RECT: Mutex<Option<Rect>> = Mutex::new(None);
static STATUS_RECT: Mutex<Option<Rect>> = Mutex::new(None);
static OPENED_AT: Mutex<Option<Instant>> = Mutex::new(None);
static STATUS_CLICK_AT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

unsafe fn ns_to_cg(r: CGRect) -> Rect {
    let main_h = CGDisplayBounds(CGMainDisplayID()).size.height;
    Rect {
        x: r.origin.x,
        y: main_h - (r.origin.y + r.size.height),
        w: r.size.width,
        h: r.size.height,
    }
}

/// Cache the status bar button's screen rectangle (main thread).
pub unsafe fn update_status_rect(status_item: Id) {
    if status_item.is_null() {
        return;
    }
    let button = msg!(Id; status_item, "button");
    if button.is_null() {
        return;
    }
    let bw = msg!(Id; button, "window");
    if bw.is_null() {
        return;
    }
    let f = msg_rect(bw, "frame");
    if f.size.width > 0.0 && f.size.height > 0.0 {
        *STATUS_RECT.lock().unwrap() = Some(ns_to_cg(f));
    }
}

pub fn point_in_panel(x: f64, y: f64) -> bool {
    is_open()
        && PANEL_RECT
            .try_lock()
            .ok()
            .and_then(|r| *r)
            .map_or(false, |r| r.contains(x, y))
}

pub fn point_in_status_button(x: f64, y: f64) -> bool {
    STATUS_RECT
        .try_lock()
        .ok()
        .and_then(|r| *r)
        .map_or(false, |r| r.contains(x, y))
}

/// Called from `status_clicked:` so an outside-click dismiss queued on the
/// same mouse-down does not race with a toggle on a secondary display.
pub fn note_status_click() {
    *STATUS_CLICK_AT.lock().unwrap() = Some(Instant::now());
}

/// Called from the listen-only event tap on any global mouse down: dismiss
/// the non-activating panel when the user clicks outside it.
pub fn on_global_mouse_down(x: f64, y: f64) {
    if !is_open() {
        return;
    }
    if OPENED_AT
        .try_lock()
        .ok()
        .and_then(|t| *t)
        .map_or(false, |t| t.elapsed() < Duration::from_millis(200))
    {
        return;
    }
    if point_in_panel(x, y) || point_in_status_button(x, y) {
        return;
    }
    on_main(Box::new(|| unsafe {
        let recent_status = STATUS_CLICK_AT
            .lock()
            .unwrap()
            .map_or(false, |t| t.elapsed() < Duration::from_millis(150));
        if !recent_status {
            hide();
        }
    }));
}

/// Toggle the panel from any thread (used when Windows' mouse clicks our own
/// menu bar icon so we bypass CGEventPost -> NSStatusBarButton entirely).
pub fn toggle_from_status_item() {
    note_status_click();
    on_main(Box::new(|| unsafe {
        let item = crate::ui::status_item();
        if !item.is_null() {
            toggle(item);
        }
    }));
}

unsafe fn handler() -> Id {
    let h = HANDLER.load(Ordering::Acquire);
    if !h.is_null() {
        return h;
    }
    let cls = objc_allocateClassPair(class("NSObject"), c"GlidePanelHandler".as_ptr(), 0);
    class_addMethod(
        cls,
        sel("userContentController:didReceiveScriptMessage:"),
        on_script as *const c_void,
        c"v@:@@".as_ptr(),
    );
    class_addMethod(cls, sel("windowDidResignKey:"), on_resign as *const c_void, c"v@:@".as_ptr());
    objc_registerClassPair(cls);
    let h = msg!(Id; msg!(Id; cls, "alloc"), "init");
    HANDLER.store(h, Ordering::Release);
    h
}

extern "C" fn can_become_key(_this: Id, _cmd: Sel) -> bool {
    true
}

extern "C" fn can_become_main(_this: Id, _cmd: Sel) -> bool {
    false
}

unsafe fn panel() -> Id {
    let p = PANEL.load(Ordering::Acquire);
    if !p.is_null() {
        return p;
    }
    // Non-activating NSPanel subclass that can take keyboard focus while
    // borderless without activating Glide.app (activating Glide.app while it
    // injects CGEventPost freezes Windows-mouse interaction on macOS).
    let cls = objc_allocateClassPair(class("NSPanel"), c"GlidePanel".as_ptr(), 0);
    class_addMethod(cls, sel("canBecomeKeyWindow"), can_become_key as *const c_void, c"c@:".as_ptr());
    class_addMethod(cls, sel("canBecomeMainWindow"), can_become_main as *const c_void, c"c@:".as_ptr());
    objc_registerClassPair(cls);
    let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: W, height: H } };
    let style: usize = 1 << 7; // borderless | non-activating panel
    let p = msg!(Id; msg!(Id; cls, "alloc"), "initWithContentRect:styleMask:backing:defer:",
        rect => CGRect, style => usize, 2usize => usize, false => bool);
    msg!((); p, "setFloatingPanel:", true => bool);
    msg!((); p, "setOpaque:", false => bool);
    msg!((); p, "setBackgroundColor:", msg!(Id; class("NSColor"), "clearColor") => Id);
    msg!((); p, "setHasShadow:", true => bool);
    msg!((); p, "setLevel:", 101isize => isize); // pop-up menu level
    msg!((); p, "setCollectionBehavior:", 257usize => usize); // all spaces, transient
    msg!((); p, "setReleasedWhenClosed:", false => bool);
    msg!((); p, "setHidesOnDeactivate:", false => bool);
    msg!((); p, "setDelegate:", handler() => Id);

    let fx = msg!(Id; msg!(Id; class("NSVisualEffectView"), "alloc"), "initWithFrame:", rect => CGRect);
    msg!((); fx, "setMaterial:", 6isize => isize); // popover
    msg!((); fx, "setBlendingMode:", 0isize => isize); // behind window
    msg!((); fx, "setState:", 1isize => isize); // always active
    msg!((); fx, "setWantsLayer:", true => bool);
    let layer = msg!(Id; fx, "layer");
    msg!((); layer, "setCornerRadius:", 12.0f64 => f64);
    msg!((); layer, "setMasksToBounds:", true => bool);
    msg!((); p, "setContentView:", fx => Id);
    PANEL.store(p, Ordering::Release);
    p
}

unsafe fn ensure_web() -> Id {
    let w = WEB.load(Ordering::Acquire);
    if !w.is_null() {
        return w;
    }
    let p = panel();
    let fx = msg!(Id; p, "contentView");
    let cfg = msg!(Id; msg!(Id; class("WKWebViewConfiguration"), "alloc"), "init");
    let ucc = msg!(Id; cfg, "userContentController");
    msg!((); ucc, "addScriptMessageHandler:name:", handler() => Id, nsstring("glide") => Id);
    let js = nsstring("document.documentElement.classList.add('embedded','mac');");
    let script = msg!(Id; msg!(Id; class("WKUserScript"), "alloc"), "initWithSource:injectionTime:forMainFrameOnly:",
        js => Id, 0isize => isize, true => bool);
    msg!((); ucc, "addUserScript:", script => Id);
    let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: W, height: H } };
    let web = msg!(Id; msg!(Id; class("WKWebView"), "alloc"), "initWithFrame:configuration:", rect => CGRect, cfg => Id);
    msg!((); web, "setValue:forKey:", msg!(Id; class("NSNumber"), "numberWithBool:", false => bool) => Id, nsstring("drawsBackground") => Id);
    msg!((); web, "setAutoresizingMask:", 18usize => usize);
    msg!((); fx, "addSubview:", web => Id);
    msg!(Id; web, "loadHTMLString:baseURL:", nsstring(HTML) => Id, null_mut::<c_void>() => Id);
    msg!((); cfg, "release");
    WEB.store(web, Ordering::Release);
    web
}

/// Status item clicked: toggle the panel under it.
pub unsafe fn toggle(status_item: Id) {
    let button = msg!(Id; status_item, "button");
    if !button.is_null() {
        msg!((); button, "highlight:", false => bool);
    }
    if is_open() {
        hide();
        return;
    }
    let p = panel();
    ensure_web();
    let bw = if button.is_null() { null_mut() } else { msg!(Id; button, "window") };
    if bw.is_null() {
        return;
    }
    let f = msg_rect(bw, "frame");
    if f.size.width > 0.0 && f.size.height > 0.0 {
        *STATUS_RECT.lock().unwrap() = Some(ns_to_cg(f));
    }
    let screen = msg!(Id; bw, "screen");
    let vis = if screen.is_null() { f } else { msg_rect(screen, "visibleFrame") };
    let h = H.min(vis.size.height - 16.0);
    let x = (f.origin.x + f.size.width / 2.0 - W / 2.0).clamp(vis.origin.x + 8.0, vis.origin.x + vis.size.width - W - 8.0);
    let y = f.origin.y - h - 6.0;
    let frame = CGRect { origin: CGPoint { x, y }, size: CGSize { width: W, height: h } };
    msg!((); p, "setFrame:display:", frame => CGRect, true => bool);
    *PANEL_RECT.lock().unwrap() = Some(ns_to_cg(frame));
    *OPENED_AT.lock().unwrap() = Some(Instant::now());
    OPEN.store(true, Ordering::Relaxed);
    CLOSE_GEN.fetch_add(1, Ordering::Relaxed);
    // Keep Glide.app non-activating: activating our own process while
    // CGEventPost injects Windows' mouse stalls/freezes synthetic input on macOS.
    msg!((); p, "makeKeyAndOrderFront:", null_mut::<c_void>() => Id);
    agent::send(AgentMsg::UiCommand { json: r#"{"cmd":"ready"}"#.into() });
    crate::update::panel_opened();
    render();
}

pub unsafe fn hide() {
    if !is_open() {
        return;
    }
    crate::audio::test_stop();
    OPEN.store(false, Ordering::Relaxed);
    *PANEL_RECT.lock().unwrap() = None;
    let p = PANEL.load(Ordering::Acquire);
    if !p.is_null() {
        msg!((); p, "orderOut:", null_mut::<c_void>() => Id);
    }
    agent::send(AgentMsg::UiCommand { json: r#"{"cmd":"closed"}"#.into() });
    // Release the web view if the panel stays closed.
    let gen = CLOSE_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(30));
        on_main(Box::new(move || unsafe {
            if CLOSE_GEN.load(Ordering::Relaxed) == gen && !is_open() {
                let w = WEB.swap(null_mut(), Ordering::AcqRel);
                if !w.is_null() {
                    let ucc = msg!(Id; msg!(Id; w, "configuration"), "userContentController");
                    msg!((); ucc, "removeScriptMessageHandlerForName:", nsstring("glide") => Id);
                    msg!((); w, "removeFromSuperview");
                    msg!((); w, "release");
                    info!("panel webview released");
                }
            }
        }));
    });
}

/// New state from Windows (network thread).
pub fn remote_state(json: Option<serde_json::Value>) {
    *REMOTE.lock().unwrap() = json;
    on_main(Box::new(|| unsafe { render() }));
}

/// Compose and show the state: Windows' view of the world plus what only
/// the Mac knows (login item, pairing, Windows PCs found on the network).
pub unsafe fn render() {
    if !is_open() {
        return;
    }
    let w = WEB.load(Ordering::Acquire);
    if w.is_null() {
        return;
    }
    let st = agent::get().status.lock().unwrap().clone();
    let mut v = if st.connected {
        REMOTE.lock().unwrap().clone().unwrap_or_else(|| serde_json::json!({ "connected": true }))
    } else {
        serde_json::json!({ "connected": false, "monitors": [], "hotkeys": [], "audio": {} })
    };
    v["here"] = "mac".into();
    v["autostart"] = crate::login_item_enabled().into();
    v["version"] = glide_core::VERSION.into();
    v["mac_error"] = st.error.clone().into();
    let pair = crate::pairing::state();
    if !pair.is_null() {
        v["pairing"] = pair;
    }
    v["found"] = crate::pairing::found();
    v["need_pairing"] = (!st.connected).into();
    let drv = crate::audio::mic_driver_state();
    v["mic_driver"] = (drv != "missing").into();
    v["mic_driver_state"] = drv.into();
    v["mac_audio"] = crate::audio::devices_cached(|| on_main(Box::new(|| unsafe { render() })));
    v["mic_install"] = MIC_INSTALL.lock().unwrap().clone();
    v["prefs"] = serde_json::to_value(glide_core::prefs::load(&agent::get().dir)).unwrap_or_default();
    v["host"] = agent::get().cfg.network.host.clone().into();
    v["update"] = crate::update::state_json();
    if v["audio"].is_object() {
        v["audio"]["mic_level"] = crate::audio::mic_level().into();
        v["audio"]["mic_here"] = true.into();
    }
    v["manual_error"] = MANUAL_ERR.lock().unwrap().clone().into();
    if let Some(n) = MIC_NOTE.lock().unwrap().clone() {
        v["audio"]["note"] = n.into();
    }
    let js = format!("window.glide && glide.update({v})");
    msg!((); w, "evaluateJavaScript:completionHandler:", nsstring(&js) => Id, null_mut::<c_void>() => Id);
}

/// Sound test meters (any thread): only the meters, no full re-render.
fn level_tick() {
    on_main(Box::new(|| unsafe {
        if !is_open() {
            return;
        }
        let w = WEB.load(Ordering::Acquire);
        if w.is_null() {
            return;
        }
        let js = format!("window.glide && glide.level && glide.level({})", crate::audio::test_level_json());
        msg!((); w, "evaluateJavaScript:completionHandler:", nsstring(&js) => Id, null_mut::<c_void>() => Id);
    }));
}

extern "C" fn on_resign(_this: Id, _cmd: Sel, _n: Id) {
    unsafe { hide() };
}

extern "C" fn on_script(_this: Id, _cmd: Sel, _ucc: Id, message: Id) {
    unsafe {
        let body = msg!(Id; message, "body");
        let Some(s) = from_nsstring(body) else { return };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else { return };
        let a = agent::get();
        match v["cmd"].as_str().unwrap_or("") {
            "ready" => render(),
            "close" => hide(),
            // Sound test: the Mac's own devices, handled here.
            "audio_test" => {
                // Never on the main thread: starting the input device can wait
                // for macOS (microphone permission prompt, device wake-up),
                // which froze the panel ("not responding").
                if v["on"].as_bool().unwrap_or(true) && is_open() {
                    let monitor = v["monitor"].as_bool().unwrap_or(false);
                    std::thread::spawn(move || crate::audio::test_renew(level_tick, monitor));
                } else {
                    crate::audio::test_stop();
                }
            }
            "audio_tone" => crate::audio::test_tone(),
            "audio_record" => crate::audio::record_and_play(),
            "mac_default_dev" => {
                let id = v["id"].as_u64().unwrap_or(0) as u32;
                let input = v["input"].as_bool().unwrap_or(true);
                std::thread::spawn(move || {
                    crate::audio::set_default_device(id, input);
                    on_main(Box::new(|| render()));
                });
            }
            "quit" => crate::ui::quit(),
            "open_config" => crate::ui::open(&a.cfg_path.to_string_lossy()),
            "open_logs" => crate::ui::open(&a.dir.join("log.txt").to_string_lossy()),
            "diag" => crate::ui::open(&a.dir.to_string_lossy()),
            "autostart" => {
                let on = !crate::login_item_enabled();
                if let Err(e) = crate::set_login_item(on) {
                    warn!("login item: {e}");
                }
                render();
            }
            "discover" => crate::pairing::discover(),
            "update" => crate::update::install(v["version"].as_str().map(String::from)),
            "update_check" => crate::update::check_async(),
            "update_beta" => crate::update::set_beta(v["beta"].as_bool().unwrap_or(false)),
            "ui_pref" => {
                glide_core::prefs::update(&a.dir, v["lang"].as_str(), v["theme"].as_str());
                render();
            }
            "manual_connect" => {
                // Without pairing: the Windows address typed in the panel and
                // the key copied on Windows (Settings > Copy pairing key).
                let host = v["host"].as_str().unwrap_or("").trim().to_string();
                let host = if host.is_empty() || host.contains(':') { host } else { format!("{host}:{}", glide_core::DEFAULT_PORT) };
                let key = crate::clipboard::get().map(|k| glide_core::net::clean_key(&k)).unwrap_or_default();
                let err = if host.is_empty() {
                    Some("Windows IP?".to_string())
                } else if let Err(e) = glide_core::net::parse_key(&key) {
                    Some(format!("key: {e}"))
                } else {
                    None
                };
                match &err {
                    Some(e) => warn!("manual connect: {e}"),
                    None => {
                        info!("manual connect to {host}");
                        agent::set_network(host, key);
                    }
                }
                *MANUAL_ERR.lock().unwrap() = err;
                render();
            }
            "install_mic" => {
                let pw = v["password"].as_str().unwrap_or("").to_string();
                if pw.is_empty() || MIC_INSTALL.lock().unwrap()["step"].as_u64().unwrap_or(0) > 0 {
                    return;
                }
                *MIC_INSTALL.lock().unwrap() = serde_json::json!({ "step": 0, "total": 4 });
                *MIC_NOTE.lock().unwrap() = None;
                crate::audio::install_mic_driver(
                    pw,
                    |n| {
                        *MIC_INSTALL.lock().unwrap() = serde_json::json!({ "step": n, "total": 4 });
                        on_main(Box::new(|| render()));
                    },
                    |r| {
                        let ok = r.is_ok();
                        *MIC_INSTALL.lock().unwrap() = match r {
                            Ok(()) => serde_json::json!({ "done": true }),
                            Err(e) => serde_json::json!({ "error": e }),
                        };
                        on_main(Box::new(|| render()));
                        if ok {
                            std::thread::sleep(std::time::Duration::from_secs(20));
                            *MIC_INSTALL.lock().unwrap() = serde_json::Value::Null;
                            on_main(Box::new(|| render()));
                        }
                    },
                );
            }
            "pair_start" => {
                if let Some(ip) = v["ip"].as_str() {
                    crate::pairing::start(ip.to_string(), v["port"].as_u64().unwrap_or(0) as u16);
                }
            }
            "pair" if !crate::pairing::state().is_null() => crate::pairing::cancel(),
            _ => agent::send(AgentMsg::UiCommand { json: s }),
        }
    }
}
