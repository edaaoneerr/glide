//! Headset sharing on the Mac (raw CoreAudio, no binding crates).
//!
//! * output -> Windows headset: a Core Audio process tap (macOS 14.2+)
//!   captures the system mix and mutes the Mac speakers while it runs; the
//!   audio goes to Windows over UDP.
//! * Windows microphone -> Mac: received over UDP and played into a virtual
//!   loopback device (e.g. BlackHole 2ch), which apps use as microphone.
//!
//! The tap API is looked up at run time so the app still starts on older
//! macOS versions.  Nothing runs while both routes point at Windows.

use crate::ffi::*;
use crate::msg;
use glide_core::audio::*;
use glide_core::proto::AgentMsg;
use glide_core::{info, warn};
use std::ffi::{c_void, CString};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ------------------------------------------------------------------ FFI --

type OSStatus = i32;
type AudioObjectID = u32;
type IOProcID = *mut c_void;

#[repr(C)]
struct PropAddr {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
struct Asbd {
    rate: f64,
    format_id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

impl AudioBufferList {
    unsafe fn bufs<'a>(p: *const AudioBufferList) -> &'a [AudioBuffer] {
        if p.is_null() {
            return &[];
        }
        std::slice::from_raw_parts((*p).buffers.as_ptr(), (*p).count as usize)
    }
}

type IOProc = unsafe extern "C" fn(
    AudioObjectID,
    *const c_void,
    *const AudioBufferList,
    *const c_void,
    *mut AudioBufferList,
    *const c_void,
    *mut c_void,
) -> OSStatus;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(
        obj: AudioObjectID,
        addr: *const PropAddr,
        qsize: u32,
        q: *const c_void,
        size: *mut u32,
        out: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectSetPropertyData(obj: AudioObjectID, addr: *const PropAddr, qsize: u32, q: *const c_void, size: u32, data: *const c_void)
        -> OSStatus;
    fn AudioObjectGetPropertyDataSize(obj: AudioObjectID, addr: *const PropAddr, qsize: u32, q: *const c_void, size: *mut u32)
        -> OSStatus;
    fn AudioHardwareCreateAggregateDevice(desc: Id, out: *mut AudioObjectID) -> OSStatus;
    fn AudioHardwareDestroyAggregateDevice(dev: AudioObjectID) -> OSStatus;
    fn AudioDeviceCreateIOProcID(dev: AudioObjectID, p: IOProc, client: *mut c_void, out: *mut IOProcID) -> OSStatus;
    fn AudioDeviceDestroyIOProcID(dev: AudioObjectID, id: IOProcID) -> OSStatus;
    fn AudioDeviceStart(dev: AudioObjectID, id: IOProcID) -> OSStatus;
    fn AudioDeviceStop(dev: AudioObjectID, id: IOProcID) -> OSStatus;
}

extern "C" {
    fn dlsym(handle: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
}
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

const fn fourcc(s: &[u8; 4]) -> u32 {
    ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
}
const SYSTEM: AudioObjectID = 1;
const GLOBAL: u32 = fourcc(b"glob");
const SCOPE_OUT: u32 = fourcc(b"outp");

fn addr(sel: &[u8; 4], scope: u32) -> PropAddr {
    PropAddr { selector: fourcc(sel), scope, element: 0 }
}

unsafe fn get_u32(obj: AudioObjectID, sel: &[u8; 4]) -> Option<u32> {
    let a = addr(sel, GLOBAL);
    let mut v = 0u32;
    let mut n = 4u32;
    (AudioObjectGetPropertyData(obj, &a, 0, std::ptr::null(), &mut n, &mut v as *mut _ as _) == 0).then_some(v)
}

unsafe fn get_f64(obj: AudioObjectID, sel: &[u8; 4]) -> Option<f64> {
    let a = addr(sel, GLOBAL);
    let mut v = 0f64;
    let mut n = 8u32;
    (AudioObjectGetPropertyData(obj, &a, 0, std::ptr::null(), &mut n, &mut v as *mut _ as _) == 0).then_some(v)
}

unsafe fn get_string(obj: AudioObjectID, sel: &[u8; 4]) -> Option<String> {
    let a = addr(sel, GLOBAL);
    let mut v: Id = std::ptr::null_mut();
    let mut n = std::mem::size_of::<Id>() as u32;
    if AudioObjectGetPropertyData(obj, &a, 0, std::ptr::null(), &mut n, &mut v as *mut _ as _) != 0 {
        return None;
    }
    let s = from_nsstring(v);
    if !v.is_null() {
        msg!((); v, "release");
    }
    s
}

unsafe fn devices() -> Vec<AudioObjectID> {
    let a = addr(b"dev#", GLOBAL);
    let mut n = 0u32;
    if AudioObjectGetPropertyDataSize(SYSTEM, &a, 0, std::ptr::null(), &mut n) != 0 {
        return vec![];
    }
    let mut v = vec![0u32; n as usize / 4];
    if AudioObjectGetPropertyData(SYSTEM, &a, 0, std::ptr::null(), &mut n, v.as_mut_ptr() as _) != 0 {
        return vec![];
    }
    v
}

/// Output-capable device whose name contains `want` (case-insensitive).
unsafe fn find_output_device(want: &str) -> Option<(AudioObjectID, String)> {
    let w = want.to_lowercase();
    for d in devices() {
        let name = get_string(d, b"lnam").unwrap_or_default();
        if !name.to_lowercase().contains(&w) {
            continue;
        }
        let a = addr(b"slay", SCOPE_OUT); // stream configuration
        let mut n = 0u32;
        if AudioObjectGetPropertyDataSize(d, &a, 0, std::ptr::null(), &mut n) == 0 && n > 8 {
            return Some((d, name));
        }
    }
    None
}

fn sym(name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    unsafe { dlsym(RTLD_DEFAULT, c.as_ptr()) }
}

unsafe fn nsnum(v: i64) -> Id {
    msg!(Id; class("NSNumber"), "numberWithLongLong:", v => i64)
}

unsafe fn dict(pairs: &[(&str, Id)]) -> Id {
    let d = msg!(Id; class("NSMutableDictionary"), "dictionary");
    for (k, v) in pairs {
        msg!((); d, "setObject:forKey:", *v => Id, nsstring(k) => Id);
    }
    d
}

unsafe fn array(items: &[Id]) -> Id {
    msg!(Id; class("NSArray"), "arrayWithObjects:count:", items.as_ptr() => *const Id, items.len() => usize)
}

unsafe fn responds(obj: Id, s: &str) -> bool {
    msg!(bool; obj, "respondsToSelector:", sel(s) => Sel)
}

// --------------------------------------------------------------- engine --

struct Shared {
    sock: UdpSocket,
    to: SocketAddr,
    crypto: Crypto,
    stop: AtomicBool,
    mic: Mutex<Jitter>,
    /// Windows' sound for a headset on the Mac (stereo).
    win: Mutex<Jitter>,
}

/// State touched only from the tap's IO thread.
struct TapCtx {
    sh: Arc<Shared>,
    rate: u32,
    rs: Resampler,
    stereo: Vec<f32>,
    acc: Vec<f32>,
    frame: Vec<i16>,
    seq: u64,
}

/// State touched only from the virtual-mic device's IO thread.
struct MicCtx {
    sh: Arc<Shared>,
    rs: Resampler,
    pending: Vec<f32>,
    tmp16: Vec<i16>,
    tmpf: Vec<f32>,
}

struct Tap {
    tap: AudioObjectID,
    agg: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut TapCtx,
}

struct MicOut {
    dev: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut MicCtx,
}

/// State touched only from the headset output's IO thread.
struct PlayCtx {
    sh: Arc<Shared>,
    rs: Resampler,
    pending: Vec<f32>,
    tmp16: Vec<i16>,
    tmpf: Vec<f32>,
}

struct PlayOut {
    dev: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut PlayCtx,
}

struct Engine {
    sh: Arc<Shared>,
    tap: Option<Tap>,
    mic: Option<MicOut>,
    play: Option<PlayOut>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

unsafe impl Send for Engine {}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
/// Last routes from the host (re-applied after installing the driver).
/// The default input before we made "Glide Mikrofon" the default, to put
/// it back when the microphone goes back to Windows.
static PREV_INPUT: Mutex<Option<AudioObjectID>> = Mutex::new(None);
const SCOPE_IN: u32 = fourcc(b"inpt");

/// Our virtual microphone, by UID (its name follows the Windows microphone).
pub(crate) unsafe fn our_mic() -> Option<AudioObjectID> {
    devices().into_iter().find(|&d| get_string(d, b"uid ").as_deref() == Some("com.glide.mic.device"))
}

/// Name of the Mac's default input (for diagnostics).
// Counters for diagnostics / the end-to-end sound test (diag-mac.txt).
static WIN_PKTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WIN_PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static PLAY_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PLAY_PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CAP_PKTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn note_win(s: &[i16]) {
    WIN_PKTS.fetch_add(1, Ordering::Relaxed);
    let pk = s.iter().fold(0u32, |m, &v| m.max(v.unsigned_abs() as u32));
    WIN_PEAK.fetch_max(pk, Ordering::Relaxed);
}

/// Headset section of diag-mac.txt; peaks are reset after reading
/// (0..32767 for received audio, 0..1000 for what was played).
pub fn headset_diag() -> String {
    let dev = unsafe { get_u32(SYSTEM, b"dOut") }.unwrap_or(0);
    let name = if dev == 0 { "-".into() } else { unsafe { get_string(dev, b"lnam") }.unwrap_or_default() };
    let (_, on) = headset_here();
    let play = ENGINE.lock().map(|e| e.as_ref().map_or(false, |e| e.play.is_some())).unwrap_or(false);
    format!(
        "headset: output {:?} ({}) on_mac {} mode {:?} | Windows sound: packets {} peak {} | playing {} callbacks {} played peak {}/1000 | mic -> Windows: running {} packets {} | Windows wants mic {}",
        name,
        if dev == 0 { "-" } else { transport(dev) },
        on,
        HEADSET_MODE.lock().unwrap().clone(),
        WIN_PKTS.load(Ordering::Relaxed),
        WIN_PEAK.swap(0, Ordering::Relaxed),
        play,
        PLAY_CALLS.load(Ordering::Relaxed),
        PLAY_PEAK.swap(0, Ordering::Relaxed),
        MAC_MIC_RUNNING.load(Ordering::Relaxed),
        CAP_PKTS.load(Ordering::Relaxed),
        win_wants_mic(),
    )
}

pub fn default_input_name() -> String {
    unsafe {
        let d = get_u32(SYSTEM, b"dIn ").unwrap_or(0);
        if d == 0 {
            return "-".into();
        }
        let ours = our_mic() == Some(d);
        format!("{}{}", get_string(d, b"lnam").unwrap_or_default(), if ours { " (Glide)" } else { "" })
    }
}

unsafe fn set_default_input(dev: AudioObjectID) -> bool {
    let a = addr(b"dIn ", GLOBAL);
    AudioObjectSetPropertyData(SYSTEM, &a, 0, std::ptr::null(), 4, &dev as *const _ as _) == 0
}

/// Make the Glide microphone the Mac's default input, so apps (and macOS,
/// which otherwise likes to pick an iPhone nearby) use it.
fn take_default_input() {
    unsafe {
        let Some(ours) = our_mic() else { return };
        let cur = get_u32(SYSTEM, b"dIn ").unwrap_or(0);
        if cur == ours {
            return;
        }
        if set_default_input(ours) {
            *PREV_INPUT.lock().unwrap() = Some(cur).filter(|&c| c != 0);
            info!("audio: the Glide microphone is now the default input");
        }
    }
}

fn restore_default_input() {
    let Some(prev) = PREV_INPUT.lock().unwrap().take() else { return };
    unsafe {
        let ours = our_mic();
        if get_u32(SYSTEM, b"dIn ") == ours && set_default_input(prev) {
            info!("audio: default input restored");
        }
    }
}

/// Microphone signal from Windows, for the panel: (when, peak 0..100).
static MIC_SEEN: Mutex<Option<(std::time::Instant, u32)>> = Mutex::new(None);

fn note_mic(s: &[i16]) {
    let peak = s.iter().map(|v| v.unsigned_abs() as u32).max().unwrap_or(0) * 100 / 32768;
    let mut m = MIC_SEEN.lock().unwrap();
    let now = std::time::Instant::now();
    match m.as_mut() {
        // keep the loudest value of the last half second
        Some((t, p)) if now.duration_since(*t) < Duration::from_millis(500) => *p = (*p).max(peak),
        _ => *m = Some((now, peak)),
    }
}

/// For the panel: None = no microphone data in the last 2 s, else peak 0..100.
pub fn mic_level() -> Option<u32> {
    MIC_SEEN.lock().unwrap().filter(|(t, _)| t.elapsed() < Duration::from_secs(2)).map(|(_, p)| p)
}

static LAST: Mutex<Option<(Routes, Vec<u8>, u16, u32, String)>> = Mutex::new(None);

const MIC_DRIVER_PATH: &str = "/Library/Audio/Plug-Ins/HAL/glideMic.driver";
pub const MIC_MISSING: &str = "Mac'te sanal mikrofon kurulu değil: Mac'teki Glide panelinden \"Kur\"a bas";

pub fn mic_driver_installed() -> bool {
    std::path::Path::new(MIC_DRIVER_PATH).exists()
}

/// Run `sudo` with the password on stdin (the password is typed in the
/// panel: macOS' own password window opens on the main display, which may be
/// a monitor showing Windows, so it looked stuck).  None = timed out.
fn sudo(password: &str, args: &[&str], timeout: Duration) -> Option<std::process::Output> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/bin/sudo")
        .args(["-S", "-p", ""])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(format!("{password}\n").as_bytes());
    }
    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if t0.elapsed() < timeout => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Install (or update) the bundled driver: 4 steps, reported through
/// `step(n, total)`; any failure or timeout ends with Err and a reason.
pub fn install_mic_driver(
    password: String,
    step: impl Fn(u32) + Send + 'static,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        let tr = crate::ui::turkish();
        let pick = |en: &str, trs: &str| glide_core::prefs::pick(tr, en, trs).to_string();
        let r = (|| -> Result<(), String> {
            let exe = std::env::current_exe().unwrap_or_default();
            let res = exe.parent().and_then(|p| p.parent()).map(|c| c.join("Resources/glideMic.driver"));
            let Some(src) = res.filter(|p| p.exists()) else {
                return Err(pick("this build has no driver", "sürücü bu sürümde yok"));
            };
            // 1. password
            step(1);
            let o = sudo(&password, &["-k", "-v"], Duration::from_secs(20)).ok_or_else(|| pick("timed out", "zaman aşımı"))?;
            if !o.status.success() {
                return Err(pick("wrong password (or this user is not an administrator)", "şifre yanlış (ya da bu kullanıcı yönetici değil)"));
            }
            // 2. copy
            step(2);
            let src = src.to_string_lossy().to_string();
            let script = format!(
                "mkdir -p /Library/Audio/Plug-Ins/HAL && for d in /Library/Audio/Plug-Ins/HAL/*.driver; do grep -lqs MKVH \"$d\"/Contents/MacOS/* && rm -rf \"$d\"; done; rm -rf '{dst}' && cp -R '{src}' '{dst}' && chown -R root:wheel '{dst}'",
                dst = MIC_DRIVER_PATH,
                src = src.replace('\'', "'\\''")
            );
            let o = sudo(&password, &["/bin/sh", "-c", &script], Duration::from_secs(30)).ok_or_else(|| pick("copying timed out", "kopyalama zaman aşımına uğradı"))?;
            if !o.status.success() {
                return Err(format!("{}: {}", pick("copy failed", "kopyalanamadı"), String::from_utf8_lossy(&o.stderr).trim()));
            }
            // 3. restart Core Audio (the sound stops for a second)
            step(3);
            let _ = sudo(&password, &["/usr/bin/killall", "coreaudiod"], Duration::from_secs(15));
            // 4. wait for the device
            step(4);
            let mut seen = false;
            for _ in 0..80 {
                std::thread::sleep(Duration::from_millis(250));
                seen = seen || unsafe { our_mic() }.is_some();
                // ready = the device exists and the driver reached us
                if seen && crate::micbridge::connected() {
                    return Ok(());
                }
            }
            if seen {
                let why = crate::micbridge::bind_error().unwrap_or_else(|| pick("no reply from the driver", "sürücüden yanıt yok"));
                return Err(format!("{}: {why}", pick("the microphone appeared but cannot connect to Glide", "mikrofon göründü ama Glide'a bağlanamıyor")));
            }
            Err(pick("installed, but macOS does not show \"Glide Mikrofon\" yet: restart the Mac", "kuruldu ama macOS \"Glide Mikrofon\"u henüz göstermiyor: Mac'i yeniden başlat"))
        })();
        let _ = std::process::Command::new("/usr/bin/sudo").arg("-k").status();
        match &r {
            Ok(()) => {
                info!("mic driver installed");
                reapply();
            }
            Err(e) => warn!("mic driver install: {e}"),
        }
        done(r)
    });
}
static HOST_IP: Mutex<Option<IpAddr>> = Mutex::new(None);

pub fn set_host_ip(ip: Option<IpAddr>) {
    *HOST_IP.lock().unwrap() = ip;
    if ip.is_none() {
        stop();
    }
}

pub fn stop() {
    halt();
    restore_default_input();
}

fn halt() {
    if let Some(e) = ENGINE.lock().unwrap().take() {
        e.stop();
    }
}

fn state(ok: bool, text: String) {
    if ok {
        info!("audio: {text}");
    } else {
        warn!("audio: {text}");
    }
    crate::agent::send(AgentMsg::AudioState { ok, text });
}

/// A Windows app records from the virtual microphone (Windows' keepalive,
/// renewed every 500 ms): the headset microphone here is captured only then.
static WIN_WANTS_MIC: Mutex<Option<(bool, std::time::Instant)>> = Mutex::new(None);
pub static MAC_MIC_RUNNING: AtomicBool = AtomicBool::new(false);

fn note_win_hello(s: &[i16]) {
    *WIN_WANTS_MIC.lock().unwrap() = Some((s.first().is_some_and(|&v| v != 0), std::time::Instant::now()));
    *WIN_FORWARDS.lock().unwrap() = Some((s.get(1).is_some_and(|&v| v != 0), std::time::Instant::now()));
}

/// Windows' output is "the Mac" (VB-CABLE under this Mac's headset name):
/// Windows sends its sound, it plays here on the current output.
static WIN_FORWARDS: Mutex<Option<(bool, std::time::Instant)>> = Mutex::new(None);

fn win_forwards() -> bool {
    // Hellos come every 500 ms over UDP; a Wi-Fi hiccup can hold them back
    // for seconds.  Only an explicit "no" or 8 s of silence turns playback
    // off (each flip rebuilt the audio engine: a gap every time).
    WIN_FORWARDS.lock().unwrap().is_some_and(|(w, t)| w && t.elapsed() < Duration::from_secs(8))
}

/// Tell Windows the current output (it names VB-CABLE after a headset).
fn send_output_name(dev: AudioObjectID) {
    static SENT: Mutex<Option<(String, bool)>> = Mutex::new(None);
    if dev == 0 {
        return;
    }
    let name = unsafe { get_string(dev, b"lnam") }.unwrap_or_default();
    let bt = transport(dev) == "bluetooth";
    let mut s = SENT.lock().unwrap();
    if s.as_ref() == Some(&(name.clone(), bt)) {
        return;
    }
    *s = Some((name.clone(), bt));
    crate::agent::send(AgentMsg::MacAudio { output: name, bluetooth: bt });
}

fn win_wants_mic() -> bool {
    WIN_WANTS_MIC.lock().unwrap().is_some_and(|(w, t)| w && t.elapsed() < Duration::from_secs(2))
}

/// Where the headset is ("auto" / "win" / "mac"), from the host.
static HEADSET_MODE: Mutex<String> = Mutex::new(String::new());
/// The headset is on the Mac right now (Mac sound stays here, Windows'
/// sound is played here too).
pub static HEADSET_ON_MAC: AtomicBool = AtomicBool::new(false);

pub fn set_headset_mode(mode: String) {
    let changed = {
        let mut m = HEADSET_MODE.lock().unwrap();
        let changed = *m != mode;
        *m = mode;
        changed
    };
    if changed {
        reapply();
    }
}

fn reapply() {
    // Clone first: an `if let` on the guard would hold LAST locked while
    // apply() locks it again (self-deadlock: Mac audio froze after the
    // first headset change).
    let last = LAST.lock().unwrap().clone();
    if let Some((rt, k, p, b, m)) = last {
        apply(rt, &k, p, b, &m);
    }
}

/// The Mac's current output device and whether the headset counts as being
/// on the Mac: "mac", or "auto" with a Bluetooth output (AirPods, BT
/// headphones).
fn headset_here() -> (AudioObjectID, bool) {
    let dev = unsafe { get_u32(SYSTEM, b"dOut") }.unwrap_or(0);
    let mode = HEADSET_MODE.lock().unwrap().clone();
    let on = match mode.as_str() {
        "mac" => true,
        "win" => false,
        _ => dev != 0 && transport(dev) == "bluetooth",
    };
    (dev, on)
}

/// Apply routes from the host.
pub fn apply(routes: Routes, key: &[u8], port: u16, buffer_ms: u32, mic_device: &str) {
    // One at a time: each Audio message spawns an apply; two racing ones
    // left an engine (with its tap) running unseen.
    static APPLYING: Mutex<()> = Mutex::new(());
    let _one = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
    *LAST.lock().unwrap() = Some((routes.clone(), key.to_vec(), port, buffer_ms, mic_device.to_string()));
    halt();
    let watch_headset = HEADSET_MODE.lock().unwrap().as_str() != "win";
    let (out_dev, on_mac) = headset_here();
    HEADSET_ON_MAC.store(on_mac, Ordering::Relaxed);
    send_output_name(out_dev);
    let fwd = win_forwards();
    // A headset on the Mac keeps its own microphone as the Mac's input.
    if routes.mic_to_mac && mic_driver_installed() && !on_mac {
        take_default_input();
    } else {
        restore_default_input();
    }
    if !routes.any() && !watch_headset {
        return;
    }
    let Some(ip) = *HOST_IP.lock().unwrap() else { return };
    let Ok(key) = <[u8; 32]>::try_from(key) else { return };
    let sock = match UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(s) => s,
        Err(e) => return state(false, format!("UDP: {e}")),
    };
    sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
    let sh = Arc::new(Shared {
        sock,
        to: SocketAddr::new(ip, port),
        crypto: Crypto::new(&key),
        stop: AtomicBool::new(false),
        mic: Mutex::new(Jitter::new(1, buffer_ms)),
        // Windows' sound crosses Wi-Fi to the Mac: at least 60 ms, growing
        // up to 250 ms while packets arrive late (crackling otherwise).
        win: Mutex::new(Jitter::new(2, buffer_ms.max(60)).adaptive(250)),
    });
    let mut eng = Engine { sh: sh.clone(), tap: None, mic: None, play: None, threads: Vec::new() };

