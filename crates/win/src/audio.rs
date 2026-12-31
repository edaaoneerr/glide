//! Headset sharing on Windows (cpal / WASAPI).
//!
//! * output -> Mac: Mac system audio arrives over UDP and plays on the
//!   headset (Windows' own sound keeps playing too).
//! * mic -> Mac: the headset microphone is captured and sent to the Mac.
//!
//! Nothing runs while both routes point at Windows: no socket, no streams.

use crate::shared::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use glide_core::audio::*;
use glide_core::config::AudioCfg;
use glide_core::layout::{Computer, SourceOp};
use glide_core::proto::HostMsg;
use glide_core::{info, warn};
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

enum Cmd {
    /// (routes, key, cfg)
    Apply(Routes, [u8; 32], AudioCfg),
    Stop,
}

static TX: OnceLock<Mutex<Sender<Cmd>>> = OnceLock::new();
static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

/// For the sound test: the Mac's UDP address is known (its packets reach
/// Windows), microphone packets sent, peak (0..100) of the mic being sent.
pub static MAC_HEARD: AtomicBool = AtomicBool::new(false);
pub static MIC_SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static MIC_PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static MIC_RUNNING: AtomicBool = AtomicBool::new(false);
/// A Mac app records from the virtual microphone (from the Mac's keepalive):
/// the headset microphone is captured only then.
static MIC_WANTED: AtomicBool = AtomicBool::new(false);
/// Windows' default output is VB-CABLE, listed under the Mac headset's name:
/// the person chose to hear Windows on the Mac.  Windows' sound (every
/// process but Glide) is then captured and sent there.  Only then.
pub static WIN_OUT_WANTED: AtomicBool = AtomicBool::new(false);
/// The Mac says its output is a Bluetooth headset (panel text only).
pub static MAC_HEADSET_BT: AtomicBool = AtomicBool::new(false);
/// Sound self-test: send Windows' sound for a moment whatever the output.
pub static FORCE_FORWARD: AtomicBool = AtomicBool::new(false);
/// Sound test "hear myself" targeting the Mac headset (VB-CABLE).
static TEST_MONITOR: AtomicBool = AtomicBool::new(false);
static TEST_TONE_GEN: AtomicU64 = AtomicU64::new(0);
static TEST_OUT_ACTIVE: AtomicBool = AtomicBool::new(false);
static TEST_OUT: Mutex<VecDeque<i16>> = Mutex::new(VecDeque::new());

/// Queue 48 kHz stereo PCM samples to be mixed into the Windows -> Mac audio
/// stream (`K_WIN_OUT`).  Needed because `procloop` excludes Glide's own PID.
pub fn push_mac_test_audio(stereo_48k: &[i16]) {
    let mut q = TEST_OUT.lock().unwrap();
    q.extend(stereo_48k.iter().copied());
    // Cap at ~2 seconds of stereo 48 kHz audio so memory stays bounded.
    let max = RATE as usize * 2 * 2;
    if q.len() > max {
        let drop_n = (q.len() - max) & !1;
        q.drain(..drop_n);
    }
    TEST_OUT_ACTIVE.store(!q.is_empty(), Ordering::Release);
}

pub fn set_mac_test_monitor(on: bool) {
    TEST_MONITOR.store(on, Ordering::Relaxed);
    if !on {
        TEST_OUT.lock().unwrap().clear();
        TEST_OUT_ACTIVE.store(false, Ordering::Release);
    }
}

/// Play Glide's two-note sound-test chime directly over `K_WIN_OUT` to the
/// Mac's headset (since `procloop` excludes Glide's own process from loopback).
pub fn trigger_mac_test_tone() {
    let gen = TEST_TONE_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let already_running = WIN_OUT_RUNNING.load(Ordering::Relaxed);
    let mut samples = Vec::with_capacity((RATE as usize * 9 / 10) * 2);
    let rate = RATE as f32;
    let total = (rate * 0.9) as usize;
    for i in 0..total {
        let t = i as f32 / rate;
        let freq = if t < 0.45 { 660.0 } else { 880.0 };
        let local = if t < 0.45 { t } else { t - 0.45 };
        let env = (local * 40.0).min(1.0) * (1.0 - local / 0.45).max(0.0);
        let v = f32_to_i16((t * freq * std::f32::consts::TAU).sin() * 0.25 * env);
        samples.push(v);
        samples.push(v);
    }
    if already_running {
        push_mac_test_audio(&samples);
    } else {
        FORCE_FORWARD.store(true, Ordering::Relaxed);
        std::thread::spawn(move || {
            // Wait briefly for `sync_loop` + Mac to start the K_WIN_OUT stream.
            std::thread::sleep(Duration::from_millis(650));
            push_mac_test_audio(&samples);
            std::thread::sleep(Duration::from_millis(1300));
            if TEST_TONE_GEN.load(Ordering::Relaxed) == gen {
                FORCE_FORWARD.store(false, Ordering::Relaxed);
            }
        });
    }
}

