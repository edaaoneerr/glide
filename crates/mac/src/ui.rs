//! Menu bar item, Carbon hotkeys, display reconfiguration callback, confine
//! tap and App Nap opt-out.  Everything here runs on the main thread.

use glide_core::prefs::pick;
use crate::agent;
use crate::ffi::*;
use glide_core::hotkey::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
use glide_core::proto::AgentMsg;
use glide_core::{info, warn};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

static STATUS_ITEM: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Menu bar images: [not connected, connected].
static MENU_IMAGES: [AtomicPtr<c_void>; 2] = [AtomicPtr::new(null_mut()), AtomicPtr::new(null_mut())];
static DELEGATE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static MENU: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static HOTKEYS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static TAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DISPLAY_GEN: AtomicU64 = AtomicU64::new(0);

const TAG_CONFIG: isize = 2;
const TAG_LOGS: isize = 3;
const TAG_PERMS: isize = 4;
const TAG_LOGIN: isize = 5;
const TAG_QUIT: isize = 9;
const TAG_AUDIO_OUT: isize = 10;
const TAG_AUDIO_MIC: isize = 11;
const TAG_HOTKEY0: isize = 100;

pub fn accessibility_ok(prompt: bool) -> bool {
    unsafe {
        if prompt {
            let keys = [kAXTrustedCheckOptionPrompt];
            let vals = [kCFBooleanTrue];
            let d = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks as *const _ as _,
                &kCFTypeDictionaryValueCallBacks as *const _ as _,
            );
            let ok = AXIsProcessTrustedWithOptions(d);
            CFRelease(d);
            ok
        } else {
            AXIsProcessTrustedWithOptions(std::ptr::null())
        }
    }
}

pub fn status_item() -> Id {
    STATUS_ITEM.load(Ordering::Acquire)
}

pub fn refresh_status_rect() {
    on_main(Box::new(|| unsafe {
        let item = STATUS_ITEM.load(Ordering::Acquire);
        if !item.is_null() {
            crate::panel::update_status_rect(item);
        }
    }));
}

pub fn popup_status_menu() {
    crate::panel::note_status_click();
    on_main(Box::new(|| unsafe {
        let item = STATUS_ITEM.load(Ordering::Acquire);
        if item.is_null() {
            return;
        }
        crate::panel::hide();
        let menu = MENU.load(Ordering::Acquire);
        if !menu.is_null() {
            msg!((); item, "popUpStatusItemMenu:", menu => Id);
        }
    }));
}

pub fn refresh_title() {
    on_main(Box::new(|| unsafe {
        let item = STATUS_ITEM.load(Ordering::Acquire);
        if item.is_null() {
            return;
        }
        let st = agent::get().status.lock().unwrap().clone();
        // The two Glide screens: bright while connected, faded when not.
        let button = msg!(Id; item, "button");
        if !button.is_null() {
            let img = MENU_IMAGES[st.connected as usize].load(Ordering::Acquire);
            if !img.is_null() {
                msg!((); button, "setImage:", img => Id);
                msg!((); button, "setTitle:", nsstring("") => Id);
            } else {
                // No images (not run from the .app): text with a dot.
                let text = if st.connected { "Glide ●" } else { "Glide ○" };
                msg!((); button, "setTitle:", nsstring(text) => Id);
            }
        }
        crate::panel::update_status_rect(item);
        crate::panel::render();
    }));
}

unsafe fn add_item(menu: Id, title: &str, tag: isize, enabled: bool, checked: bool) {
    let item = msg!(Id; class("NSMenuItem"), "alloc");
    let sel_ptr = if tag != 0 { sel("itemClicked:") } else { null_mut() };
    let item = msg!(Id; item, "initWithTitle:action:keyEquivalent:", nsstring(title) => Id, sel_ptr => Sel, nsstring("") => Id);
    msg!((); item, "setTarget:", DELEGATE.load(Ordering::Acquire) => Id);
    msg!((); item, "setTag:", tag => isize);
    msg!((); item, "setEnabled:", enabled => bool);
    if checked {
        msg!((); item, "setState:", 1isize => isize);
    }
    msg!((); menu, "addItem:", item => Id);
    msg!((); item, "release");
}

unsafe fn add_sep(menu: Id) {
    let s = msg!(Id; class("NSMenuItem"), "separatorItem");
    msg!((); menu, "addItem:", s => Id);
}

/// Native menu language: panel setting, else the first preferred macOS language.
pub fn turkish() -> bool {
    let sys = unsafe {
        let langs = msg!(Id; class("NSLocale"), "preferredLanguages");
        let first = if langs.is_null() { std::ptr::null_mut() } else { msg!(Id; langs, "firstObject") };
        from_nsstring(first).map(|l| l.to_ascii_lowercase().starts_with("tr")).unwrap_or(false)
    };
    glide_core::prefs::turkish(&agent::get().dir, sys)
}