    // Keepalive (tells Windows where to send the microphone) + receiver.
    {
        let ka = sh.clone();
        eng.threads.push(std::thread::spawn(move || {
            // Also says whether a Mac app records from the virtual mic:
            // Windows opens the headset microphone only while one does.
            // Body [1]: the headset is on the Mac, Windows sends its sound.
            let mut seq = 0u64;
            let mut last: Option<(bool, std::time::Instant)> = None;
            let mut checked = std::time::Instant::now();
            let mut capturing = false;
            let mut mic_in: Option<MicIn> = None;
            while !ka.stop.load(Ordering::Relaxed) {
                let want = crate::micbridge::app_recording();
                if last.map_or(true, |(w, t)| w != want || t.elapsed() >= Duration::from_millis(500)) {
                    seq += 1;
                    let _ = ka.sock.send_to(&ka.crypto.seal(K_HELLO, seq, &[want as i16, on_mac as i16]), ka.to);
                    last = Some((want, std::time::Instant::now()));
                }
                // Headset microphone -> Windows, only while a Windows app
                // records from it (VB-CABLE under this headset's name).
                let cap = win_wants_mic();
                if cap != capturing {
                    capturing = cap;
                    if cap {
                        match unsafe { start_capture(&ka) } {
                            Ok(m) => mic_in = Some(m),
                            Err(e) => warn!("audio: headset mic -> Windows: {e}"),
                        }
                    } else if let Some(m) = mic_in.take() {
                        unsafe { m.stop() };
                    }
                    MAC_MIC_RUNNING.store(mic_in.is_some(), Ordering::Relaxed);
                }
                // Headset put on / taken off (output device changed): rebuild.
                if watch_headset && checked.elapsed() >= Duration::from_secs(1) {
                    checked = std::time::Instant::now();
                    let (d, on) = headset_here();
                    let f = win_forwards();
                    if on != on_mac || f != fwd || ((on || f) && d != out_dev) {
                        info!("audio: headset {} the Mac, Windows sound {}", if on { "on" } else { "not on" }, if f { "sent here" } else { "not sent here" });
                        std::thread::spawn(reapply); // joins this thread: not from here
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if let Some(m) = mic_in.take() {
                unsafe { m.stop() };
            }
            MAC_MIC_RUNNING.store(false, Ordering::Relaxed);
        }));
    }
    if routes.mic_to_mac {
        if mic_driver_installed() {
            // Our own driver ("Glide Mikrofon") does its own buffering:
            // forward the decrypted PCM to it on the loopback interface.
            let rx = sh.clone();
            eng.threads.push(std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let mut pcm = Vec::with_capacity(FRAMES * 2);
                let mut scratch = Vec::with_capacity(FRAMES * 2 + 4);
                while !rx.stop.load(Ordering::Relaxed) {
                    let Ok((n, _)) = rx.sock.recv_from(&mut buf) else { continue };
                    let pkt = rx.crypto.open(&buf[..n]);
                    if let Some((K_WIN_OUT, seq, s)) = &pkt {
                        { note_win(s); rx.win.lock().unwrap().push(*seq, s); }
                        continue;
                    }
                    if let Some((K_WIN_HELLO, _, s)) = &pkt {
                        note_win_hello(s);
                        continue;
                    }
                    if let Some((K_MIC, _, s)) = pkt {
                        note_mic(&s);
                        pcm.clear();
                        for v in &s {
                            pcm.extend_from_slice(&v.to_le_bytes());
                        }
                        crate::micbridge::send_pcm(&pcm, &mut scratch);
                    }
                }
            }));
            state(true, "mikrofon -> Mac (Glide)".into());
        } else {
            let rx = sh.clone();
            eng.threads.push(std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while !rx.stop.load(Ordering::Relaxed) {
                    let Ok((n, _)) = rx.sock.recv_from(&mut buf) else { continue };
                    match rx.crypto.open(&buf[..n]) {
                        Some((K_MIC, seq, s)) => {
                            note_mic(&s);
                            rx.mic.lock().unwrap().push(seq, &s);
                        }
                        Some((K_WIN_OUT, seq, s)) => {
                        note_win(&s);
                        rx.win.lock().unwrap().push(seq, &s)
                    }
                        Some((K_WIN_HELLO, _, s)) => note_win_hello(&s),
                        _ => {}
                    }
                }
            }));
            match unsafe { start_mic(&sh, mic_device) } {
                Ok((m, name)) => {
                    eng.mic = Some(m);
                    state(true, format!("mikrofon -> {name}"));
                }
                Err(_) => state(false, MIC_MISSING.into()),
            }
        }
    }
    if !routes.mic_to_mac {
        // No microphone receiver running: one just for Windows' sound and
        // its keepalive (which says whether Windows sends its sound).
        let rx = sh.clone();
        eng.threads.push(std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while !rx.stop.load(Ordering::Relaxed) {
                let Ok((n, _)) = rx.sock.recv_from(&mut buf) else { continue };
                match rx.crypto.open(&buf[..n]) {
                    Some((K_WIN_OUT, seq, s)) => {
                        note_win(&s);
                        rx.win.lock().unwrap().push(seq, &s)
                    }
                    Some((K_WIN_HELLO, _, s)) => note_win_hello(&s),
                    _ => {}
                }
            }
        }));
    }
    if fwd {
        // Windows' output is this Mac: its sound plays here on the current
        // output, mixed by macOS; Mac sound is left alone (no tap).
        match unsafe { start_play(&sh, out_dev) } {
            Ok(p) => {
                eng.play = Some(p);
                state(true, "Windows sesi Mac'te çalıyor".into());
            }
            Err(e) => state(false, e),
        }
    } else if on_mac {
        // A headset on the Mac: Mac sound stays here.
        state(true, "Mac sesi Mac'te kalıyor".into());
    } else if routes.out_to_mac {
        match unsafe { start_tap(&sh) } {
            Ok(t) => {
                eng.tap = Some(t);
                state(true, "Mac sesi kulaklığa gidiyor".into());
            }
            Err(e) => state(false, e),
        }
    }
    *ENGINE.lock().unwrap() = Some(eng);
}