fn drain_test_out(dst: &mut Vec<i16>, base: &[i16]) -> bool {
    if !TEST_OUT_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let mut q = TEST_OUT.lock().unwrap();
    if q.is_empty() {
        TEST_OUT_ACTIVE.store(false, Ordering::Release);
        return false;
    }
    let n = if base.is_empty() { FRAMES * 2 } else { base.len() };
    dst.clear();
    dst.reserve(n);
    for i in 0..n {
        let b = base.get(i).copied().unwrap_or(0);
        let t = q.pop_front().unwrap_or(0);
        dst.push(b.saturating_add(t));
    }
    if q.is_empty() {
        TEST_OUT_ACTIVE.store(false, Ordering::Release);
    }
    true
}
pub static WIN_OUT_RUNNING: AtomicBool = AtomicBool::new(false);
static HEADSET_SENT: Mutex<String> = Mutex::new(String::new());
/// A Windows app records from VB-CABLE: ask the Mac for its headset mic.
static WIN_APP_RECORDING: AtomicBool = AtomicBool::new(false);
pub static MAC_MIC_LIVE: AtomicBool = AtomicBool::new(false);
pub static VCABLE_PRESENT: AtomicBool = AtomicBool::new(false);

fn tx() -> &'static Mutex<Sender<Cmd>> {
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Cmd>();
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut eng: Option<Engine> = None;
                loop {
                    let c = match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(c) => c,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(e) = eng.as_mut() {
                                e.sync_mic();
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    // Always tear down first: streams are rebuilt on any change.
                    if let Some(e) = eng.take() {
                        e.stop();
                    }
                    if let Cmd::Apply(r, k, cfg) = c {
                        if r.any() || cfg.headset != "win" {
                            match Engine::start(&r, &k, &cfg) {
                                Ok(e) => eng = Some(e),
                                Err(e) => warn!("audio: {e}"),
                            }
                        }
                    }
                }
            })
            .expect("audio thread");
        Mutex::new(tx)
    })
}

/// Called on connect and whenever the routes change.  Sends the Mac its
/// part and (re)starts the local streams.
/// Frames left of the microphone self-test tone.
pub static MIC_TONE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn apply(shared: &Arc<Shared>) {
    if crate::lockscreen::is_helper() {
        return;
    }
    let mut cfg = shared.cfg.read().unwrap().audio.clone();
    // Everything crosses over automatically: no settings.  The headset is
    // where it is plugged in (a Bluetooth headset on the Mac = on the Mac,
    // decided by the Mac); both computers' sound reaches it, its microphone
    // is offered to both.  Old saved choices are ignored.
    cfg.output = "mac".into();
    cfg.mic = "mac".into();
    cfg.headset = "auto".into();
    let routes = if shared.connected() { cfg.routes() } else { Routes::default() };
    if !shared.connected() {
        cfg.headset = "win".into(); // nothing to listen for
    }
    let key = {
        let mut k = KEY.lock().unwrap();
        *k.get_or_insert_with(|| {
            let mut b = [0u8; 32];
            let _ = getrandom_fill(&mut b);
            b
        })
    };
    shared.send(HostMsg::Audio {
        routes: routes.clone(),
        key: key.to_vec(),
        port: cfg.port,
        buffer_ms: cfg.buffer_ms,
        mic_device: cfg.mac_mic_device.clone(),
    });
    if routes.mic_to_mac {
        // The Mac's virtual microphone takes this microphone's name.
        let (sh, want) = (shared.clone(), cfg.win_input_device.clone());
        std::thread::spawn(move || {
            let host = cpal::default_host();
            if let Some(name) = find_device(&host, &want, true).and_then(|d| d.name().ok()) {
                sh.send(HostMsg::MicName { name });
            }
        });
    }
    if shared.connected() {
        // Older Macs don't know this message: send it only when needed.
        let mut sent = HEADSET_SENT.lock().unwrap();
        let mode = if cfg.headset.is_empty() { "auto" } else { cfg.headset.as_str() };
        if mode != "auto" || !sent.is_empty() {
            shared.send(HostMsg::Headset { mode: mode.to_string() });
            *sent = if mode == "auto" { String::new() } else { mode.to_string() };
        }
    } else {
        HEADSET_SENT.lock().unwrap().clear();
    }
    crate::mute::set(routes.out_to_mac && cfg.output == "maconly");
    info!("audio routes: output={} mic={}", cfg.output, cfg.mic);
    let _ = tx().lock().unwrap().send(Cmd::Apply(routes, key, cfg));
}

