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
}

/// Tell Windows when the Mac's displays go dark or light up again (its
/// monitors then switch inputs by themselves).  One cheap check a second.
pub fn watch_displays() {
    std::thread::Builder::new()
        .name("display-watch".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            crate::lock::tick(idle_secs(), agent::control_here());
            let asleep = displays_asleep() as u8;
            if asleep == 0 {
                crate::engines::tick();
            }
            if REPORTED.load(Ordering::Relaxed) != asleep && agent::is_connected() {
                REPORTED.store(asleep, Ordering::Relaxed);
                info!("power: displays {}", if asleep == 1 { "asleep" } else { "awake" });
                agent::send(AgentMsg::UiCommand { json: format!(r#"{{"cmd":"mac_displays","asleep":{}}}"#, asleep == 1) });
            }
        })
        .ok();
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

static CAFFEINATE: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

/// Hold (or drop) an idle-system-sleep assertion while connected to
/// Windows: `caffeinate -i -w <our pid>` (ends by itself if we exit).
/// Displays still sleep normally / together with Windows'.
pub fn keep_awake(on: bool) {
    let mut c = CAFFEINATE.lock().unwrap();
    if on {
        if let Some(ch) = c.as_mut() {
            if matches!(ch.try_wait(), Ok(None)) {
                return;
            }
        }
        let pid = std::process::id().to_string();
        match Command::new("/usr/bin/caffeinate").args(["-i", "-w", &pid]).spawn() {
            Ok(ch) => {
                info!("power: Mac kept out of idle sleep while connected");
                *c = Some(ch);
            }
            Err(e) => glide_core::warn!("power: caffeinate failed: {e}"),
        }
    } else if let Some(mut ch) = c.take() {
        let _ = ch.kill();
        let _ = ch.wait();
        info!("power: Mac may idle-sleep again");
    }
}

/// Sleep now (Windows panel button).
pub fn sleep_now() {
    keep_awake(false);
    info!("power: sleeping now (asked by Windows)");
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        let _ = Command::new("/usr/bin/pmset").arg("sleepnow").status();
    });
}