impl Engine {
    fn stop(self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        unsafe {
            if let Some(t) = self.tap {
                AudioDeviceStop(t.agg, t.proc_id);
                AudioDeviceDestroyIOProcID(t.agg, t.proc_id);
                AudioHardwareDestroyAggregateDevice(t.agg);
                let f = sym("AudioHardwareDestroyProcessTap");
                if !f.is_null() {
                    let f: unsafe extern "C" fn(AudioObjectID) -> OSStatus = std::mem::transmute(f);
                    f(t.tap);
                }
                drop(Box::from_raw(t.ctx));
            }
            if let Some(m) = self.mic {
                AudioDeviceStop(m.dev, m.proc_id);
                AudioDeviceDestroyIOProcID(m.dev, m.proc_id);
                drop(Box::from_raw(m.ctx));
            }
            if let Some(p) = self.play {
                AudioDeviceStop(p.dev, p.proc_id);
                AudioDeviceDestroyIOProcID(p.dev, p.proc_id);
                drop(Box::from_raw(p.ctx));
            }
        }
        for t in self.threads {
            let _ = t.join();
        }
        info!("audio: stopped");
    }
}

unsafe fn start_tap(sh: &Arc<Shared>) -> Result<Tap, String> {
    let create = sym("AudioHardwareCreateProcessTap");
    let cls = class("CATapDescription");
    if create.is_null() || cls.is_null() {
        return Err("Mac sesini aktarmak için macOS 14.2 veya üstü gerekiyor".into());
    }
    let create: unsafe extern "C" fn(Id, *mut AudioObjectID) -> OSStatus = std::mem::transmute(create);
    let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
    let r = (|| {
        let desc = msg!(Id; msg!(Id; cls, "alloc"), "initStereoGlobalTapButExcludeProcesses:", array(&[]) => Id);
        if desc.is_null() {
            return Err("CATapDescription oluşturulamadı".to_string());
        }
        if responds(desc, "setMuteBehavior:") {
            msg!((); desc, "setMuteBehavior:", 2isize => isize); // CATapMutedWhenTapped
        }
        if responds(desc, "setPrivateTap:") {
            msg!((); desc, "setPrivateTap:", true => bool);
        }
        if responds(desc, "setName:") {
            msg!((); desc, "setName:", nsstring("Glide") => Id);
        }
        let uuid = from_nsstring(msg!(Id; msg!(Id; desc, "UUID"), "UUIDString")).unwrap_or_default();
        let mut tap = 0u32;
        let st = create(desc, &mut tap);
        msg!((); desc, "release");
        if st != 0 || tap == 0 {
            return Err(format!("ses yakalama başlatılamadı ({st}); Sistem Ayarları > Gizlilik > Ses Kaydı iznini kontrol et"));
        }
        // Tap format.
        let mut f = Asbd::default();
        let a = addr(b"tfmt", GLOBAL);
        let mut n = std::mem::size_of::<Asbd>() as u32;
        AudioObjectGetPropertyData(tap, &a, 0, std::ptr::null(), &mut n, &mut f as *mut _ as _);
        let rate = if f.rate > 0.0 { f.rate as u32 } else { 48_000 };
        // Aggregate device around the tap (private: invisible to other apps).
        let out_dev = get_u32(SYSTEM, b"dOut").unwrap_or(0);
        let out_uid = get_string(out_dev, b"uid ").unwrap_or_default();
        let agg_uid = format!("com.glide.tap.{}", std::process::id());
        let mut pairs = vec![
            ("name", nsstring("Glide tap")),
            ("uid", nsstring(&agg_uid)),
            ("private", nsnum(1)),
            ("stacked", nsnum(0)),
            ("tapautostart", nsnum(1)),
            ("taps", array(&[dict(&[("uid", nsstring(&uuid)), ("drift", nsnum(1))])])),
        ];
        if !out_uid.is_empty() {
            pairs.push(("master", nsstring(&out_uid)));
            pairs.push(("subdevices", array(&[dict(&[("uid", nsstring(&out_uid))])])));
        }
        let mut agg = 0u32;
        let st = AudioHardwareCreateAggregateDevice(dict(&pairs), &mut agg);
        if st != 0 {
            let f = sym("AudioHardwareDestroyProcessTap");
            if !f.is_null() {
                let f: unsafe extern "C" fn(AudioObjectID) -> OSStatus = std::mem::transmute(f);
                f(tap);
            }
            return Err(format!("aggregate device ({st})"));
        }
        let ctx = Box::into_raw(Box::new(TapCtx {
            sh: sh.clone(),
            rate,
            rs: Resampler::new(2, rate, RATE),
            stereo: Vec::with_capacity(4096),
            acc: Vec::with_capacity(8192),
            frame: vec![0; FRAMES * 2],
            seq: 0,
        }));
        let mut pid: IOProcID = std::ptr::null_mut();
        let mut st = AudioDeviceCreateIOProcID(agg, tap_proc, ctx as _, &mut pid);
        if st == 0 {
            st = AudioDeviceStart(agg, pid);
        }
        if st != 0 {
            AudioHardwareDestroyAggregateDevice(agg);
            drop(Box::from_raw(ctx));
            return Err(format!("ses yakalama izni yok ya da başlatılamadı ({st}); Sistem Ayarları > Gizlilik ve Güvenlik > Ekran ve Sistem Ses Kaydı"));
        }
        info!("audio: tap {tap} agg {agg} at {rate} Hz, {} ch (flags {:#x})", f.channels, f.flags);
        Ok(Tap { tap, agg, proc_id: pid, ctx })
    })();
    msg!((); pool, "drain");
    r
}

