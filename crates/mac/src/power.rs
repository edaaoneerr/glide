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
