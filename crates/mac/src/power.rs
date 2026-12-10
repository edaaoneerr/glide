//! Displays off together with Windows (see crates/win/src/power.rs).

use crate::agent;
use monkvm_core::info;
use monkvm_core::proto::AgentMsg;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
}

static SLEPT: AtomicBool = AtomicBool::new(false);

/// Seconds since the last input on the Mac (its own trackpad/keyboard or
/// anything monkvm injected).
fn idle_secs() -> f64 {
    unsafe { CGEventSourceSecondsSinceLastEventType(1, u32::MAX) }
}

pub fn handle(on: bool, idle_needed: u32) {
    if on {
        if SLEPT.swap(false, Ordering::Relaxed) {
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
            Err(e) => monkvm_core::warn!("power: caffeinate failed: {e}"),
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