/// Change routes (from a hotkey or a menu), save them, apply.
pub fn set_route(shared: &Arc<Shared>, output: SourceOp, mic: SourceOp) {
    set_route_mode(shared, output, mic, None)
}

/// Like `set_route`; `mode` sets the headset output directly ("win", "mac", "maconly").
pub fn set_route_mode(shared: &Arc<Shared>, output: SourceOp, mic: SourceOp, mode: Option<&str>) {
    if crate::lockscreen::is_helper() {
        return;
    }
    fn step(cur: &str, op: SourceOp) -> String {
        match op {
            SourceOp::Keep => cur.to_string(),
            SourceOp::Set(c) => if c == Computer::Mac { "mac" } else { "win" }.to_string(),
            SourceOp::Toggle => if cur == "win" { "mac" } else { "win" }.to_string(),
        }
    }
    {
        let mut cfg = shared.cfg.write().unwrap();
        let o = match mode {
            Some(m @ ("win" | "mac" | "maconly")) => m.to_string(),
            _ => step(&cfg.audio.output, output),
        };
        let m = step(&cfg.audio.mic, mic);
        if o == cfg.audio.output && m == cfg.audio.mic {
            return;
        }
        cfg.audio.output = o;
        cfg.audio.mic = m;
        if let Err(e) = cfg.save(&shared.cfg_path) {
            warn!("saving audio routes: {e}");
        }
    }
    apply(shared);
    shared.tray_refresh();
}

/// New connection = new key.
pub fn new_session() {
    *KEY.lock().unwrap() = None;
}

pub fn stop() {
    if crate::lockscreen::is_helper() {
        return;
    }
    let _ = tx().lock().unwrap().send(Cmd::Stop);
}

fn getrandom_fill(b: &mut [u8]) -> Result<(), String> {
    // Reuse the core key generator (base64 of 32 random bytes).
    let k = glide_core::net::generate_key();
    let raw = glide_core::net::parse_key(&k)?;
    b.copy_from_slice(&raw[..b.len()]);
    Ok(())
}

pub(crate) fn find_device(host: &cpal::Host, want: &str, input: bool) -> Option<cpal::Device> {
    if !want.trim().is_empty() {
        let w = want.to_lowercase();
        if !input {
            if let Some(def) = host.default_output_device() {
                if def.name().map_or(false, |n| n.to_lowercase().contains(&w)) {
                    return Some(def);
                }
            }
        }
        let devs = if input { host.input_devices().ok() } else { host.output_devices().ok() };
        if let Some(d) = devs.and_then(|mut it| it.find(|d| d.name().map_or(false, |n| n.to_lowercase().contains(&w)))) {
            return Some(d);
        }
        warn!("audio: device '{want}' not found, using default");
    }
    if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    }
}

struct Engine {
    stop: Arc<AtomicBool>,
    _out: Option<cpal::Stream>,
    _inp: Option<cpal::Stream>,
    inp_on: bool,
    mic_used: Option<std::time::Instant>,
    /// Windows' sound -> Mac (process loopback thread) while chosen.
    lp: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
    /// Mac headset mic -> VB-CABLE render stream, opened lazily ONLY while a
    /// Windows app records from VB-CABLE so we never hold a conflicting pin
    /// open while Spotify or other apps play audio.
    _cable: Option<cpal::Stream>,
    mac_mic: Arc<Mutex<Jitter>>,
    cable_allowed: bool,
    hello: Option<(Arc<UdpSocket>, Arc<Crypto>, Arc<Mutex<Option<SocketAddr>>>)>,
    ticks: u32,
    hello_seq: u64,
    rx_thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    fn start(r: &Routes, key: &[u8; 32], cfg: &AudioCfg) -> Result<Engine, String> {
        let sock = UdpSocket::bind(("0.0.0.0", cfg.port)).map_err(|e| format!("udp {}: {e}", cfg.port))?;
        sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
        let sock = Arc::new(sock);
        let crypto = Arc::new(Crypto::new(key));
        let stop = Arc::new(AtomicBool::new(false));
        let mac_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
        let jitter = Arc::new(Mutex::new(Jitter::new(2, cfg.buffer_ms)));
        let mac_mic = Arc::new(Mutex::new(Jitter::new(1, cfg.buffer_ms)));
        let host = cpal::default_host();

        // Receiver: learns the Mac's address, feeds the jitter buffer.
        let rx_thread = {
            let (sock, crypto, stop, mac_addr, jitter, mac_mic) =
                (sock.clone(), crypto.clone(), stop.clone(), mac_addr.clone(), jitter.clone(), mac_mic.clone());
            std::thread::Builder::new()
                .name("audio-rx".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    while !stop.load(Ordering::Relaxed) {
                        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                        let Some((kind, seq, s)) = crypto.open(&buf[..n]) else { continue };
                        {
                            let mut a = mac_addr.lock().unwrap();
                            if *a != Some(from) {
                                info!("audio: Mac at {from}");
                                *a = Some(from);
                                MAC_HEARD.store(true, Ordering::Relaxed);
                            }
                        }
                        if kind == K_MAC_MIC {
                            mac_mic.lock().unwrap().push(seq, &s);
                        } else if kind == K_MAC_OUT {
                            jitter.lock().unwrap().push(seq, &s);
                        } else if kind == K_HELLO {
                            MIC_WANTED.store(s.first().map_or(true, |&v| v != 0), Ordering::Relaxed);
                            MAC_HEADSET_BT.store(s.get(1).is_some_and(|&v| v != 0), Ordering::Relaxed);
                        }
                    }
                })
                .ok()
        };

