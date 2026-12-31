//! The Mac's lock screen, and saying goodbye before the Mac goes away.
//!
//! Lock screen: Glide keeps running while the screen is locked, but macOS does not count injected
//! events as "somebody is here".  `loginwindow` then waits for user activity
//! and rejects even the right password.  So while the screen is locked and
//! input arrives, user activity is declared (as `caffeinate -u` does).
//! This runs on the once-a-second watcher, never in the input path.
//!
//! Goodbye: Windows cannot tell a sleeping Mac from a broken network, so the
//! Mac says why it leaves (`mac_bye`) just before it does.

use crate::agent;
use crate::ffi::*;
use crate::msg;
use glide_core::proto::AgentMsg;
use glide_core::{info, warn};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
    fn CGEventSourceCounterForEventType(state: i32, ty: u32) -> u32;
}
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: Id, user_type: u32, id: *mut u32) -> i32;
    fn IORegisterForSystemPower(
        refcon: *mut c_void,
        port: *mut *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void),
        notifier: *mut u32,
    ) -> u32;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> *mut c_void;
    fn IOAllowPowerChange(port: u32, id: isize) -> i32;
}

const CAN_SLEEP: u32 = 0xE000_0270;
const WILL_SLEEP: u32 = 0xE000_0280;
const HAS_POWERED_ON: u32 = 0xE000_0300;

static LOCKED: AtomicBool = AtomicBool::new(false);
/// 0 / 1 = told Windows, 2 = not on this connection yet.
static REPORTED: AtomicU8 = AtomicU8::new(2);
static ACTIVITY: AtomicU32 = AtomicU32::new(0);
static ROOT_PORT: AtomicU32 = AtomicU32::new(0);
static WOKE: Mutex<Option<Instant>> = Mutex::new(None);

/// Is the lock screen up?  (Refreshed once a second.)
pub fn locked() -> bool {
    LOCKED.load(Ordering::Relaxed)
}

/// A new connection: tell Windows again.
pub fn reset_report() {
    REPORTED.store(2, Ordering::Relaxed);
}

/// The Mac woke from real sleep less than a minute ago: reconnect eagerly.
pub fn just_woke() -> bool {
    WOKE.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(60))
}

fn read_locked() -> bool {
    unsafe {
        let d = CGSessionCopyCurrentDictionary();
        if d.is_null() {
            return false;
        }
        // Toll-free bridged NSDictionary; the key exists only while locked.
        let v = msg!(Id; d as Id, "objectForKey:", nsstring("CGSSessionScreenIsLocked") => Id);
        let on = !v.is_null() && msg!(bool; v, "boolValue");
        CFRelease(d as _);
        on
    }
}

fn declare_activity() {
    unsafe {
        let mut id = ACTIVITY.load(Ordering::Relaxed);
        // 0 = the user is at this computer: also lights the displays.
        let r = IOPMAssertionDeclareUserActivity(nsstring("Glide input"), 0, &mut id);
        if r != 0 {
            warn!("lock: declaring user activity failed: {r:#x}");
        }
        ACTIVITY.store(id, Ordering::Relaxed);
    }
}

// ------------------------------------------------------- typing there --
//
// Which way of posting a key reaches the password field depends on macOS
// (secure input is on there), and a key must not be posted twice.  So one
// way is used per attempt: when Return did not unlock the Mac, the next
// attempt takes the next way, and the one that unlocked it is remembered.
// Only counts are logged, never which key.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// Session tap, no event source.
    Session,
    /// Straight to the HID system, like a driver.
    Hid,
    /// HID tap, as on the unlocked Mac.
    Tap,
}
/// Starts with `Hid`, which unlocked macOS 26.7 where `Session` did not.
/// (The order is what lock-way.txt stores.)
const WAYS: [Way; 3] = [Way::Session, Way::Hid, Way::Tap];

struct Typing {
    way: usize,
    /// This way unlocked the Mac before: a wrong password does not change it.
    proven: bool,
    keys: u32,
    refused: u32,
    /// Key-downs macOS had counted in the session when typing began.
    counted: u32,
    enter: Option<Instant>,
    declared: Option<Instant>,
}
static TYPING: Mutex<Typing> =
    Mutex::new(Typing { way: 1, proven: false, keys: 0, refused: 0, counted: 0, enter: None, declared: None });

fn way_file() -> Option<std::path::PathBuf> {
    glide_core::logger::path().and_then(|p| p.parent().map(|d| d.join("lock-way.txt")))
}

/// Key-downs macOS delivered to this login session so far.
fn session_keys() -> u32 {
    unsafe { CGEventSourceCounterForEventType(0, 10) }
}

/// How to post the next key while the screen is locked.
pub fn way(first_press: bool, enter: bool) -> Way {
    let mut t = TYPING.lock().unwrap();
    if first_press {
        if t.keys == 0 {
            t.counted = session_keys();
        }
        t.keys += 1;
        if enter {
            t.enter = Some(Instant::now());
        }
        if t.declared.map_or(true, |d| d.elapsed() > Duration::from_secs(1)) {
            t.declared = Some(Instant::now());
            std::thread::spawn(|| pool(declare_activity));
        }
    }
    WAYS[t.way]
}

/// The HID system refused a key (it went through the session tap instead).
pub fn refused() {
    TYPING.lock().unwrap().refused += 1;
}

