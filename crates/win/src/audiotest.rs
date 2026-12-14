//! Sound test in the panel: live microphone level, "hear myself" (the mic
//! played back on the chosen output) and a test tone.
//!
//! Runs only while the panel's sound test is open (the panel renews it every
//! two seconds; it stops by itself 5 s after the last renewal).  Separate
//! WASAPI shared-mode streams: the real headset routes are not touched.

use crate::shared::*;
use cpal::traits::{DeviceTrait, StreamTrait};
use glide_core::audio::{f32_to_i16, remix, Resampler, RATE};
use glide_core::{info, warn};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Test {
    _inp: Option<cpal::Stream>,
    _out: Option<cpal::Stream>,
    input: String,
    output: String,
    monitor: bool,
}

// cpal streams are not Send on every platform; they only live in TEST and
// are created and dropped under its lock.
struct Holder(Option<Test>);
unsafe impl Send for Holder {}

static TEST: Mutex<Holder> = Mutex::new(Holder(None));
static RENEWED: Mutex<Option<Instant>> = Mutex::new(None);
static LEVEL: AtomicU32 = AtomicU32::new(0);
static ERR: Mutex<Option<String>> = Mutex::new(None);
static TICKER: AtomicBool = AtomicBool::new(false);

/// Start or renew the test (`monitor` = play the mic back on the output).
pub fn renew(shared: &Arc<Shared>, monitor: bool) {
    *RENEWED.lock().unwrap() = Some(Instant::now());
    let cfg = shared.cfg.read().unwrap().audio.clone();
    {
        let mut t = TEST.lock().unwrap();
        let same = t.0.as_ref().map_or(false, |t| {
            t.input == cfg.win_input_device && t.output == cfg.win_output_device && t.monitor == monitor
        });
        if !same {
            t.0 = None; // close the old streams first
            match start(&cfg.win_input_device, &cfg.win_output_device, monitor) {
                Ok(n) => {
                    t.0 = Some(n);
                    *ERR.lock().unwrap() = None;
                }
                Err(e) => {
                    warn!("sound test: {e}");
                    *ERR.lock().unwrap() = Some(e);
                }
            }
        }
    }
    if !TICKER.swap(true, Ordering::AcqRel) {
        let sh = shared.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(120));
                let alive = RENEWED.lock().unwrap().map_or(false, |t| t.elapsed() < Duration::from_secs(5));
                if !alive {
                    break;
                }
                crate::panel::post_level(&sh);
            }
            stop();
            TICKER.store(false, Ordering::Release);
        });
    }
}

pub fn stop() {
    *RENEWED.lock().unwrap() = None;
    crate::audio::set_mac_test_monitor(false);
    if TEST.lock().unwrap().0.take().is_some() {
        info!("sound test stopped");
    }
    LEVEL.store(0, Ordering::Relaxed);
}

/// Levels for the panel (0..100, peak since the last call).
pub fn level_json() -> serde_json::Value {
    let mic = crate::audio::MIC_RUNNING.load(Ordering::Relaxed);
    serde_json::json!({
        "input": LEVEL.swap(0, Ordering::Relaxed),
        "error": ERR.lock().unwrap().clone(),
        "sending": mic,
        "sending_level": crate::audio::MIC_PEAK.swap(0, Ordering::Relaxed),
        "mac_heard": crate::audio::MAC_HEARD.load(Ordering::Relaxed),
        "sent": crate::audio::MIC_SENT.load(Ordering::Relaxed),
    })
}