        let mut out_stream = None;
        let bt_out = crate::vcable::bluetooth_names(false);
        let bt_in = crate::vcable::bluetooth_names(true);
        let is_bt = |d: &cpal::Device, bt: &[String]| d.name().map(|n| bt.iter().any(|b| *b == n)).unwrap_or(false);
        let out_dev = if r.out_to_mac { find_device(&host, &cfg.win_output_device, false) } else { None };
        let out_dev = match out_dev {
            // Windows' output is "the Mac" (VB-CABLE): Mac sound stays on the Mac.
            Some(d) if d.name().map(|n| crate::vcable::is_cable(&n)).unwrap_or(false) => None,
            Some(d) if is_bt(&d, &bt_out) && cfg.win_output_device.trim().is_empty() => {
                info!("audio: {} is Bluetooth (may be the Mac's headset): not opened", d.name().unwrap_or_default());
                None
            }
            d => d,
        };
        if let Some(dev) = out_dev {
            let sc = dev.default_output_config().map_err(|e| e.to_string())?;
            let ch = sc.channels() as usize;
            let rate = sc.sample_rate().0;
            let config: cpal::StreamConfig = sc.config();
            let jitter = jitter.clone();
            let mut rs = Resampler::new(2, RATE, rate);
            let mut pending: Vec<f32> = Vec::new(); // resampled stereo not yet played
            let mut tmp16 = vec![0i16; FRAMES * 2];
            let mut tmpf = Vec::with_capacity(FRAMES * 2);
            let mut mixed = Vec::new();
            let fill = move |out: &mut [f32]| {
                let frames = out.len() / ch;
                while pending.len() / 2 < frames {
                    jitter.lock().unwrap().pull(&mut tmp16);
                    tmpf.clear();
                    tmpf.extend(tmp16.iter().map(|&s| i16_to_f32(s)));
                    rs.process(&tmpf, &mut pending);
                }
                mixed.clear();
                remix(&pending[..frames * 2], 2, ch, &mut mixed);
                out.copy_from_slice(&mixed[..frames * ch]);
                pending.drain(..frames * 2);
            };
            let s = build_output(&dev, &config, sc.sample_format(), fill)?;
            s.play().map_err(|e| e.to_string())?;
            info!("audio: Mac sound -> {} ({} Hz, {} ch)", dev.name().unwrap_or_default(), rate, ch);
            out_stream = Some(s);
        }

