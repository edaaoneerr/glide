//! Switching a monitor to a Mac that is not connected.
//!
//! A monitor sent to a Mac without a picture goes black and the cursor has
//! nowhere to be.  So nothing is switched until the Mac is really there: the
//! wish is kept, the Mac is woken, and once it is connected and its displays
//! are lit the switch happens.  If it does not come, everything stays on
//! Windows and the reason is shown.
//!
//! The reason comes from the Mac itself: it says goodbye before it sleeps,
//! shuts down or quits Glide (`mac_bye`).  No goodbye = it dropped out.  The
//! last state is kept in a file, so it is still known after Windows restarts.

use crate::shared::*;
use glide_core::config::Action;
use glide_core::info;
use glide_core::layout::{Computer, ControlSpec, SourceOp};
use glide_core::prefs::pick;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gone {
    Sleep,
    /// Shut down, restarting or logged out.
    Off,
    /// Glide was quit on the Mac.
    Quit,
    /// The connection ended without a goodbye.
    Lost,
    /// Windows (or Glide here) was restarted while the Mac was connected.
    Unknown,
}

impl Gone {
    pub fn code(self) -> &'static str {
        match self {
            Gone::Sleep => "sleep",
            Gone::Off => "off",
            Gone::Quit => "quit",
            Gone::Lost => "lost",
            Gone::Unknown => "unknown",
        }
    }
    fn parse(s: &str) -> Gone {
        match s.trim() {
            "sleep" => Gone::Sleep,
            "off" => Gone::Off,
            "quit" => Gone::Quit,
            "lost" => Gone::Lost,
            _ => Gone::Unknown,
        }
    }
    /// How long to wait for the Mac.  None: it cannot come by itself.
    fn patience(self) -> Option<Duration> {
        match self {
            Gone::Sleep => Some(Duration::from_secs(30)),
            Gone::Lost | Gone::Unknown => Some(Duration::from_secs(12)),
            Gone::Off | Gone::Quit => None,
        }
    }
}

struct Wait {
    label: String,
    sources: Vec<(usize, SourceOp)>,
    control: ControlSpec,
    since: Instant,
    nudged: Instant,
    /// Connected at / displays reported lit at.
    connected: Option<Instant>,
    lit: Option<Instant>,
}

static WAIT: Mutex<Option<Wait>> = Mutex::new(None);
/// Why the Mac is gone; None while connected.
static GONE: Mutex<Option<Gone>> = Mutex::new(None);
/// Goodbye received on the current connection.
static BYE: Mutex<Option<Gone>> = Mutex::new(None);
/// Monitors this app just switched to the Mac (undone if it vanishes now).
static JUST_SENT: Mutex<Option<(Instant, Vec<usize>)>> = Mutex::new(None);

static SLEPT: Mutex<Option<Instant>> = Mutex::new(None);

fn file(sh: &Shared) -> std::path::PathBuf {
    sh.dir.join("mac-last.txt")
}

fn save(sh: &Shared, s: &str) {
    let _ = std::fs::write(file(sh), s);
}

/// Glide started: what was the Mac doing last?
pub fn start(sh: &Shared) {
    let g = std::fs::read_to_string(file(sh)).map(|s| Gone::parse(&s)).unwrap_or(Gone::Unknown);
    info!("mac: last known state {}", g.code());
    *GONE.lock().unwrap() = Some(g);
}

/// Does the computer behind the last connection no longer answer at all?
/// (Glide being closed there does not count: then the Mac is still on.)
/// Asked only while a monitor is believed to show a Mac that is not connected.
pub fn silent(sh: &Shared) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, ICMP_ECHO_REPLY};
    let Ok(s) = std::fs::read_to_string(sh.dir.join("mac-hw.txt")) else { return true };
    let Some(ip) = s.split_whitespace().nth(1).and_then(|i| i.parse::<std::net::Ipv4Addr>().ok()) else { return true };
    let mut buf = [0u64; 32];
    let data = [0u8; 8];
    unsafe {
        let h = IcmpCreateFile();
        if h as isize == -1 {
            return true;
        }
        let mut answered = false;
        for _ in 0..2 {
            let n = IcmpSendEcho(
                h,
                u32::from_ne_bytes(ip.octets()),
                data.as_ptr() as _,
                data.len() as u16,
                std::ptr::null(),
                buf.as_mut_ptr() as _,
                std::mem::size_of_val(&buf) as u32,
                400,
            );
            if n > 0 && (*(buf.as_ptr() as *const ICMP_ECHO_REPLY)).Status == 0 {
                answered = true;
                break;
            }
        }
        IcmpCloseHandle(h);
        info!("mac: {ip} {}", if answered { "still answers, its monitors stay" } else { "does not answer" });
        !answered
    }
}