fn typing_changed(t: &mut Typing, what: &str) {
    if t.keys > 0 {
        info!(
            "lock: {what}; {} key presses from Windows by way {:?}, macOS counted {}, refused {}",
            t.keys,
            WAYS[t.way],
            session_keys().wrapping_sub(t.counted),
            t.refused
        );
    }
    t.keys = 0;
    t.refused = 0;
    t.enter = None;
}

/// Once a second: did the last Return unlock the Mac?
fn check_typing(was: bool, now: bool) {
    let mut t = TYPING.lock().unwrap();
    if now && !was {
        t.keys = 0;
        t.refused = 0;
        t.enter = None;
        if let Some(i) = way_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|s| s.trim().parse::<usize>().ok()) {
            if i < WAYS.len() {
                t.way = i;
                t.proven = true;
            }
        }
    } else if was && !now {
        let typed = t.keys > 1 && t.enter.is_some_and(|e| e.elapsed() < Duration::from_secs(6));
        typing_changed(&mut t, "unlocked");
        if typed {
            t.proven = true;
            if let Some(f) = way_file() {
                let _ = std::fs::write(f, t.way.to_string());
            }
        }
    } else if now && t.enter.is_some_and(|e| e.elapsed() >= Duration::from_secs(3)) {
        let real = t.keys > 1; // Return alone only wakes the password field
        typing_changed(&mut t, "still locked after Return");
        if real && !t.proven {
            t.way = (t.way + 1) % WAYS.len();
            info!("lock: the next attempt uses way {:?}", WAYS[t.way]);
        }
    }
}

/// Windows' keyboard/mouse just came to this Mac.
pub fn entered() {
    if locked() {
        std::thread::spawn(|| pool(declare_activity));
    }
}

fn pool(f: impl FnOnce()) {
    unsafe {
        let p = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
        f();
        msg!((); p, "drain");
    }
}

/// Once a second (see power::watch_displays).  `idle`: seconds since the
/// last input, `controlled`: Windows' keyboard and mouse drive this Mac.
pub fn tick(idle: f64, controlled: bool) {
    pool(|| {
        let now = read_locked();
        let was = LOCKED.swap(now, Ordering::Relaxed);
        check_typing(was, now);
        if was != now {
            info!("lock: screen {} (connected to Windows: {})", if now { "locked" } else { "unlocked" }, agent::is_connected());
        }
        // Windows guards its own mouse and keyboard while this is locked.
        if REPORTED.load(Ordering::Relaxed) != now as u8 && agent::is_connected() {
            REPORTED.store(now as u8, Ordering::Relaxed);
            agent::send(AgentMsg::UiCommand { json: format!(r#"{{"cmd":"mac_locked","on":{now}}}"#) });
        }
        if now && controlled && idle < 1.5 {
            declare_activity();
        }
    });
}

/// Tell Windows why the connection is about to end, and give the network
/// writer a moment to send it.
pub fn bye(why: &str) {
    if !agent::is_connected() {
        return;
    }
    info!("bye: {why}");
    agent::send(AgentMsg::UiCommand { json: format!(r#"{{"cmd":"mac_bye","why":"{why}"}}"#) });
    std::thread::sleep(Duration::from_millis(200));
}

unsafe extern "C" fn power_cb(_: *mut c_void, _: u32, ty: u32, arg: *mut c_void) {
    match ty {
        CAN_SLEEP => {
            IOAllowPowerChange(ROOT_PORT.load(Ordering::Relaxed), arg as isize);
        }
        WILL_SLEEP => {
            info!("power: the Mac goes to sleep");
            bye("sleep");
            crate::power::rest();
            IOAllowPowerChange(ROOT_PORT.load(Ordering::Relaxed), arg as isize);
        }
        HAS_POWERED_ON => {
            info!("power: the Mac woke up (screen locked: {})", read_locked());
            *WOKE.lock().unwrap() = Some(Instant::now());
            crate::power::rested();
        }
        _ => {}
    }
}

extern "C" fn will_power_off(_: Id, _: Sel, _: Id) {
    // Log out, restart or shut down.
    bye("off");
}

/// Register for sleep and shutdown (main thread, before the app runs).
pub fn watch_power() {
    unsafe {
        let mut port = null_mut();
        let mut notifier = 0u32;
        let root = IORegisterForSystemPower(null_mut(), &mut port, power_cb, &mut notifier);
        if root == 0 {
            warn!("power: IORegisterForSystemPower failed");
        } else {
            ROOT_PORT.store(root, Ordering::Relaxed);
            CFRunLoopAddSource(CFRunLoopGetMain(), IONotificationPortGetRunLoopSource(port), kCFRunLoopCommonModes);
        }
        let cls = objc_allocateClassPair(class("NSObject"), c"GlidePowerObserver".as_ptr(), 0);
        class_addMethod(cls, sel("willPowerOff:"), will_power_off as *const c_void, c"v@:@".as_ptr());
        objc_registerClassPair(cls);
        let obs = msg!(Id; msg!(Id; cls, "alloc"), "init"); // lives as long as the app
        let center = msg!(Id; msg!(Id; class("NSWorkspace"), "sharedWorkspace"), "notificationCenter");
        msg!((); center, "addObserver:selector:name:object:",
            obs => Id, sel("willPowerOff:") => Sel, nsstring("NSWorkspaceWillPowerOffNotification") => Id, null_mut() => Id);
    }
}