/// Read any float32 buffer layout as interleaved stereo.
unsafe fn read_stereo(list: *const AudioBufferList, out: &mut Vec<f32>) {
    out.clear();
    let bufs = AudioBufferList::bufs(list);
    match bufs {
        [] => {}
        [b] => {
            let ch = b.channels.max(1) as usize;
            let s = std::slice::from_raw_parts(b.data as *const f32, b.bytes as usize / 4);
            for f in s.chunks_exact(ch) {
                out.push(f[0]);
                out.push(if ch > 1 { f[1] } else { f[0] });
            }
        }
        [l, r, ..] => {
            let l = std::slice::from_raw_parts(l.data as *const f32, l.bytes as usize / 4);
            let r = std::slice::from_raw_parts(r.data as *const f32, r.bytes as usize / 4);
            for (a, b) in l.iter().zip(r) {
                out.push(*a);
                out.push(*b);
            }
        }
    }
}

unsafe extern "C" fn tap_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    input: *const AudioBufferList,
    _it: *const c_void,
    _out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let c = &mut *(client as *mut TapCtx);
    let _ = c.rate;
    read_stereo(input, &mut c.stereo);
    c.rs.process(&c.stereo, &mut c.acc);
    while c.acc.len() >= FRAMES * 2 {
        for (d, s) in c.frame.iter_mut().zip(c.acc.drain(..FRAMES * 2)) {
            *d = f32_to_i16(s);
        }
        c.seq += 1;
        // Nothing playing on the Mac: send nothing (Windows plays silence).
        if c.frame.iter().any(|&v| v != 0) {
            let _ = c.sh.sock.send_to(&c.sh.crypto.seal(K_MAC_OUT, c.seq, &c.frame), c.sh.to);
        }
    }
    0
}