/// For the panel: why the Mac is not here ("" while connected).
pub fn why() -> &'static str {
    GONE.lock().unwrap().map(Gone::code).unwrap_or("")
}

/// Windows slept: the connection that ends now ended because of us.
pub fn windows_slept() {
    *SLEPT.lock().unwrap() = Some(Instant::now());
}

pub fn bye(sh: &Shared, why: &str) {
    let g = Gone::parse(why);
    info!("mac: says goodbye ({})", g.code());
    *BYE.lock().unwrap() = Some(g);
    save(sh, g.code());
}

pub fn connected(sh: &Arc<Shared>) {
    *GONE.lock().unwrap() = None;
    *BYE.lock().unwrap() = None;
    save(sh, "up");
    if let Some(w) = WAIT.lock().unwrap().as_mut() {
        info!("mac: here after {} ms, waiting for its picture", w.since.elapsed().as_millis());
        w.connected = Some(Instant::now());
        w.lit = None;
        sh.send(glide_core::proto::HostMsg::Power { on: true, idle_secs: 0 });
    }
}

/// The connection ended.  Returns the monitors to take back at once: they
/// were sent to the Mac just before it turned out to be gone.
pub fn disconnected(sh: &Shared) -> Vec<usize> {
    let g = BYE.lock().unwrap().take().unwrap_or(if SLEPT.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
        Gone::Unknown
    } else {
        Gone::Lost
    });
    *GONE.lock().unwrap() = Some(g);
    save(sh, g.code());
    if let Some(w) = WAIT.lock().unwrap().as_mut() {
        w.connected = None;
        w.lit = None;
    }
    match JUST_SENT.lock().unwrap().take() {
        Some((t, v)) if t.elapsed() < Duration::from_secs(6) => v,
        _ => Vec::new(),
    }
}

pub fn sent_to_mac(v: Vec<usize>) {
    if !v.is_empty() {
        *JUST_SENT.lock().unwrap() = Some((Instant::now(), v));
    }
}

/// Names of the monitors that wait (so nothing else moves them meanwhile).
pub fn lit(sh: &Shared) -> Vec<String> {
    let mut g = WAIT.lock().unwrap();
    let Some(w) = g.as_mut() else { return Vec::new() };
    w.lit = Some(Instant::now());
    let world = sh.world.lock().unwrap();
    w.sources.iter().filter_map(|(i, _)| world.monitors.get(*i).map(|m| m.name.clone())).collect()
}

fn nudge(sh: &Arc<Shared>) {
    // A little longer than the time to the next nudge: Bluetooth goes away
    // by itself once nobody waits any more.
    crate::blewake::ask(sh, 4);
    crate::power::wake_mac(sh);
}

