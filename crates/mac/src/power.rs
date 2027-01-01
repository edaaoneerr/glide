//! Displays off together with Windows (see crates/win/src/power.rs).

use crate::agent;
use glide_core::info;
use glide_core::proto::AgentMsg;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsAsleep(display: u32) -> u32;
}

/// True when every display of the Mac is asleep (dark).
pub fn displays_asleep() -> bool {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe {
        if CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n) != 0 || n == 0 {
            return false;
        }
        ids[..n as usize].iter().all(|&d| CGDisplayIsAsleep(d) != 0)
    }
}

/// 0 = awake, 1 = asleep, 2 = not reported on this connection yet.
static REPORTED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);

/// A new connection: report the displays' state again.
pub fn reset_report() {
    REPORTED.store(2, Ordering::Relaxed);
    crate::lock::reset_report();
}

/// Tell Windows when the Mac's displays go dark or light up again (its
/// monitors then switch inputs by themselves).  One cheap check a second.
pub fn watch_displays() {
    keep_awake(false);
    std::thread::Builder::new()
        .name("display-watch".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            crate::lock::tick(idle_secs(), agent::control_here());
            let asleep = displays_asleep() as u8;
            stay_lit(asleep == 1);
            // In case the wake-up message never came.
            let slept = *RESTING.lock().unwrap();
            if asleep == 0 && slept.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) {
                rested();
            }
            if REPORTED.load(Ordering::Relaxed) != asleep && agent::is_connected() {
                REPORTED.store(asleep, Ordering::Relaxed);
                info!("power: displays {}", if asleep == 1 { "asleep" } else { "awake" });
                agent::send(AgentMsg::UiCommand { json: format!(r#"{{"cmd":"mac_displays","asleep":{}}}"#, asleep == 1) });
            }
        })
        .ok();
}

/// How long an untouched lock screen stays lit.
const LOCK_SCREEN: Duration = Duration::from_secs(600);

/// A locked Mac turns its displays off after about 30 seconds, whatever the
/// display-sleep setting says.  The monitor then leaves the Mac although
/// somebody just switched to it to type the password.  So while it is locked
/// and a monitor shows the Mac, its displays are kept on for a while.
fn stay_lit(asleep: bool) {
    static HELD: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);
    static SINCE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let shown = !asleep && crate::lock::locked() && agent::is_connected() && agent::shows_mac() && RESTING.lock().unwrap().is_none();
    let mut since = SINCE.lock().unwrap();
    if !shown {
        *since = None;
    }
    // Counts from the moment it came up or from the last input.
    let want = shown && {
        let t = since.get_or_insert_with(std::time::Instant::now).elapsed();
        t.min(Duration::from_secs_f64(idle_secs().max(0.0))) < LOCK_SCREEN
    };
    let mut held = HELD.lock().unwrap();
    if want == held.is_some() {
        return;
    }
    if let Some(mut c) = held.take() {
        let _ = c.kill();
        let _ = c.wait();
        info!("power: lock screen may go dark again");
        return;
    }
    let pid = std::process::id().to_string();
    match Command::new("/usr/bin/caffeinate").args(["-d", "-w", &pid]).spawn() {
        Ok(c) => {
            info!("power: lock screen kept lit, a monitor shows the Mac");
            *held = Some(c);
        }
        Err(e) => glide_core::warn!("power: caffeinate failed: {e}"),
    }
}

static SLEPT: AtomicBool = AtomicBool::new(false);

/// Seconds since the last input on the Mac (its own trackpad/keyboard or
/// anything Glide injected).
fn idle_secs() -> f64 {
    unsafe { CGEventSourceSecondsSinceLastEventType(1, u32::MAX) }
}

pub fn handle(on: bool, idle_needed: u32) {
    if on {
        // Also when they went dark by the Mac's own display-sleep timer.
        if SLEPT.swap(false, Ordering::Relaxed) || displays_asleep() {
            info!("power: waking displays");
            let _ = Command::new("/usr/bin/caffeinate").args(["-u", "-t", "2"]).spawn();
        }
        return;
    }
    let idle = idle_secs();
    if idle < idle_needed as f64 {
        info!("power: Mac used {idle:.0} s ago, staying on");
        agent::send(AgentMsg::UiCommand { json: r#"{"cmd":"mac_busy"}"#.into() });
        return;
    }
    if SLEPT.swap(true, Ordering::Relaxed) {
        return;
    }
    info!("power: displays off");
    let _ = Command::new("/usr/bin/pmset").arg("displaysleepnow").status();
    // Watch for local use while asleep: then wake Windows too.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(3));
        while SLEPT.load(Ordering::Relaxed) {
            if idle_secs() < 2.0 {
                SLEPT.store(false, Ordering::Relaxed);
                info!("power: Mac used, telling Windows");
                agent::send(AgentMsg::UiCommand { json: r#"{"cmd":"mac_active"}"#.into() });
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

// ------------------------------------------------ system sleep control --

/// The running assertion and whether it is the "connected" one.
static CAFFEINATE: std::sync::Mutex<Option<(std::process::Child, bool)>> = std::sync::Mutex::new(None);

/// Keep the Mac reachable, displays still sleep normally:
/// * connected to Windows: no idle sleep (`caffeinate -i`);
/// * not connected (Windows off or asleep): no idle sleep while the Mac is
///   plugged in (`caffeinate -s` counts only on power, never on battery).
///
/// A sleeping MacBook cannot be woken over Wi-Fi, so a monitor could not be
/// switched to it.  Sleep from the Apple menu still works.
pub fn keep_awake(connected: bool) {
    let mut c = CAFFEINATE.lock().unwrap();
    if RESTING.lock().unwrap().is_some() {
        return;
    }
    if let Some((ch, kind)) = c.as_mut() {
        if *kind == connected && matches!(ch.try_wait(), Ok(None)) {
            return;
        }
    }
    let pid = std::process::id().to_string();
    let new = Command::new("/usr/bin/caffeinate").args([if connected { "-i" } else { "-s" }, "-w", &pid]).spawn();
    // The new one is up before the old one ends: no gap to fall asleep in.
    drop_assertion(&mut c);
    match new {
        Ok(ch) => {
            info!("power: Mac kept out of idle sleep {}", if connected { "while connected" } else { "while plugged in" });
            *c = Some((ch, connected));
        }
        Err(e) => glide_core::warn!("power: caffeinate failed: {e}"),
    }
}

/// Set while the Mac goes to sleep or sleeps.  `caffeinate -s` would keep a
/// plugged-in Mac half awake although somebody just chose Sleep.
static RESTING: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// The Mac is going to sleep: Glide does not stand in the way.
pub fn rest() {
    let mut c = CAFFEINATE.lock().unwrap();
    *RESTING.lock().unwrap() = Some(std::time::Instant::now());
    drop_assertion(&mut c);
}

/// Awake again.
pub fn rested() {
    if RESTING.lock().unwrap().take().is_some() {
        keep_awake(agent::is_connected());
    }
}

fn drop_assertion(c: &mut Option<(std::process::Child, bool)>) {
    if let Some((mut ch, _)) = c.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
}

/// Sleep now (Windows panel button).
pub fn sleep_now() {
    drop_assertion(&mut CAFFEINATE.lock().unwrap());
    info!("power: sleeping now (asked by Windows)");
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        let _ = Command::new("/usr/bin/pmset").arg("sleepnow").status();
    });
}