unsafe fn start_mic(sh: &Arc<Shared>, want: &str) -> Result<(MicOut, String), String> {
    let want = if want.trim().is_empty() { "BlackHole" } else { want };
    let Some((dev, name)) = find_output_device(want) else {
        return Err(format!("sanal mikrofon '{want}' bulunamadı (BlackHole 2ch kurulu mu?)"));
    };
    let rate = get_f64(dev, b"nsrt").unwrap_or(48_000.0) as u32;
    let ctx = Box::into_raw(Box::new(MicCtx {
        sh: sh.clone(),
        rs: Resampler::new(1, RATE, rate),
        pending: Vec::with_capacity(8192),
        tmp16: vec![0; FRAMES],
        tmpf: Vec::with_capacity(FRAMES),
    }));
    let mut pid: IOProcID = std::ptr::null_mut();
    let mut st = AudioDeviceCreateIOProcID(dev, mic_proc, ctx as _, &mut pid);
    if st == 0 {
        st = AudioDeviceStart(dev, pid);
    }
    if st != 0 {
        drop(Box::from_raw(ctx));
        return Err(format!("{name} başlatılamadı ({st})"));
    }
    info!("audio: mic -> {name} at {rate} Hz");
    Ok((MicOut { dev, proc_id: pid, ctx }, name))
}

/// The Mac's default input (the headset microphone) captured for Windows.
struct CapCtx {
    sh: Arc<Shared>,
    rs: Resampler,
    mono: Vec<f32>,
    acc: Vec<f32>,
    frame: Vec<i16>,
    seq: u64,
}

struct MicIn {
    dev: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut CapCtx,
}

impl MicIn {
    unsafe fn stop(self) {
        AudioDeviceStop(self.dev, self.proc_id);
        AudioDeviceDestroyIOProcID(self.dev, self.proc_id);
        drop(Box::from_raw(self.ctx));
        info!("audio: headset mic -> Windows off");
    }
}