unsafe extern "C" fn menu_needs_update(_this: Id, _cmd: Sel, menu: Id) {
    msg!((); menu, "removeAllItems");
    let a = agent::get();
    let st = a.status.lock().unwrap().clone();
    let tr = turkish();
    let conn = if st.connected {
        format!("{} ({})", pick(tr, "Connected to Windows", "Windows'a bağlı"), a.cfg.network.host)
    } else {
        format!("{} ({})", pick(tr, "Not connected", "Bağlı değil"), a.cfg.network.host)
    };
    add_item(menu, &conn, 0, false, false);
    add_item(menu, if st.control_here { pick(tr, "Keyboard/mouse: Mac", "Klavye/fare: Mac") } else { pick(tr, "Keyboard/mouse: Windows", "Klavye/fare: Windows") }, 0, false, false);
    if let Some(e) = &st.error {
        add_item(menu, e, 0, false, false);
    }
    if !accessibility_ok(false) {
        add_item(menu, pick(tr, "⚠ Accessibility permission needed", "⚠ Erişilebilirlik izni gerekli"), TAG_PERMS, true, false);
    }
    // Everything else lives in the panel (left click).
    add_sep(menu);
    add_item(menu, pick(tr, "Start at login", "Oturum açılışında başlat"), TAG_LOGIN, true, crate::login_item_enabled());
    add_sep(menu);
    add_item(menu, pick(tr, "Quit", "Çıkış"), TAG_QUIT, true, false);
}

unsafe extern "C" fn item_clicked(_this: Id, _cmd: Sel, item: Id) {
    let tag = msg!(isize; item, "tag");
    let a = agent::get();
    match tag {
        TAG_AUDIO_OUT => agent::send(AgentMsg::AudioToggle { output: true }),
        TAG_AUDIO_MIC => agent::send(AgentMsg::AudioToggle { output: false }),
        TAG_CONFIG => open(&a.cfg_path.to_string_lossy()),
        TAG_LOGS => open(&a.dir.join("log.txt").to_string_lossy()),
        TAG_PERMS => {
            if !accessibility_ok(true) {
                open("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility");
            }
        }
        TAG_LOGIN => {
            let on = !crate::login_item_enabled();
            if let Err(e) = crate::set_login_item(on) {
                warn!("login item: {e}");
            }
        }
        TAG_QUIT => quit(),
        t if t >= TAG_HOTKEY0 => agent::send(AgentMsg::Hotkey { index: (t - TAG_HOTKEY0) as u32 }),
        _ => {}
    }
}

pub fn quit() {
    let a = agent::get();
    crate::lock::bye("quit");
    a.quitting.store(true, Ordering::Relaxed);
    crate::reverse::stop();
    a.inj.lock().unwrap().release_all();
    crate::audio::stop();
    unsafe {
        let app = msg!(Id; class("NSApplication"), "sharedApplication");
        msg!((); app, "terminate:", null_mut::<c_void>() => Id);
    }
}

/// Left click: panel.  Right click or Ctrl+click: the classic menu.
/// Fires on MouseDown and dispatches asynchronously so AppKit never enters a
/// blocking `trackMouse:untilMouseUp:` loop when clicked via CGEventPost.
extern "C" fn status_clicked(_this: Id, _cmd: Sel, _sender: Id) {
    unsafe {
        let item = STATUS_ITEM.load(Ordering::Acquire);
        if item.is_null() {
            return;
        }
        let button = msg!(Id; item, "button");
        if !button.is_null() {
            msg!((); button, "highlight:", false => bool);
        }
        let app = msg!(Id; class("NSApplication"), "sharedApplication");
        let ev = msg!(Id; app, "currentEvent");
        let ev_ty = if ev.is_null() { 0 } else { msg!(usize; ev, "type") };
        let right = !ev.is_null()
            && (ev_ty == 3 || ev_ty == 4 || (msg!(usize; ev, "modifierFlags") & (1 << 18)) != 0);
        crate::panel::note_status_click();
        if right {
            popup_status_menu();
        } else {
            on_main(Box::new(|| unsafe {
                let item = STATUS_ITEM.load(Ordering::Acquire);
                if !item.is_null() {
                    crate::panel::toggle(item);
                }
            }));
        }
    }
}

pub fn open(target: &str) {
    let _ = std::process::Command::new("open").arg(target).spawn();
}

// ------------------------------------------------------------- hotkeys --