        let mut in_stream = None;
        let in_dev = if r.mic_to_mac { find_device(&host, &cfg.win_input_device, true) } else { None };
        let in_dev = match in_dev {
            Some(d) if is_bt(&d, &bt_in) && cfg.win_input_device.trim().is_empty() => {
                info!("audio: {} is Bluetooth (may be the Mac's headset): not opened", d.name().unwrap_or_default());
                None
            }
            d => d,
        };
        if let Some(dev) = in_dev {
            let sc = dev.default_input_config().map_err(|e| e.to_string())?;
            let ch = sc.channels() as usize;
            let rate = sc.sample_rate().0;
            let config: cpal::StreamConfig = sc.config();
            let mut rs = Resampler::new(1, rate, RATE);
            let mut mono = Vec::new();
            let mut acc: Vec<f32> = Vec::new();
            let mut seq = 0u64;
            let mut frame16 = vec![0i16; FRAMES];
            let mut phase = 0f32;
            let (sock, crypto, mac_addr) = (sock.clone(), crypto.clone(), mac_addr.clone());
            let take = move |inp: &[f32]| {
                mono.clear();
                remix(inp, ch, 1, &mut mono);
                let pk = (mono.iter().fold(0f32, |m, v| m.max(v.abs())) * 100.0) as u32;
                MIC_PEAK.fetch_max(pk.min(100), Ordering::Relaxed);
                rs.process(&mono, &mut acc);
                let to = *mac_addr.lock().unwrap();
                while acc.len() >= FRAMES {
                    for (d, s) in frame16.iter_mut().zip(acc.drain(..FRAMES)) {
                        *d = f32_to_i16(s);
                    }
                    // Self-test (mictest.request): a 440 Hz tone instead of the voice.
                    if MIC_TONE.load(Ordering::Relaxed) > 0 {
                        MIC_TONE.fetch_sub(1, Ordering::Relaxed);
                        for d in frame16.iter_mut() {
                            phase = (phase + 440.0 / RATE as f32) % 1.0;
                            *d = ((phase * std::f32::consts::TAU).sin() * 0.3 * 32767.0) as i16;
                        }
                    }
                    seq += 1;
                    if let Some(to) = to {
                        let _ = sock.send_to(&crypto.seal(K_MIC, seq, &frame16), to);
                        MIC_SENT.fetch_add(1, Ordering::Relaxed);
                    }
                }
            };
            // Built now, started only while a Mac app records (sync_mic).
            let s = build_input(&dev, &config, sc.sample_format(), take)?;
            info!("audio: {} ({} Hz, {} ch) -> Mac microphone (when a Mac app records)", dev.name().unwrap_or_default(), rate, ch);
            in_stream = Some(s);
        }

        // Check VB-CABLE availability without opening any stream yet: keeping
        // a stream open on CABLE In 16ch blocks CABLE Input with 0x8889000A.
        let cable_present = cfg.headset != "win" && crate::vcable::cable_render_present();
        VCABLE_PRESENT.store(cable_present, Ordering::Relaxed);