unsafe fn start_capture(sh: &Arc<Shared>) -> Result<MicIn, String> {
    let mut dev = get_u32(SYSTEM, b"dIn ").unwrap_or(0);
    if dev != 0 && our_mic() == Some(dev) {
        // Our virtual mic is the default input (Windows' microphone): use
        // the real one it replaced.
        dev = PREV_INPUT.lock().unwrap().unwrap_or(0);
    }
    if dev == 0 {
        return Err("no input device".into());
    }
    let rate = get_f64(dev, b"nsrt").unwrap_or(48_000.0) as u32;
    let ctx = Box::into_raw(Box::new(CapCtx {
        sh: sh.clone(),
        rs: Resampler::new(1, rate, RATE),
        mono: Vec::with_capacity(4096),
        acc: Vec::with_capacity(8192),
        frame: vec![0; FRAMES],
        seq: 0,
    }));
    let mut pid: IOProcID = std::ptr::null_mut();
    let mut st = AudioDeviceCreateIOProcID(dev, cap_proc, ctx as _, &mut pid);
    if st == 0 {
        st = AudioDeviceStart(dev, pid);
    }
    if st != 0 {
        drop(Box::from_raw(ctx));
        return Err(format!("start ({st}); microphone permission?"));
    }
    info!("audio: headset mic (device {dev}, {rate} Hz) -> Windows on");
    Ok(MicIn { dev, proc_id: pid, ctx })
}

unsafe extern "C" fn cap_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    input: *const AudioBufferList,
    _it: *const c_void,
    _out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let c = &mut *(client as *mut CapCtx);
    c.mono.clear();
    let bufs = AudioBufferList::bufs(input);
    match bufs {
        [] => return 0,
        [b] => {
            let ch = b.channels.max(1) as usize;
            let s = std::slice::from_raw_parts(b.data as *const f32, b.bytes as usize / 4);
            for f in s.chunks_exact(ch) {
                c.mono.push(f.iter().sum::<f32>() / ch as f32);
            }
        }
        [b, ..] => {
            // Non-interleaved: the first channel is enough for a voice.
            let s = std::slice::from_raw_parts(b.data as *const f32, b.bytes as usize / 4);
            c.mono.extend_from_slice(s);
        }
    }
    let mono = std::mem::take(&mut c.mono);
    c.rs.process(&mono, &mut c.acc);
    c.mono = mono;
    while c.acc.len() >= FRAMES {
        for (d, s) in c.frame.iter_mut().zip(c.acc.drain(..FRAMES)) {
            *d = f32_to_i16(s);
        }
        c.seq += 1;
        let _ = c.sh.sock.send_to(&c.sh.crypto.seal(K_MAC_MIC, c.seq, &c.frame), c.sh.to);
        CAP_PKTS.fetch_add(1, Ordering::Relaxed);
    }
    0
}

/// Play Windows' sound on the Mac's output device (the headset).
unsafe fn start_play(sh: &Arc<Shared>, dev: AudioObjectID) -> Result<PlayOut, String> {
    if dev == 0 {
        return Err("Mac'te ses çıkışı yok".into());
    }
    let rate = get_f64(dev, b"nsrt").unwrap_or(48_000.0) as u32;
    let ctx = Box::into_raw(Box::new(PlayCtx {
        sh: sh.clone(),
        rs: Resampler::new(2, RATE, rate),
        pending: Vec::with_capacity(8192),
        tmp16: vec![0; FRAMES * 2],
        tmpf: Vec::with_capacity(FRAMES * 2),
    }));
    let mut pid: IOProcID = std::ptr::null_mut();
    let mut st = AudioDeviceCreateIOProcID(dev, play_proc, ctx as _, &mut pid);
    if st == 0 {
        st = AudioDeviceStart(dev, pid);
    }
    if st != 0 {
        drop(Box::from_raw(ctx));
        return Err(format!("Mac kulaklığı başlatılamadı ({st})"));
    }
    info!("audio: Windows sound -> Mac output {dev} at {rate} Hz");
    Ok(PlayOut { dev, proc_id: pid, ctx })
}

/// Adds Windows' sound to whatever the output buffer already holds (other
/// clients are mixed by the HAL; our buffer starts zeroed).
unsafe extern "C" fn play_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    _input: *const AudioBufferList,
    _it: *const c_void,
    out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let c = &mut *(client as *mut PlayCtx);
    let bufs = AudioBufferList::bufs(out);
    let Some(b0) = bufs.first() else { return 0 };
    let frames = b0.bytes as usize / 4 / b0.channels.max(1) as usize;
    // Windows' and the Mac's audio clocks differ slightly: play a touch
    // faster or slower so the buffer stays at its target instead of
    // running dry (gaps) or overflowing (dropped audio).
    {
        let (fill, target) = c.sh.win.lock().unwrap().fill();
        c.rs.set_speed(Resampler::drift_speed(fill, target));
    }
    while c.pending.len() < frames * 2 {
        c.sh.win.lock().unwrap().pull(&mut c.tmp16);
        c.tmpf.clear();
        c.tmpf.extend(c.tmp16.iter().map(|&s| i16_to_f32(s)));
        c.rs.process(&c.tmpf, &mut c.pending);
    }
    PLAY_CALLS.fetch_add(1, Ordering::Relaxed);
    let pk = c.pending[..frames * 2].iter().fold(0f32, |m, v| m.max(v.abs()));
    PLAY_PEAK.fetch_max((pk * 1000.0) as u32, Ordering::Relaxed);
    match bufs {
        [b] => {
            let ch = b.channels.max(1) as usize;
            let s = std::slice::from_raw_parts_mut(b.data as *mut f32, b.bytes as usize / 4);
            for (i, f) in s.chunks_exact_mut(ch).enumerate().take(frames) {
                let (l, r) = (c.pending[i * 2], c.pending[i * 2 + 1]);
                if ch == 1 {
                    f[0] += (l + r) * 0.5;
                } else {
                    f[0] += l;
                    f[1] += r;
                }
            }
        }
        _ => {
            // Non-interleaved: first buffer left, second right.
            for (k, b) in bufs.iter().enumerate().take(2) {
                let s = std::slice::from_raw_parts_mut(b.data as *mut f32, b.bytes as usize / 4);
                for (i, v) in s.iter_mut().enumerate().take(frames) {
                    *v += c.pending[i * 2 + k.min(1)];
                }
            }
        }
    }
    c.pending.drain(..frames * 2);
    0
}

unsafe extern "C" fn mic_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    _input: *const AudioBufferList,
    _it: *const c_void,
    out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let c = &mut *(client as *mut MicCtx);
    let bufs = AudioBufferList::bufs(out);
    let Some(b0) = bufs.first() else { return 0 };
    let frames = b0.bytes as usize / 4 / b0.channels.max(1) as usize;
    while c.pending.len() < frames {
        c.sh.mic.lock().unwrap().pull(&mut c.tmp16);
        c.tmpf.clear();
        c.tmpf.extend(c.tmp16.iter().map(|&s| i16_to_f32(s)));
        c.rs.process(&c.tmpf, &mut c.pending);
    }
    for b in bufs {
        let ch = b.channels.max(1) as usize;
        let s = std::slice::from_raw_parts_mut(b.data as *mut f32, b.bytes as usize / 4);
        for (i, f) in s.chunks_exact_mut(ch).enumerate().take(frames) {
            f.fill(c.pending[i]);
        }
    }
    c.pending.drain(..frames);
    0
}

// ---------------------------------------------------------- sound test --
//
// For the panel: the Mac's input/output devices (choose the default), the
// live level of the default input (what apps really get, e.g. from
// "Glide Mikrofon"), record 3 s and play it back, and a test sound.
// Runs only while the panel's sound test is open (renewed every 2 s).

fn transport(d: AudioObjectID) -> &'static str {
    let t = unsafe { get_u32(d, b"tran") }.unwrap_or(0);
    match &t.to_be_bytes() {
        b"bltn" => "builtin",
        b"virt" => "virtual",
        b"usb " => "usb",
        b"blue" | b"blea" => "bluetooth",
        b"ccwd" | b"ccwl" => "continuity",
        b"airp" => "airplay",
        b"hdmi" | b"dprt" => "display",
        b"grup" => "aggregate",
        _ => "other",
    }
}

unsafe fn has_streams(d: AudioObjectID, scope: u32) -> bool {
    let a = addr(b"slay", scope);
    let mut n = 0u32;
    AudioObjectGetPropertyDataSize(d, &a, 0, std::ptr::null(), &mut n) == 0 && n > 8
}