unsafe extern "C" fn hotkey_handler(_next: *mut c_void, event: *mut c_void, _user: *mut c_void) -> i32 {
    let mut id = EventHotKeyID { signature: 0, id: 0 };
    let r = GetEventParameter(
        event,
        u32::from_be_bytes(*b"----"),
        u32::from_be_bytes(*b"hkid"),
        null_mut(),
        std::mem::size_of::<EventHotKeyID>(),
        null_mut(),
        &mut id as *mut _ as *mut c_void,
    );
    if r == 0 {
        info!("Mac keyboard hotkey #{}", id.id);
        agent::send(AgentMsg::Hotkey { index: id.id });
    }
    0
}

/// Register the host's hotkeys for a keyboard attached to the Mac.
pub fn register_hotkeys(list: &[(String, u8, u16)]) {
    unsafe {
        let mut refs = HOTKEYS.lock().unwrap();
        for r in refs.drain(..) {
            UnregisterEventHotKey(r as *mut c_void);
        }
        for (i, (label, mods, hid)) in list.iter().enumerate() {
            if *hid == 0 {
                continue; // mouse-button hotkeys only exist on Windows
            }
            let Some(code) = glide_core::keymap::hid_to_mac(*hid) else { continue };
            let mut m = 0u32;
            if mods & MOD_CTRL != 0 {
                m |= controlKey;
            }
            if mods & MOD_ALT != 0 {
                m |= optionKey;
            }
            if mods & MOD_SHIFT != 0 {
                m |= shiftKey;
            }
            if mods & MOD_WIN != 0 {
                m |= cmdKey;
            }
            let mut out = null_mut();
            let id = EventHotKeyID { signature: u32::from_be_bytes(*b"mkvm"), id: i as u32 };
            let r = RegisterEventHotKey(code as u32, m, id, GetApplicationEventTarget(), 0, &mut out);
            if r == 0 {
                refs.push(out as usize);
            } else {
                warn!("could not register Mac hotkey {label}: {r}");
            }
        }
        info!("{} Mac hotkeys registered", refs.len());
    }
}

// ------------------------------------------------- display reconfiguration --

unsafe extern "C" fn display_cb(_d: CGDirectDisplayID, flags: u32, _u: *mut c_void) {
    if flags & 1 != 0 {
        return; // kCGDisplayBeginConfigurationFlag
    }
    // Debounce: several callbacks arrive per change.
    let gen = DISPLAY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        if DISPLAY_GEN.load(Ordering::SeqCst) == gen {
            agent::refresh_displays(true);
        }
    });
}

// ------------------------------------------------------------ confine tap --