fn start(input: &str, output: &str, monitor: bool) -> Result<Test, String> {
    let host = cpal::default_host();
    let idev = crate::audio::find_device(&host, input, true).ok_or("no microphone")?;
    let isc = idev.default_input_config().map_err(|e| e.to_string())?;
    let ich = isc.channels() as usize;
    let irate = isc.sample_rate().0;

    // Mic -> monitor queue (mono, at the output rate).  At most ~60 ms
    // queued so hearing yourself stays immediate.
    let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let mut out_stream = None;
    let mut orate = irate;
    let mut monitor_to_mac = false;
    crate::audio::set_mac_test_monitor(false);
    if monitor {
        let odev = crate::audio::find_device(&host, output, false).ok_or("no output device")?;
        let oname = odev.name().unwrap_or_default();
        if crate::vcable::is_cable(&oname) {
            // Procloop excludes Glide's own PID, so send monitor audio directly
            // over K_WIN_OUT to the Mac headset instead of playing into VB-CABLE.
            monitor_to_mac = true;
            orate = RATE;
            crate::audio::set_mac_test_monitor(true);
            info!("sound test: hear myself -> Mac ({oname})");
        } else {
            let osc = odev.default_output_config().map_err(|e| e.to_string())?;
            let och = osc.channels() as usize;
            orate = osc.sample_rate().0;
            let q = queue.clone();
            let mut mixed = Vec::new();
            let mut mono = Vec::new();
            let fill = move |out: &mut [f32]| {
                let frames = out.len() / och;
                mono.clear();
                {
                    let mut q = q.lock().unwrap();
                    for _ in 0..frames {
                        mono.push(q.pop_front().unwrap_or(0.0));
                    }
                }
                mixed.clear();
                remix(&mono, 1, och, &mut mixed);
                out.copy_from_slice(&mixed[..frames * och]);
            };
            let s = crate::audio::build_output(&odev, &osc.config(), osc.sample_format(), fill)?;
            s.play().map_err(|e| e.to_string())?;
            info!("sound test: hear myself on {oname}");
            out_stream = Some(s);
        }
    }
    let max_q = (orate as usize) * 60 / 1000;
    let mut rs = Resampler::new(1, irate, orate);
    let mut mono = Vec::new();
    let mut res = Vec::new();
    let mut stereo16 = Vec::new();
    let take = move |inp: &[f32]| {
        mono.clear();
        remix(inp, ich, 1, &mut mono);
        let pk = (mono.iter().fold(0f32, |m, v| m.max(v.abs())) * 100.0) as u32;
        LEVEL.fetch_max(pk.min(100), Ordering::Relaxed);
        if monitor {
            res.clear();
            rs.process(&mono, &mut res);
            if monitor_to_mac {
                stereo16.clear();
                stereo16.reserve(res.len() * 2);
                for &s in &res {
                    let v = f32_to_i16(s);
                    stereo16.push(v);
                    stereo16.push(v);
                }
                crate::audio::push_mac_test_audio(&stereo16);
            } else {
                let mut q = queue.lock().unwrap();
                q.extend(res.iter().copied());
                while q.len() > max_q {
                    q.pop_front();
                }
            }
        }
    };
    let s = crate::audio::build_input(&idev, &isc.config(), isc.sample_format(), take)?;
    s.play().map_err(|e| e.to_string())?;
    info!("sound test: listening to {}", idev.name().unwrap_or_default());
    Ok(Test { _inp: Some(s), _out: out_stream, input: input.to_string(), output: output.to_string(), monitor })
}

/// A short two-note chime on the chosen output device.
pub fn tone(shared: &Arc<Shared>) {
    let want = shared.cfg.read().unwrap().audio.win_output_device.clone();
    std::thread::spawn(move || {
        let r = (|| -> Result<(), String> {
            let host = cpal::default_host();
            let dev = crate::audio::find_device(&host, &want, false).ok_or("no output device")?;
            let name = dev.name().unwrap_or_default();
            if crate::vcable::is_cable(&name) {
                // Procloop excludes Glide's own PID, so send the test chime
                // directly over K_WIN_OUT to the Mac's headset.
                crate::audio::trigger_mac_test_tone();
                *ERR.lock().unwrap() = None;
                info!("sound test: tone -> Mac ({name})");
                return Ok(());
            }
            let sc = dev.default_output_config().map_err(|e| e.to_string())?;
            let ch = sc.channels() as usize;
            let rate = sc.sample_rate().0 as f32;
            let total = (rate * 0.9) as usize;
            let mut i = 0usize;
            let fill = move |out: &mut [f32]| {
                for f in out.chunks_exact_mut(ch) {
                    let t = i as f32 / rate;
                    let v = if i >= total {
                        0.0
                    } else {
                        let freq = if t < 0.45 { 660.0 } else { 880.0 };
                        let local = if t < 0.45 { t } else { t - 0.45 };
                        let env = (local * 40.0).min(1.0) * (1.0 - local / 0.45).max(0.0);
                        (t * freq * std::f32::consts::TAU).sin() * 0.25 * env
                    };
                    f.fill(v);
                    i += 1;
                }
            };
            let s = crate::audio::build_output(&dev, &sc.config(), sc.sample_format(), fill)?;
            s.play().map_err(|e| e.to_string())?;
            *ERR.lock().unwrap() = None;
            info!("sound test: tone on {}", dev.name().unwrap_or_default());
            std::thread::sleep(Duration::from_millis(1100));
            Ok(())
        })();
        if let Err(e) = r {
            warn!("sound test tone: {e}");
            *ERR.lock().unwrap() = Some(e);
        }
    });
}