static DEV_CACHE: Mutex<(Option<std::time::Instant>, serde_json::Value)> = Mutex::new((None, serde_json::Value::Null));
static DEV_BUSY: AtomicBool = AtomicBool::new(false);

/// Device list for the panel without touching Core Audio on the main
/// thread: the cached list, refreshed in the background every 2 s.
pub fn devices_cached(done: fn()) -> serde_json::Value {
    let (t, v) = DEV_CACHE.lock().unwrap().clone();
    if t.map_or(true, |t| t.elapsed() > Duration::from_secs(2)) && !DEV_BUSY.swap(true, Ordering::AcqRel) {
        std::thread::spawn(move || {
            let changed = {
                let v = devices_json();
                let mut c = DEV_CACHE.lock().unwrap();
                let changed = c.1 != v;
                *c = (Some(std::time::Instant::now()), v);
                changed
            };
            DEV_BUSY.store(false, Ordering::Release);
            if changed {
                done();
            }
        });
    }
    v
}

/// { inputs: [{id, name, kind, default}], outputs: [...] }
pub fn devices_json() -> serde_json::Value {
    unsafe {
        let din = get_u32(SYSTEM, b"dIn ").unwrap_or(0);
        let dout = get_u32(SYSTEM, b"dOut").unwrap_or(0);
        let mut ins = Vec::new();
        let mut outs = Vec::new();
        for d in devices() {
            let name = get_string(d, b"lnam").unwrap_or_default();
            let kind = transport(d);
            if kind == "aggregate" || name.is_empty() {
                continue;
            }
            if has_streams(d, SCOPE_IN) {
                ins.push(serde_json::json!({ "id": d, "name": name, "kind": kind, "default": d == din }));
            }
            if has_streams(d, SCOPE_OUT) {
                outs.push(serde_json::json!({ "id": d, "name": name, "kind": kind, "default": d == dout }));
            }
        }
        serde_json::json!({ "inputs": ins, "outputs": outs })
    }
}

pub fn set_default_device(id: u32, input: bool) {
    unsafe {
        let a = addr(if input { b"dIn " } else { b"dOut" }, GLOBAL);
        let st = AudioObjectSetPropertyData(SYSTEM, &a, 0, std::ptr::null(), 4, &id as *const _ as _);
        info!("audio: default {} -> {id} ({st})", if input { "input" } else { "output" });
    }
    DEV_CACHE.lock().unwrap().0 = None;
    // A choice made by hand wins over our automatic one.
    if input {
        *PREV_INPUT.lock().unwrap() = None;
    }
    if METER.lock().unwrap().is_some() {
        meter_stop();
        meter_start();
    }
}

struct MeterCtx;
/// Test recording: (samples, wanted).  The IO thread only try_locks.
static REC: Mutex<(Vec<f32>, usize)> = Mutex::new((Vec::new(), 0));

struct Meter {
    dev: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut MeterCtx,
    rate: f64,
}
unsafe impl Send for Meter {}

static METER: Mutex<Option<Meter>> = Mutex::new(None);
static METER_LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static METER_RENEWED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static METER_TICK: AtomicBool = AtomicBool::new(false);
static METER_ERR: Mutex<Option<String>> = Mutex::new(None);
/// 0 idle, 1 recording, 2 playing
static REC_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

unsafe extern "C" fn meter_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    input: *const AudioBufferList,
    _it: *const c_void,
    _out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let _ = client;
    let bufs = AudioBufferList::bufs(input);
    let Some(b) = bufs.first() else { return 0 };
    let ch = b.channels.max(1) as usize;
    let s = std::slice::from_raw_parts(b.data as *const f32, b.bytes as usize / 4);
    let mut pk = 0f32;
    let mut rec = REC.try_lock().ok();
    for f in s.chunks_exact(ch) {
        pk = pk.max(f[0].abs());
        if let Some(r) = rec.as_mut() {
            if r.0.len() < r.1 {
                r.0.push(f[0]);
            }
        }
    }
    METER_LEVEL.fetch_max(((pk * 100.0) as u32).min(100), Ordering::Relaxed);
    if MON_ON.load(Ordering::Relaxed) {
        if let Ok(mut r) = RING.try_lock() {
            r.extend(s.chunks_exact(ch).map(|f| f[0]));
            // keep at most ~100 ms queued (latency over completeness)
            let cap = (METER_RATE.load(Ordering::Relaxed) as usize / 10).max(480);
            if r.len() > cap {
                let drop = r.len() - cap / 2;
                r.drain(..drop);
            }
        }
    }
    0
}

// ---- "Hear myself": input -> small ring -> default output -------------

static MON_ON: AtomicBool = AtomicBool::new(false);
static METER_RATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(48_000);
static RING: Mutex<std::collections::VecDeque<f32>> = Mutex::new(std::collections::VecDeque::new());

struct MonCtx {
    pos: f64,
    out_rate: f64,
}

struct Monitor {
    dev: AudioObjectID,
    proc_id: IOProcID,
    ctx: *mut MonCtx,
}
unsafe impl Send for Monitor {}

static MONITOR: Mutex<Option<Monitor>> = Mutex::new(None);

unsafe extern "C" fn monitor_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    _input: *const AudioBufferList,
    _it: *const c_void,
    out: *mut AudioBufferList,
    _ot: *const c_void,
    client: *mut c_void,
) -> OSStatus {
    let ctx = &mut *(client as *mut MonCtx);
    let bufs = AudioBufferList::bufs(out);
    let Some(first) = bufs.first() else { return 0 };
    let ch0 = first.channels.max(1) as usize;
    let frames = first.bytes as usize / 4 / ch0;
    let step = METER_RATE.load(Ordering::Relaxed) as f64 / ctx.out_rate;
    let mut ring = RING.try_lock().ok();
    for i in 0..frames {
        let v = match ring.as_mut() {
            Some(r) if r.len() >= 2 => {
                let a = r[0];
                let b = r[1];
                let v = a + (b - a) * ctx.pos as f32;
                ctx.pos += step;
                while ctx.pos >= 1.0 && r.len() >= 2 {
                    r.pop_front();
                    ctx.pos -= 1.0;
                }
                v
            }
            _ => 0.0,
        };
        for b in bufs {
            let ch = b.channels.max(1) as usize;
            let d = std::slice::from_raw_parts_mut(b.data as *mut f32, b.bytes as usize / 4);
            if let Some(f) = d.get_mut(i * ch..i * ch + ch) {
                f.fill(v);
            }
        }
    }
    0
}

fn monitor_set(on: bool) {
    let mut g = MONITOR.lock().unwrap();
    if on == g.is_some() {
        return;
    }
    if let Some(m) = g.take() {
        MON_ON.store(false, Ordering::Relaxed);
        unsafe {
            AudioDeviceStop(m.dev, m.proc_id);
            AudioDeviceDestroyIOProcID(m.dev, m.proc_id);
            drop(Box::from_raw(m.ctx));
        }
        RING.lock().unwrap().clear();
        info!("sound test: hear myself off");
        return;
    }
    unsafe {
        let dev = get_u32(SYSTEM, b"dOut").unwrap_or(0);
        if dev == 0 {
            *METER_ERR.lock().unwrap() = Some("no output device".into());
            return;
        }
        let out_rate = get_f64(dev, b"nsrt").unwrap_or(48_000.0);
        let ctx = Box::into_raw(Box::new(MonCtx { pos: 0.0, out_rate }));
        let mut pid: IOProcID = std::ptr::null_mut();
        let mut st = AudioDeviceCreateIOProcID(dev, monitor_proc, ctx as _, &mut pid);
        if st == 0 {
            RING.lock().unwrap().clear();
            MON_ON.store(true, Ordering::Relaxed);
            st = AudioDeviceStart(dev, pid);
        }
        if st != 0 {
            MON_ON.store(false, Ordering::Relaxed);
            if !pid.is_null() {
                AudioDeviceDestroyIOProcID(dev, pid);
            }
            drop(Box::from_raw(ctx));
            *METER_ERR.lock().unwrap() = Some(format!("output ({st})"));
            return;
        }
        info!("sound test: hear myself on (output {dev} at {out_rate} Hz)");
        *g = Some(Monitor { dev, proc_id: pid, ctx });
    }
}

