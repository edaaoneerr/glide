//! The Mac's lock screen, and saying goodbye before the Mac goes away.
//!
//! Lock screen: Glide keeps running while the screen is locked and its
//! events reach the password field, but macOS does not count injected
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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const c_void;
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
static ACTIVITY: AtomicU32 = AtomicU32::new(0);
static ROOT_PORT: AtomicU32 = AtomicU32::new(0);
static WOKE: Mutex<Option<Instant>> = Mutex::new(None);

/// Is the lock screen up?  (Refreshed once a second.)
pub fn locked() -> bool {
    LOCKED.load(Ordering::Relaxed)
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
        if LOCKED.swap(now, Ordering::Relaxed) != now {
            info!("lock: screen {} (connected to Windows: {})", if now { "locked" } else { "unlocked" }, agent::is_connected());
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
            IOAllowPowerChange(ROOT_PORT.load(Ordering::Relaxed), arg as isize);
        }
        HAS_POWERED_ON => {
            info!("power: the Mac woke up (screen locked: {})", read_locked());
            *WOKE.lock().unwrap() = Some(Instant::now());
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
