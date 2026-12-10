//! Headset sharing on Windows (cpal / WASAPI).
//!
//! * output -> Mac: Mac system audio arrives over UDP and plays on the
//!   headset (Windows' own sound keeps playing too).
//! * mic -> Mac: the headset microphone is captured and sent to the Mac.
//!
//! Nothing runs while both routes point at Windows: no socket, no streams.

use crate::shared::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use monkvm_core::audio::*;
use monkvm_core::config::AudioCfg;
use monkvm_core::layout::{Computer, SourceOp};
use monkvm_core::proto::HostMsg;
use monkvm_core::{info, warn};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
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
/// The headset is on the Mac (from the Mac's keepalive): Windows' own sound
/// is captured (loopback) and sent there.  Only then.
pub static WIN_OUT_WANTED: AtomicBool = AtomicBool::new(false);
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
    let _ = tx().lock().unwrap().send(Cmd::Stop);
}

fn getrandom_fill(b: &mut [u8]) -> Result<(), String> {
    // Reuse the core key generator (base64 of 32 random bytes).
    let k = monkvm_core::net::generate_key();
    let raw = monkvm_core::net::parse_key(&k)?;
    b.copy_from_slice(&raw[..b.len()]);
    Ok(())
}

pub(crate) fn find_device(host: &cpal::Host, want: &str, input: bool) -> Option<cpal::Device> {
    if !want.trim().is_empty() {
        let w = want.to_lowercase();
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
    _loop: Option<cpal::Stream>,
    loop_on: bool,
    _cable: Option<cpal::Stream>,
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
                            WIN_OUT_WANTED.store(s.get(1).is_some_and(|&v| v != 0), Ordering::Relaxed);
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

        // Headset on the Mac: Windows' own sound, captured from the output
        // device (WASAPI loopback), goes there.  Started only while the Mac
        // asks for it (sync_mic).
        let mut loop_stream = None;
        if cfg.headset != "win" {
            // What Windows apps play = the default output device.
            match build_loopback(&host, "", sock.clone(), crypto.clone(), mac_addr.clone()) {
                Ok(s) => loop_stream = Some(s),
                Err(e) => warn!("audio: Windows sound -> Mac unavailable: {e}"),
            }
        }

        // Headset microphone on the Mac -> VB-CABLE ("CABLE Input").
        let mut cable_stream = None;
        if cfg.headset != "win" {
            // Exact lookup, never the default device (no warning when absent).
            let dev = host
                .output_devices()
                .ok()
                .and_then(|mut it| it.find(|d| d.name().map(|n| n.contains(crate::vcable::PLAY_NAME)).unwrap_or(false)));
            VCABLE_PRESENT.store(dev.is_some(), Ordering::Relaxed);
            if let Some(dev) = dev {
                match build_cable(&dev, mac_mic.clone()) {
                    Ok(s) => {
                        let _ = s.pause(); // runs only while the headset is on the Mac
                        cable_stream = Some(s)
                    }
                    Err(e) => warn!("audio: VB-CABLE: {e}"),
                }
            }
        }

        let mut e = Engine {
            stop,
            _out: out_stream,
            _inp: in_stream,
            inp_on: false,
            _loop: loop_stream,
            loop_on: false,
            _cable: cable_stream,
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
        let want = MIC_WANTED.load(Ordering::Relaxed) || MIC_TONE.load(Ordering::Relaxed) > 0;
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

    /// Send Windows' sound only while the Mac has the headset.
    fn sync_loop(&mut self) {
        // Every 500 ms while the headset is on the Mac: tell the Mac whether
        // a Windows app records from VB-CABLE (it opens its mic only then).
        self.ticks += 1;
        if self._cable.is_some() && WIN_OUT_WANTED.load(Ordering::Relaxed) && self.ticks % 10 == 0 {
            let rec = crate::vcable::app_recording();
            if rec != WIN_APP_RECORDING.swap(rec, Ordering::Relaxed) {
                info!("audio: Windows app {} the headset microphone", if rec { "uses" } else { "no longer uses" });
            }
            if let Some((sock, crypto, addr)) = &self.hello {
                if let Some(to) = *addr.lock().unwrap() {
                    self.hello_seq += 1;
                    let _ = sock.send_to(&crypto.seal(K_WIN_HELLO, self.hello_seq, &[rec as i16]), to);
                }
            }
        }
        let Some(s) = self._loop.as_ref() else { return };
        let want = WIN_OUT_WANTED.load(Ordering::Relaxed);
        if want == self.loop_on {
            return;
        }
        if let Some(c) = self._cable.as_ref() {
            let _ = if want { c.play().is_ok() } else { c.pause().is_ok() };
        }
        let r = if want { s.play().map_err(|e| e.to_string()) } else { s.pause().map_err(|e| e.to_string()) };
        if let Err(e) = r {
            warn!("audio: Windows sound -> Mac {}: {e}", if want { "start" } else { "pause" });
        } else {
            info!("audio: Windows sound -> Mac headset {}", if want { "on" } else { "off" });
        }
        self.loop_on = want;
        WIN_OUT_RUNNING.store(want, Ordering::Relaxed);
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        WIN_OUT_WANTED.store(false, Ordering::Relaxed);
        WIN_OUT_RUNNING.store(false, Ordering::Relaxed);
        self._loop = None;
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

/// Loopback capture of a Windows output device (what Windows plays),
/// resampled to 48 kHz stereo and sent to the Mac as K_WIN_OUT.
fn build_loopback(
    host: &cpal::Host,
    want: &str,
    sock: Arc<UdpSocket>,
    crypto: Arc<Crypto>,
    mac_addr: Arc<Mutex<Option<SocketAddr>>>,
) -> Result<cpal::Stream, String> {
    let dev = find_device(host, want, false).ok_or("no output device")?;
    let sc = dev.default_output_config().map_err(|e| e.to_string())?;
    let ch = sc.channels() as usize;
    let rate = sc.sample_rate().0;
    let config: cpal::StreamConfig = sc.config();
    let mut rs = Resampler::new(2, rate, RATE);
    let mut stereo = Vec::new();
    let mut acc: Vec<f32> = Vec::new();
    let mut frame16 = vec![0i16; FRAMES * 2];
    let mut seq = 0u64;
    let take = move |inp: &[f32]| {
        let Some(to) = *mac_addr.lock().unwrap() else { return };
        stereo.clear();
        remix(inp, ch, 2, &mut stereo);
        rs.process(&stereo, &mut acc);
        while acc.len() >= FRAMES * 2 {
            for (d, s) in frame16.iter_mut().zip(acc.drain(..FRAMES * 2)) {
                *d = f32_to_i16(s);
            }
            seq += 1;
            let _ = sock.send_to(&crypto.seal(K_WIN_OUT, seq, &frame16), to);
            LOOP_SENT.fetch_add(1, Ordering::Relaxed);
        }
    };
    // cpal: an input stream on an output device is a WASAPI loopback capture.
    let s = build_input(&dev, &config, sc.sample_format(), take)?;
    info!("audio: Windows sound from {} ({} Hz, {} ch) -> Mac headset (when the headset is on the Mac)", dev.name().unwrap_or_default(), rate, ch);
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
    let sh = shared.clone();
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let names: Vec<String> = host.input_devices().map(|it| it.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
        let def = host.default_input_device().and_then(|d| d.name().ok()).unwrap_or_default();
        *INPUTS.lock().unwrap() = (names, def);
        let names: Vec<String> = host.output_devices().map(|it| it.filter_map(|d| d.name().ok()).collect()).unwrap_or_default();
        let def = host.default_output_device().and_then(|d| d.name().ok()).unwrap_or_default();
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

/// End-to-end sound test (soundtest.request): a quiet 2.5 s tone on
/// Windows' default output; the Mac reports what it received and played
/// through its headset before and during the tone.  Result: soundtest.txt.
pub fn sound_selftest(shared: &Arc<Shared>) {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "connected {}  headset on Mac (Mac says) {}  loopback running {}", shared.connected(), WIN_OUT_WANTED.load(Ordering::Relaxed), WIN_OUT_RUNNING.load(Ordering::Relaxed));
    let _ = writeln!(out, "before: {}", mac_headset_line(shared));
    let sent0 = LOOP_SENT.load(Ordering::Relaxed);
    let host = cpal::default_host();
    let stream = (|| -> Result<cpal::Stream, String> {
        let dev = host.default_output_device().ok_or("no default output")?;
        let sc = dev.default_output_config().map_err(|e| e.to_string())?;
        let ch = sc.channels() as usize;
        let rate = sc.sample_rate().0 as f32;
        let _ = writeln!(out, "tone on Windows default output: {}", dev.name().unwrap_or_default());
        let mut ph = 0f32;
        let s = build_output(&dev, &sc.config(), sc.sample_format(), move |o: &mut [f32]| {
            for f in o.chunks_mut(ch) {
                ph = (ph + 660.0 / rate) % 1.0;
                let v = (ph * std::f32::consts::TAU).sin() * 0.15;
                for x in f.iter_mut() {
                    *x = v;
                }
            }
        })?;
        s.play().map_err(|e| e.to_string())?;
        Ok(s)
    })();
    match &stream {
        Ok(_) => {
            std::thread::sleep(Duration::from_millis(700));
            let _ = writeln!(out, "during tone: {}", mac_headset_line(shared));
        }
        Err(e) => {
            let _ = writeln!(out, "tone failed: {e}");
        }
    }
    drop(stream);
    let _ = writeln!(out, "Windows sound packets sent to the Mac during the test: {}", LOOP_SENT.load(Ordering::Relaxed) - sent0);
    let _ = writeln!(out, "PASS if 'during tone' shows packets rising, peak > 1000 and played peak > 20/1000 while on_mac is true");
    info!("sound self-test done");
    let _ = std::fs::write(shared.dir.join("soundtest.txt"), out);
}