        let mut e = Engine {
            stop,
            _out: out_stream,
            _inp: in_stream,
            inp_on: false,
            mic_used: None,
            lp: None,
            _cable: None,
            mac_mic,
            cable_allowed: cable_present,
            hello: Some((sock.clone(), crypto.clone(), mac_addr.clone())),
            ticks: 0,
            hello_seq: 0,
            rx_thread,
        };
        e.sync_mic();
        Ok(e)
    }

    /// Capture the microphone only while the Mac wants it.
    fn sync_mic(&mut self) {
        self.sync_loop();
        let Some(s) = self._inp.as_ref() else { return };
        let asked = MIC_WANTED.load(Ordering::Relaxed) || MIC_TONE.load(Ordering::Relaxed) > 0;
        // Apps (dictation above all) open and close the microphone again and
        // again, and give up when the first moments are silent: keep the
        // capture running for a minute after the last use so a reopened
        // microphone has sound at once.
        if asked {
            self.mic_used = Some(std::time::Instant::now());
        }
        let want = asked || self.mic_used.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60));
        if want == self.inp_on {
            return;
        }
        let r = if want { s.play().map_err(|e| e.to_string()) } else { s.pause().map_err(|e| e.to_string()) };
        match r {
            Ok(()) => {
                self.inp_on = want;
                MIC_RUNNING.store(want, Ordering::Relaxed);
                info!("audio: microphone capture {}", if want { "on (a Mac app records)" } else { "off" });
            }
            Err(e) => {
                warn!("audio: microphone {}: {e}", if want { "start" } else { "pause" });
                self.inp_on = want; // don't retry every 50 ms
            }
        }
    }

    /// Every 50 ms on the audio thread.  Every 500 ms: is Windows' output
    /// the Mac (VB-CABLE as default output)?  Does a Windows app record from
    /// the Mac headset microphone (VB-CABLE capture)?  Tell the Mac both.
    fn sync_loop(&mut self) {
        self.ticks += 1;
        if self.ticks % 10 != 0 {
            return;
        }
        let Some((sock, crypto, addr)) = self.hello.clone() else { return };
        let Some(to) = *addr.lock().unwrap() else { return };
        let fwd = FORCE_FORWARD.load(Ordering::Relaxed)
            || TEST_MONITOR.load(Ordering::Relaxed)
            || crate::vcable::default_output_is_cable();
        let rec = self.cable_allowed && crate::vcable::app_recording();
        if rec != WIN_APP_RECORDING.swap(rec, Ordering::Relaxed) {
            info!("audio: Windows app {} the Mac headset microphone", if rec { "uses" } else { "no longer uses" });
        }
        if rec && self._cable.is_none() {
            match open_cable_stream(self.mac_mic.clone()) {
                Ok(s) => self._cable = Some(s),
                Err(e) => warn!("audio: VB-CABLE: {e}"),
            }
        } else if !rec && self._cable.is_some() {
            // Release the WASAPI stream completely when no app is recording.
            self._cable = None;
        }
        self.hello_seq += 1;
        let _ = sock.send_to(&crypto.seal(K_WIN_HELLO, self.hello_seq, &[rec as i16, fwd as i16]), to);
        WIN_OUT_WANTED.store(fwd, Ordering::Relaxed);
        if fwd == self.lp.is_some() {
            return;
        }
        if let Some((stop, t)) = self.lp.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = t.join();
            WIN_OUT_RUNNING.store(false, Ordering::Relaxed);
            info!("audio: Windows sound -> Mac off");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let t = std::thread::Builder::new().name("win-to-mac".into()).spawn(move || {
            let mut seq = 0u64;
            let mut mixed = Vec::with_capacity(FRAMES * 2);
            WIN_OUT_RUNNING.store(true, Ordering::Relaxed);
            let r = crate::procloop::run(st, |frame| {
                let to_send = if drain_test_out(&mut mixed, frame) {
                    mixed.as_slice()
                } else if frame.is_empty() {
                    return;
                } else {
                    frame
                };
                seq += 1;
                let to = *addr.lock().unwrap();
                if let Some(to) = to {
                    let _ = sock.send_to(&crypto.seal(K_WIN_OUT, seq, to_send), to);
                    LOOP_SENT.fetch_add(1, Ordering::Relaxed);
                }
            });
            WIN_OUT_RUNNING.store(false, Ordering::Relaxed);
            if let Err(e) = r {
                warn!("audio: Windows sound -> Mac: {e}");
            }
        });
        match t {
            Ok(t) => {
                info!("audio: Windows sound -> Mac on (Windows output = the Mac)");
                self.lp = Some((stop, t));
            }
            Err(e) => warn!("audio: {e}"),
        }
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        WIN_OUT_WANTED.store(false, Ordering::Relaxed);
        if let Some((stop, t)) = self.lp.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = t.join();
        }
        WIN_OUT_RUNNING.store(false, Ordering::Relaxed);
        self._cable = None;
        WIN_APP_RECORDING.store(false, Ordering::Relaxed);
        MAC_MIC_LIVE.store(false, Ordering::Relaxed);
        MIC_WANTED.store(false, Ordering::Relaxed);
        MIC_RUNNING.store(false, Ordering::Relaxed);
        MAC_HEARD.store(false, Ordering::Relaxed);
        self._out = None;
        self._inp = None;
        if let Some(t) = self.rx_thread.take() {
            let _ = t.join();
        }
        info!("audio: stopped");
    }
}