/// Called before every action.  Returns the part that can be done now.
pub fn hold_back(sh: &Arc<Shared>, a: &Action) -> Option<Action> {
    let mut now = a.clone();
    // A newer wish for a monitor replaces the one still waiting.
    if !a.sources.is_empty() {
        let mut g = WAIT.lock().unwrap();
        if let Some(w) = g.as_mut() {
            w.sources.retain(|(i, _)| !a.sources.iter().any(|(j, op)| i == j && *op != SourceOp::Keep));
            if w.sources.is_empty() {
                *g = None;
            }
        }
    }
    if sh.connected() {
        return Some(now);
    }
    let to_mac: Vec<usize> = {
        let mut w = sh.world.lock().unwrap().clone();
        w.apply_sources(&a.sources).into_iter().filter(|(_, c)| *c == Computer::Mac).map(|(i, _)| i).collect()
    };
    if to_mac.is_empty() && a.control != ControlSpec::Mac {
        return Some(now);
    }
    now.sources.retain(|(i, _)| !to_mac.contains(i));
    if now.control == ControlSpec::Mac {
        now.control = ControlSpec::Win;
    }
    let g = GONE.lock().unwrap().unwrap_or(Gone::Lost);
    let tr = crate::tray::turkish(sh);
    if g.patience().is_none() {
        info!("action {}: the Mac is not reachable ({}), nothing switched", a.label, g.code());
        give_up(sh, g);
    } else {
        info!("action {}: the Mac is not connected ({}), waking it; monitors {to_mac:?} wait", a.label, g.code());
        *WAIT.lock().unwrap() = Some(Wait {
            label: a.label.clone(),
            sources: to_mac.into_iter().map(|i| (i, SourceOp::Set(Computer::Mac))).collect(),
            control: a.control,
            since: Instant::now(),
            nudged: Instant::now(),
            connected: None,
            lit: None,
        });
        nudge(sh);
        let text = if g == Gone::Sleep {
            pick(tr, "Waking the Mac…", "Mac uyandırılıyor…")
        } else {
            pick(tr, "Trying to reach the Mac…", "Mac'e ulaşılmaya çalışılıyor…")
        };
        sh.set_error(Some(text.into()));
        // The panel shows it; with a shortcut nobody would see it there.
        if !crate::panel::is_open() {
            crate::tray::notify(sh, text.into());
        }
    }
    (!now.sources.is_empty()).then_some(now)
}

fn give_up(sh: &Arc<Shared>, g: Gone) {
    let tr = crate::tray::turkish(sh);
    let why = match g {
        Gone::Sleep => pick(tr, "The Mac is asleep and did not wake up", "Mac uyuyor ve uyandırılamadı"),
        Gone::Off => pick(tr, "The Mac is off, or nobody has signed in yet", "Mac kapalı ya da henüz oturum açılmadı"),
        Gone::Quit => pick(tr, "Glide is closed on the Mac", "Mac'te Glide kapalı"),
        Gone::Lost => pick(tr, "The connection to the Mac dropped suddenly", "Mac'le bağlantı aniden koptu"),
        Gone::Unknown => pick(tr, "The Mac cannot be reached", "Mac'e ulaşılamıyor"),
    };
    let text = format!("{why}. {}", pick(tr, "The monitor stayed on Windows.", "Monitör Windows'ta kaldı."));
    sh.set_error(Some(text.clone()));
    crate::tray::notify(sh, text);
}

/// Hub tick.  Returns the action to run now that the Mac is ready.
pub fn tick(sh: &Arc<Shared>) -> Option<Action> {
    let mut g = WAIT.lock().unwrap();
    let w = g.as_mut()?;
    if let Some(c) = w.connected {
        // Its displays are lit; a moment for the picture to reach the
        // monitor's input.  An old Mac build may never report: go anyway.
        let ready = w.lit.is_some_and(|t| t.elapsed() >= Duration::from_millis(1200)) || c.elapsed() >= Duration::from_secs(8);
        if !ready {
            return None;
        }
        let w = g.take()?;
        info!("mac: ready after {} ms, switching", w.since.elapsed().as_millis());
        sh.set_error(None);
        return Some(Action {
            label: format!("{} (Mac woke)", w.label),
            sources: w.sources,
            control: w.control,
            audio_output: SourceOp::Keep,
            audio_mic: SourceOp::Keep,
        });
    }
    let gone = GONE.lock().unwrap().unwrap_or(Gone::Lost);
    if w.since.elapsed() >= gone.patience().unwrap_or_default() {
        info!("mac: did not come within {} s ({}), nothing switched", w.since.elapsed().as_secs(), gone.code());
        *g = None;
        drop(g);
        give_up(sh, gone);
        return None;
    }
    if w.nudged.elapsed() >= Duration::from_secs(2) {
        w.nudged = Instant::now();
        nudge(sh);
    }
    None
}
