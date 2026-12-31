//! Waking a sleeping Mac over Bluetooth.
//!
//! A Mac paired once with this PC (see `blehid`) looks for it even while it
//! sleeps: it connects as soon as the PC appears and wakes up.  Measured on
//! macOS 26.7 in real sleep: screen on 2.4 s after the PC appeared.  Bluetooth is
//! used only while a wake is wanted; nothing is published otherwise.

use crate::blehid::BleHid;
use crate::shared::Shared;
use glide_core::{info, warn};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct State {
    running: bool,
    until: Instant,
    /// No Bluetooth here: not tried again before this.
    not_before: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Try to wake the Mac for the next `secs`.  Asking again extends it.
pub fn ask(shared: &Arc<Shared>, secs: u64) {
    let now = Instant::now();
    let mut g = STATE.lock().unwrap();
    let s = g.get_or_insert(State { running: false, until: now, not_before: None });
    if s.not_before.is_some_and(|t| now < t) {
        return;
    }
    s.until = s.until.max(now + Duration::from_secs(secs));
    if !s.running {
        let sh = shared.clone();
        s.running = std::thread::Builder::new().name("ble-wake".into()).spawn(move || run(&sh)).is_ok();
    }
}

/// Over?  Decided under the lock, so a new `ask` never meets a dying thread.
fn over(shared: &Shared) -> bool {
    let mut g = STATE.lock().unwrap();
    let Some(s) = g.as_mut() else { return true };
    let now = Instant::now();
    if shared.connected() {
        // The network takes over; a moment more, it may still be half awake.
        s.until = s.until.min(now + Duration::from_secs(3));
    }
    if now >= s.until {
        s.running = false;
        return true;
    }
    false
}

fn run(shared: &Arc<Shared>) {
    let t0 = Instant::now();
    'offer: loop {
        let hid = match BleHid::start(true) {
            Ok(h) => h,
            Err(e) => {
                warn!("bluetooth wake: {e}");
                if let Some(s) = STATE.lock().unwrap().as_mut() {
                    s.running = false;
                    s.not_before = Some(Instant::now() + Duration::from_secs(30));
                }
                return;
            }
        };
        info!("bluetooth wake: offered after {} ms", t0.elapsed().as_millis());
        // When it was last heard, or the offer began.
        let mut heard = Instant::now();
        let mut sent = 0;
        let mut next = Instant::now();
        loop {
            if over(shared) {
                info!("bluetooth wake: over after {} ms, {sent} signal(s) sent", t0.elapsed().as_millis());
                return;
            }
            if hid.listeners() > 0 {
                heard = Instant::now();
                // The connection alone wakes it from real sleep; with only the
                // screen off it takes a mouse move or a key.
                if sent < 4 && Instant::now() >= next {
                    let r = (hid.nudge(), hid.tap_shift());
                    sent += 1;
                    info!("bluetooth wake: Mac there after {} ms, signal {sent}: {r:?}", t0.elapsed().as_millis());
                    next = Instant::now() + Duration::from_millis(1500);
                }
            } else if heard.elapsed() >= Duration::from_secs(6) {
                // A weak link can break off half way: appear afresh.
                info!("bluetooth wake: nobody came in 6 s, offering again");
                continue 'offer;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