fn meter_start() {
    unsafe {
        let dev = get_u32(SYSTEM, b"dIn ").unwrap_or(0);
        if dev == 0 {
            *METER_ERR.lock().unwrap() = Some("no input device".into());
            return;
        }
        let rate = get_f64(dev, b"nsrt").unwrap_or(48_000.0);
        let ctx = Box::into_raw(Box::new(MeterCtx));
        let mut pid: IOProcID = std::ptr::null_mut();
        let mut st = AudioDeviceCreateIOProcID(dev, meter_proc, ctx as _, &mut pid);
        if st == 0 {
            st = AudioDeviceStart(dev, pid);
        }
        if st != 0 {
            if !pid.is_null() {
                AudioDeviceDestroyIOProcID(dev, pid);
            }
            drop(Box::from_raw(ctx));
            warn!("sound test: input start failed ({st})");
            *METER_ERR.lock().unwrap() = Some(format!("input ({st})"));
            return;
        }
        *METER_ERR.lock().unwrap() = None;
        METER_RATE.store(rate as u32, Ordering::Relaxed);
        info!("sound test: metering input {dev} at {rate} Hz");
        *METER.lock().unwrap() = Some(Meter { dev, proc_id: pid, ctx, rate });
    }
}

fn meter_stop() {
    if let Some(m) = METER.lock().unwrap().take() {
        unsafe {
            AudioDeviceStop(m.dev, m.proc_id);
            AudioDeviceDestroyIOProcID(m.dev, m.proc_id);
            drop(Box::from_raw(m.ctx));
        }
    }
    METER_LEVEL.store(0, Ordering::Relaxed);
}

/// Start or renew the sound test; `tick` refreshes the panel meters.
pub fn test_renew(tick: fn(), monitor: bool) {
    static STARTING: Mutex<()> = Mutex::new(());
    *METER_RENEWED.lock().unwrap() = Some(std::time::Instant::now());
    {
        let _g = STARTING.lock().unwrap();
        if METER.lock().unwrap().is_none() {
            meter_start();
        }
    }
    monitor_set(monitor && METER.lock().unwrap().is_some());
    if !METER_TICK.swap(true, Ordering::AcqRel) {
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(120));
                let alive = METER_RENEWED.lock().unwrap().map_or(false, |t| t.elapsed() < Duration::from_secs(5));
                if !alive {
                    break;
                }
                tick();
            }
            monitor_set(false);
            if REC_STATE.load(Ordering::Relaxed) == 0 {
                meter_stop();
            }
            METER_TICK.store(false, Ordering::Release);
        });
    }
}

pub fn test_stop() {
    *METER_RENEWED.lock().unwrap() = None;
}

pub fn test_level_json() -> serde_json::Value {
    serde_json::json!({
        "input": METER_LEVEL.swap(0, Ordering::Relaxed),
        "recv": mic_level(),
        "error": METER_ERR.lock().unwrap().clone(),
        "rec": REC_STATE.load(Ordering::Relaxed),
        "apps": crate::micbridge::delivered_peak(),
        "bridge": crate::micbridge::connected(),
    })
}

/// Record 3 s from the default input, then play it back on the default output.
pub fn record_and_play() {
    if REC_STATE.swap(1, Ordering::AcqRel) != 0 {
        return;
    }
    std::thread::spawn(|| {
        if METER.lock().unwrap().is_none() {
            meter_start();
        }
        let rate = {
            let g = METER.lock().unwrap();
            let Some(m) = g.as_ref() else {
                REC_STATE.store(0, Ordering::Release);
                return;
            };
            let n = m.rate as usize * 3;
            *REC.lock().unwrap() = (Vec::with_capacity(n), n);
            m.rate
        };
        std::thread::sleep(Duration::from_millis(3100));
        let samples = std::mem::take(&mut *REC.lock().unwrap()).0;
        REC_STATE.store(2, Ordering::Release);
        let path = std::env::temp_dir().join("glide-mic-test.wav");
        if write_wav(&path, &samples, rate as u32).is_ok() {
            info!("sound test: recorded {} samples, playing back", samples.len());
            let _ = std::process::Command::new("afplay").arg(&path).status();
        }
        REC_STATE.store(0, Ordering::Release);
    });
}

fn write_wav(path: &std::path::Path, s: &[f32], rate: u32) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    let data = (s.len() * 2) as u32;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for v in s {
        b.extend_from_slice(&f32_to_i16(*v).to_le_bytes());
    }
    std::fs::write(path, b)
}

/// A short system sound on the default output (through the headset when
/// the Mac's sound goes there).
pub fn test_tone() {
    std::thread::spawn(|| {
        let _ = std::process::Command::new("afplay").arg("/System/Library/Sounds/Glass.aiff").status();
    });
}

/// "ok", "missing" or "outdated" (installed copy differs from the bundled one).
pub fn mic_driver_state() -> &'static str {
    if !mic_driver_installed() {
        return "missing";
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let bundled = exe.parent().and_then(|p| p.parent()).map(|c| c.join("Resources/glideMic.driver/Contents/Info.plist"));
    let installed = std::path::Path::new(MIC_DRIVER_PATH).join("Contents/Info.plist");
    match (bundled.and_then(|p| std::fs::read(p).ok()), std::fs::read(installed).ok()) {
        (Some(a), Some(b)) if a != b => "outdated",
        _ => "ok",
    }
}

// ---- Diagnostics: read our virtual microphone like an app would ---------

static PROBE_PEAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static PROBE_CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "C" fn probe_proc(
    _dev: AudioObjectID,
    _now: *const c_void,
    input: *const AudioBufferList,
    _it: *const c_void,
    _out: *mut AudioBufferList,
    _ot: *const c_void,
    _client: *mut c_void,
) -> OSStatus {
    PROBE_CALLS.fetch_add(1, Ordering::Relaxed);
    for b in AudioBufferList::bufs(input) {
        let s = std::slice::from_raw_parts(b.data as *const f32, b.bytes as usize / 4);
        let pk = s.iter().fold(0f32, |m, v| m.max(v.abs()));
        PROBE_PEAK.fetch_max(((pk * 100.0) as u32).min(100), Ordering::Relaxed);
    }
    0
}

/// Record from our virtual microphone for `ms` and report what came out.
pub fn probe_our_mic(ms: u64) -> String {
    unsafe {
        let Some(dev) = our_mic() else { return "probe: virtual microphone not found".into() };
        let name = get_string(dev, b"lnam").unwrap_or_default();
        PROBE_PEAK.store(0, Ordering::Relaxed);
        PROBE_CALLS.store(0, Ordering::Relaxed);
        let mut pid: IOProcID = std::ptr::null_mut();
        let mut st = AudioDeviceCreateIOProcID(dev, probe_proc, std::ptr::null_mut(), &mut pid);
        if st == 0 {
            st = AudioDeviceStart(dev, pid);
        }
        if st != 0 {
            if !pid.is_null() {
                AudioDeviceDestroyIOProcID(dev, pid);
            }
            return format!("probe: cannot record from {name:?} ({st})");
        }
        std::thread::sleep(Duration::from_millis(ms / 2));
        let mid = crate::micbridge::state_json();
        std::thread::sleep(Duration::from_millis(ms / 2));
        AudioDeviceStop(dev, pid);
        AudioDeviceDestroyIOProcID(dev, pid);
        format!(
            "probe: recorded {ms} ms from {name:?}: callbacks {} peak {} (0..100); driver while recording: {mid}",
            PROBE_CALLS.load(Ordering::Relaxed),
            PROBE_PEAK.load(Ordering::Relaxed)
        )
    }
}