unsafe extern "C" fn tap_cb(_p: *mut c_void, ty: u32, e: CGEventRef, _user: *mut c_void) -> CGEventRef {
    if ty == 0xFFFF_FFFE || ty == 0xFFFF_FFFF {
        CGEventTapEnable(TAP.load(Ordering::Acquire), true);
        return e;
    }
    let ours = CGEventGetIntegerValueField(e, kCGEventSourceUserData) == crate::reverse::MAGIC;
    if !ours && (ty == 5 || ty == 6) && crate::inject::parked_a_while() {
        // The Mac's own mouse moved while Windows has control: show it,
        // and leave it where the person put it.
        crate::inject::PARKED.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::inject::show_cursor();
    }
    let p = CGEventGetLocation(e);
    if ty == kCGEventLeftMouseDown || ty == kCGEventRightMouseDown {
        crate::panel::on_global_mouse_down(p.x, p.y);
        return e;
    }
    if !ours {
        // The Mac's own mouse pushing an outer edge (toward Windows)?
        crate::reverse::check_edge(ty, e, p.x, p.y);
    }
    let a = agent::get();
    if !a.cfg.mac.confine_local_cursor {
        return e;
    }
    // THE half cursor: Glide parks the Mac cursor on a display that shows
    // Windows (deliberately invisible there).  Move events we had posted
    // just before still arrive here afterwards; seeing the cursor on a
    // "hidden" display, this tap pulled it back to the nearest visible
    // edge, where a sliver of it stayed.  Confine only the Mac's own mouse,
    // and never while the cursor is parked.
    if ours || crate::inject::PARKED.load(std::sync::atomic::Ordering::Relaxed) {
        return e;
    }
    let Ok(c) = a.confine.try_lock() else { return e };
    let (vis, hid) = &*c;
    if hid.iter().any(|r| r.contains(p.x, p.y)) && !vis.iter().any(|r| r.contains(p.x, p.y)) {
        let best = vis
            .iter()
            .map(|r| {
                let (x, y) = r.clamp(p.x, p.y);
                ((x - p.x).powi(2) + (y - p.y).powi(2), x, y)
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        if let Some((_, x, y)) = best {
            CGWarpMouseCursorPosition(CGPoint { x, y });
            if !ours {
                // It went onto a display that shows Windows: cross there.
                crate::reverse::hidden_push(p.x, p.y, x, y);
            }
        }
    }
    e
}

// ---------------------------------------------------------------- app ----

pub fn run_app() {
    unsafe {
        let app = msg!(Id; class("NSApplication"), "sharedApplication");
        msg!(bool; app, "setActivationPolicy:", 1isize => isize); // accessory: no Dock icon

        // Keep the process out of App Nap: the network thread must not be throttled.
        let pi = msg!(Id; class("NSProcessInfo"), "processInfo");
        let opts: u64 = (0x00FF_FFFFu64 & !(1u64 << 20)) | 0xFF_0000_0000;
        let act = msg!(Id; pi, "beginActivityWithOptions:reason:", opts => u64, nsstring("Glide low latency input") => Id);
        msg!(Id; act, "retain");

        // Delegate class for the menu.
        let cls = objc_allocateClassPair(class("NSObject"), c"GlideDelegate".as_ptr(), 0);
        class_addMethod(cls, sel("menuNeedsUpdate:"), menu_needs_update as *const c_void, c"v@:@".as_ptr());
        class_addMethod(cls, sel("itemClicked:"), item_clicked as *const c_void, c"v@:@".as_ptr());
        class_addMethod(cls, sel("statusClicked:"), status_clicked as *const c_void, c"v@:@".as_ptr());
        objc_registerClassPair(cls);
        let del = msg!(Id; msg!(Id; cls, "alloc"), "init");
        DELEGATE.store(del, Ordering::Release);

        let bar = msg!(Id; class("NSStatusBar"), "systemStatusBar");
        let item = msg!(Id; bar, "statusItemWithLength:", -1.0f64 => f64);
        msg!(Id; item, "retain");
        let menu = msg!(Id; msg!(Id; class("NSMenu"), "alloc"), "init");
        msg!((); menu, "setAutoenablesItems:", false => bool);
        msg!((); menu, "setDelegate:", del => Id);
        MENU.store(menu, Ordering::Release);
        let button = msg!(Id; item, "button");
        msg!((); button, "setTarget:", del => Id);
        msg!((); button, "setAction:", sel("statusClicked:") => Sel);
        // Trigger on mouse down (standard macOS menu bar behavior) so clicking
        // the icon never enters a blocking modal mouse-up tracking loop.
        msg!(isize; button, "sendActionOn:", 10usize => usize); // left/right mouse down
        // The two Glide screens (bright = connected, faded = not); text if
        // the images are missing, e.g. when run outside the .app bundle.
        let res = std::env::current_exe().ok().and_then(|e| e.parent()?.parent().map(|c| c.join("Resources")));
        if let Some(res) = res {
            for (i, name) in ["menubar-off.png", "menubar-on.png"].iter().enumerate() {
                let f = res.join(name);
                if !f.exists() {
                    continue;
                }
                let img = msg!(Id; msg!(Id; class("NSImage"), "alloc"), "initWithContentsOfFile:", nsstring(&f.display().to_string()) => Id);
                if !img.is_null() {
                    msg!((); img, "setSize:", crate::ffi::CGSize { width: 38.0, height: 18.0 } => crate::ffi::CGSize);
                    MENU_IMAGES[i].store(img, Ordering::Release);
                }
            }
        }
        STATUS_ITEM.store(item, Ordering::Release);
        refresh_title();

        let spec = EventTypeSpec { event_class: u32::from_be_bytes(*b"keyb"), event_kind: 5 };
        InstallEventHandler(GetApplicationEventTarget(), hotkey_handler, 1, &spec, null_mut(), null_mut());

        CGDisplayRegisterReconfigurationCallback(display_cb, null_mut());

        // Listen-only (cannot delay events): keeps the Mac's own cursor off
        // displays that show Windows, notices it pushing toward Windows, and
        // dismisses the non-activating panel on outside clicks.
        if agent::get().cfg.mac.confine_local_cursor || crate::reverse::available() {
            let mask: u64 = (1 << 1) | (1 << 3) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 27);
            let tap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionListenOnly, mask, tap_cb, null_mut());
            if tap.is_null() {
                warn!("confine tap unavailable (permission?)");
            } else {
                TAP.store(tap, Ordering::Release);
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                info!("confine tap active");
            }
        }
        crate::lock::watch_power();
        msg!((); app, "run");
    }
}