/// Open the VB-CABLE playback stream on pin 1 (`CABLE Input`, or Windows'
/// default output when it is VB-CABLE) so WASAPI shared mode mixes cleanly
/// with Spotify and other apps instead of locking the kernel pin via 16ch.
fn open_cable_stream(mic: Arc<Mutex<Jitter>>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    if crate::vcable::default_output_is_cable() {
        if let Some(def) = host.default_output_device() {
            if let Ok(s) = build_cable(&def, mic.clone()) {
                return Ok(s);
            }
        }
    }
    let cable = |d: &cpal::Device| d.name().map(|n| crate::vcable::is_cable(&n)).unwrap_or(false);
    let all: Vec<cpal::Device> = host.output_devices().map_err(|e| e.to_string())?.collect();
    if let Some(d) = crate::vcable::main_cable_index().and_then(|i| all.get(i)).filter(|d| cable(d)) {
        if let Ok(s) = build_cable(d, mic.clone()) {
            return Ok(s);
        }
    }
    let mut last_err = String::from("VB-CABLE not found");
    for d in all.into_iter().filter(cable) {
        match build_cable(&d, mic.clone()) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Play the Mac headset microphone (mono) into VB-CABLE's input.
fn build_cable(dev: &cpal::Device, mic: Arc<Mutex<Jitter>>) -> Result<cpal::Stream, String> {
    let sc = dev.default_output_config().map_err(|e| e.to_string())?;
    let ch = sc.channels() as usize;
    let rate = sc.sample_rate().0;
    let config: cpal::StreamConfig = sc.config();
    let mut rs = Resampler::new(1, RATE, rate);
    let mut pending: Vec<f32> = Vec::new();
    let mut tmp16 = vec![0i16; FRAMES];
    let mut tmpf = Vec::with_capacity(FRAMES);
    let mut mixed = Vec::new();
    let fill = move |out: &mut [f32]| {
        let frames = out.len() / ch;
        while pending.len() < frames {
            let live = mic.lock().unwrap().pull(&mut tmp16);
            MAC_MIC_LIVE.store(live, Ordering::Relaxed);
            tmpf.clear();
            tmpf.extend(tmp16.iter().map(|&s| i16_to_f32(s)));
            rs.process(&tmpf, &mut pending);
        }
        mixed.clear();
        remix(&pending[..frames], 1, ch, &mut mixed);
        out.copy_from_slice(&mixed[..frames * ch]);
        pending.drain(..frames);
    };
    let s = build_output(dev, &config, sc.sample_format(), fill)?;
    s.play().map_err(|e| e.to_string())?;
    info!("audio: Mac headset mic -> {} ({} Hz, {} ch)", dev.name().unwrap_or_default(), rate, ch);
    Ok(s)
}

fn err_cb(e: cpal::StreamError) {
    warn!("audio stream: {e}");
}

/// Build an output stream for any sample format, converting from f32.
pub(crate) fn build_output(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    fmt: cpal::SampleFormat,
    mut fill: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<cpal::Stream, String> {
    use cpal::SampleFormat as F;
    let mut buf: Vec<f32> = Vec::new();
    let r = match fmt {
        F::F32 => dev.build_output_stream(config, move |o: &mut [f32], _| fill(o), err_cb, None),
        F::I16 => dev.build_output_stream(
            config,
            move |o: &mut [i16], _| {
                buf.resize(o.len(), 0.0);
                fill(&mut buf);
                for (d, s) in o.iter_mut().zip(&buf) {
                    *d = f32_to_i16(*s);
                }
            },
            err_cb,
            None,
        ),
        F::I32 => dev.build_output_stream(
            config,
            move |o: &mut [i32], _| {
                buf.resize(o.len(), 0.0);
                fill(&mut buf);
                for (d, s) in o.iter_mut().zip(&buf) {
                    *d = (s.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
                }
            },
            err_cb,
            None,
        ),
        f => return Err(format!("unsupported output format {f:?}")),
    };
    r.map_err(|e| e.to_string())
}

pub(crate) fn build_input(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    fmt: cpal::SampleFormat,
    mut take: impl FnMut(&[f32]) + Send + 'static,
) -> Result<cpal::Stream, String> {
    use cpal::SampleFormat as F;
    let mut buf: Vec<f32> = Vec::new();
    let r = match fmt {
        F::F32 => dev.build_input_stream(config, move |i: &[f32], _| take(i), err_cb, None),
        F::I16 => dev.build_input_stream(
            config,
            move |i: &[i16], _| {
                buf.clear();
                buf.extend(i.iter().map(|&s| i16_to_f32(s)));
                take(&buf);
            },
            err_cb,
            None,
        ),
        F::I32 => dev.build_input_stream(
            config,
            move |i: &[i32], _| {
                buf.clear();
                buf.extend(i.iter().map(|&s| s as f32 / i32::MAX as f32));
                take(&buf);
            },
            err_cb,
            None,
        ),
        f => return Err(format!("unsupported input format {f:?}")),
    };
    r.map_err(|e| e.to_string())
}

/// Recording devices for the panel: (names, default name).  Listed in the
/// background when a panel opens; WASAPI enumeration takes a moment.
static INPUTS: Mutex<(Vec<String>, String)> = Mutex::new((Vec::new(), String::new()));
static OUTPUTS: Mutex<(Vec<String>, String)> = Mutex::new((Vec::new(), String::new()));

pub fn list_inputs_async(shared: &Arc<Shared>) {
    if crate::lockscreen::is_helper() {
        return;
    }
    let sh = shared.clone();
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let mut names: Vec<String> = host.input_devices().map(|it| it.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        names.retain(|n| seen.insert(n.clone()));
        let def = host.default_input_device().and_then(|d| d.name().ok()).unwrap_or_default();
        *INPUTS.lock().unwrap() = (names, def);
        let mut names: Vec<String> = host.output_devices().map(|it| it.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
        let def = host.default_output_device().and_then(|d| d.name().ok()).unwrap_or_default();
        // The cable's 16-channel pin is not an output of its own.
        names.retain(|n| !(crate::vcable::is_cable(n) && n.starts_with(crate::vcable::EXTRA_PIN_NAME)));
        let mut seen = std::collections::HashSet::new();
        names.retain(|n| seen.insert(n.clone()));
        *OUTPUTS.lock().unwrap() = (names, def);
        sh.tray_refresh();
    });
}

pub fn inputs_json() -> serde_json::Value {
    let (names, def) = INPUTS.lock().unwrap().clone();
    serde_json::json!({ "list": names, "default": def })
}

pub fn outputs_json() -> serde_json::Value {
    let (names, def) = OUTPUTS.lock().unwrap().clone();
    serde_json::json!({ "list": names, "default": def })
}

/// Windows-sound packets sent to the Mac (diagnostics / sound test).
pub static LOOP_SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn mac_headset_line(shared: &Arc<Shared>) -> String {
    let p = shared.dir.join("diag-mac.txt");
    let _ = std::fs::remove_file(&p);
    shared.send(HostMsg::DiagRequest);
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(200));
        if let Ok(s) = std::fs::read_to_string(&p) {
            return s.lines().find(|l| l.starts_with("headset:")).unwrap_or("headset: (no headset line: Mac build too old?)").to_string();
        }
    }
    "headset: (no answer from the Mac)".into()
}

/// End-to-end sound test (soundtest.request): Windows' sound is sent to
/// the Mac for 4 s whatever the output (the person's choice is left alone);
/// something else must play meanwhile (a tone from Glide itself is never
/// sent: its own process is left out).  The Mac reports what it received
/// and played before and during.  Result: soundtest.txt.
pub fn sound_selftest(shared: &Arc<Shared>) {
    if crate::lockscreen::is_helper() {
        return;
    }
    use std::fmt::Write as _;
    let mut out = String::new();
    let host = cpal::default_host();
    let def = host.default_output_device().and_then(|d| d.name().ok()).unwrap_or_default();
    let _ = writeln!(out, "connected {}  Windows output {:?} (is the Mac: {})  cable names {:?}", shared.connected(), def, crate::vcable::is_cable(&def), crate::vcable::cable_names());
    let _ = writeln!(out, "before: {}", mac_headset_line(shared));
    FORCE_FORWARD.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(1500));
    let sent0 = LOOP_SENT.load(Ordering::Relaxed);
    let _ = writeln!(out, "forwarding running: {}", WIN_OUT_RUNNING.load(Ordering::Relaxed));
    std::thread::sleep(Duration::from_millis(1500));
    let _ = writeln!(out, "during: {}", mac_headset_line(shared));
    let _ = writeln!(out, "Windows sound packets sent to the Mac in ~2 s: {}", LOOP_SENT.load(Ordering::Relaxed) - sent0);
    FORCE_FORWARD.store(false, Ordering::Relaxed);
    let _ = writeln!(out, "PASS if packets rise, peak > 1000 and played peak > 20/1000 while something plays on Windows");
    info!("sound self-test done");
    let _ = std::fs::write(shared.dir.join("soundtest.txt"), out);
}

/// The Mac's output device (from the Mac), for the panel.
pub static MAC_OUTPUT: Mutex<String> = Mutex::new(String::new());

/// The Mac told its output device.  A Bluetooth headset there: VB-CABLE's
/// output and microphone take its name on Windows ("Eda's AirPods Pro"),
/// once per new headset (renaming needs one administrator prompt).
pub fn mac_output(shared: &Arc<Shared>, name: String, bluetooth: bool) {
    if crate::lockscreen::is_helper() {
        return;
    }
    *MAC_OUTPUT.lock().unwrap() = name.clone();
    if !bluetooth || name.trim().is_empty() {
        return;
    }
    let dir = shared.dir.clone();
    std::thread::spawn(move || {
        let Some((play, rec, extra)) = crate::vcable::cable_names() else { return };
        if play == name && rec == name && !extra.iter().any(|e| *e == name) {
            return;
        }
        let asked = dir.join("cable-name.txt");
        // "3 " marks the rename using FormFactor/Physical_External pin detection.
        let mark = format!("3 {name}");
        if std::fs::read_to_string(&asked).map(|s| s.trim() == mark).unwrap_or(false) {
            return; // already asked for this name (declined or failed): not again
        }
        let _ = std::fs::write(&asked, &mark);
        info!("audio: naming VB-CABLE {:?}/{:?} -> {:?} (administrator prompt)", play, rec, name);
        if !crate::vcable::request_rename(&name, &dir.join("rename-audio.txt")) {
            warn!("audio: renaming VB-CABLE could not start");
        }
    });
}
