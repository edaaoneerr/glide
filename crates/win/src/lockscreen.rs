//! Glide on Windows' lock and sign-in screens.
//!
//! Those screens live on a separate desktop ("Winlogon") that a normal
//! program can neither read input from nor draw on.  Three parts:
//!
//! * service (`--lock-service`, LocalSystem, session 0): only watches the
//!   session.  While it is locked or nobody is signed in, it keeps one
//!   helper running there.  It opens no network port and reads no files.
//! * helper (`--lock-helper`, on the Winlogon desktop, privileges removed):
//!   runs Glide's normal input thread there.
//!     - Glide running in the locked session: *relay*.  Glide keeps the
//!       connection to the Mac, the sound and the settings; the helper only
//!       hands it the mouse/keyboard messages through a local pipe that
//!       nobody but SYSTEM can open.
//!     - nobody signed in: *alone*.  The helper is a small Glide host by
//!       itself (no sound, no clipboard, no panel, no external programs).
//! * installer (`--lock-install`, one administrator prompt): the service's
//!   program is a copy in Program Files, which only administrators can
//!   change.  (Running the per-user copy as SYSTEM would let any program of
//!   the user become SYSTEM.)
//!
//! Keys typed for Windows (the password) are never sent anywhere: only what
//! is typed while the Mac has control leaves the input thread.

use crate::shared::*;
use glide_core::config::Config;
use glide_core::layout::{Computer, OsDisplay, World};
use glide_core::proto::{self, AgentMsg, HostMsg};
use glide_core::{info, warn};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::RemoteDesktop::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::StationsAndDesktops::*;
use windows_sys::Win32::System::Threading::*;

/// Bumped when the pipe messages change: an older installed service is then
/// not used until it is installed again.
const PROTO: u32 = 1;
/// Bumped when the lock screen itself behaves better: the installed copy does
/// not update with Glide, so the panel then offers to update it.
/// 2: every monitor shows the Mac -> control goes there without signing in.
const REV: u32 = 2;
const SERVICE: &str = "GlideLockScreen";
const RULE: &str = "Glide (lock screen)";

static HELPER: AtomicBool = AtomicBool::new(false);

/// Is this the process on the lock screen?
pub fn is_helper() -> bool {
    HELPER.load(Ordering::Relaxed)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// Command line entry points.  True = handled, the process should exit.
pub fn main(args: &[String]) -> bool {
    match (args.first().map(|s| s.as_str()), args.get(1), args.get(2)) {
        (Some("--lock-service"), Some(user), _) => service_main(user),
        (Some("--lock-helper"), Some(user), Some(stop)) => helper_main(Path::new(user), stop),
        (Some("--lock-install"), Some(user), _) => finish("install", install(Path::new(user))),
        (Some("--lock-uninstall"), ..) => finish("uninstall", uninstall()),
        _ => return false,
    }
    true
}

fn finish(what: &str, r: Result<(), String>) {
    if let Err(e) = r {
        eprintln!("lock screen {what}: {e}");
        if let Some(d) = install_dir() {
            let _ = std::fs::write(d.join("install-error.txt"), format!("{what}: {e}"));
        }
        std::process::exit(1);
    }
}

// ----------------------------------------------------------- pipe messages --

/// Helper -> Glide.
#[derive(Serialize, Deserialize)]
enum Up {
    Hello { proto: u32 },
    Host(HostMsg),
    Control { mac: bool },
    Hotkey(u32),
}

/// Glide -> helper.
#[derive(Serialize, Deserialize)]
enum Down {
    /// Monitors, hotkeys and input options (no key, no switch commands).
    Config { toml: String },
    World { win: Vec<OsDisplay>, mac: Vec<OsDisplay>, sources: Vec<Option<bool>>, connected: bool },
    Refresh,
    GoRemote { x: f64, y: f64 },
    GoLocal { point: Option<(i32, i32)> },
    FromMac(AgentMsg),
}

fn write_frame<T: Serialize>(f: &mut File, m: &T) -> std::io::Result<()> {
    let b = proto::encode(m);
    let mut v = Vec::with_capacity(b.len() + 4);
    v.extend_from_slice(&(b.len() as u32).to_le_bytes());
    v.extend_from_slice(&b);
    f.write_all(&v)
}

fn read_frame<T: for<'a> Deserialize<'a>>(f: &mut File) -> Result<T, String> {
    let mut n = [0u8; 4];
    f.read_exact(&mut n).map_err(|e| e.to_string())?;
    let n = u32::from_le_bytes(n) as usize;
    if n > 1024 * 1024 {
        return Err("frame too large".into());
    }
    let mut b = vec![0u8; n];
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    proto::decode(&b)
}

fn pipe_name(session: u32, dir: &str) -> String {
    format!(r"\\.\pipe\glide-lock-{session}-{dir}")
}

fn my_session() -> u32 {
    let mut s = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut s) };
    s
}

// ------------------------------------------------- Glide's side of the relay --

static RELAYING: AtomicBool = AtomicBool::new(false);
static RELAY: Mutex<Option<mpsc::Sender<Down>>> = Mutex::new(None);

/// Called for every command to the input thread: while the helper has the
/// devices it goes there instead (None = done).
pub fn relay(sh: &Shared, c: InputCmd) -> Option<InputCmd> {
    if !RELAYING.load(Ordering::Acquire) {
        return Some(c);
    }
    let g = RELAY.lock().unwrap();
    let Some(tx) = g.as_ref() else { return Some(c) };
    let d = match c {
        InputCmd::GoRemote { x, y } => Down::GoRemote { x, y },
        InputCmd::GoLocal { point } => Down::GoLocal { point },
        InputCmd::Refresh => Down::Refresh,
        InputCmd::FromMac(m) => Down::FromMac(m),
        c => return Some(c),
    };
    if !matches!(d, Down::FromMac(_)) {
        push_world(sh, tx);
    }
    let _ = tx.send(d);
    None
}

fn push_world(sh: &Shared, tx: &mpsc::Sender<Down>) {
    let mut c = sh.cfg.read().unwrap().clone();
    c.network.key.clear();
    for m in &mut c.monitors {
        m.switches.clear();
        m.read = None;
    }
    if let Ok(toml) = toml::to_string(&c) {
        let _ = tx.send(Down::Config { toml });
    }
    let w = sh.world.lock().unwrap();
    let _ = tx.send(Down::World {
        win: w.displays[Computer::Win.idx()].clone(),
        mac: w.displays[Computer::Mac.idx()].clone(),
        sources: w.sources.iter().map(|s| s.map(|c| c == Computer::Mac)).collect(),
        connected: sh.connected(),
    });
}

/// Create one end of the relay.  Only SYSTEM may open it.
fn create_pipe(name: &str, inbound: bool) -> Result<File, String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND};
    use windows_sys::Win32::System::Pipes::*;
    unsafe {
        let mut sd = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(wide("D:P(A;;GA;;;SY)").as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
            return Err(last_error("security descriptor"));
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let h = CreateNamedPipeW(
            wide(name).as_ptr(),
            if inbound { PIPE_ACCESS_INBOUND } else { PIPE_ACCESS_OUTBOUND } | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 * 1024,
            64 * 1024,
            0,
            &sa,
        );
        let e = last_error("CreateNamedPipe");
        LocalFree(sd as _);
        if h == INVALID_HANDLE_VALUE {
            return Err(e);
        }
        Ok(File::from_raw_handle(h as _))
    }
}

fn wait_client(f: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    unsafe {
        windows_sys::Win32::System::Pipes::ConnectNamedPipe(f.as_raw_handle() as _, null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED
    }
}

/// Started once by Glide: waits (blocked, no CPU) for the lock-screen helper.
pub fn serve(sh: Arc<Shared>) {
    let _ = std::thread::Builder::new().name("lock-relay".into()).spawn(move || {
        let s = my_session();
        while !sh.quitting.load(Ordering::Relaxed) {
            let (up, down) = match (create_pipe(&pipe_name(s, "up"), true), create_pipe(&pipe_name(s, "down"), false)) {
                (Ok(u), Ok(d)) => (u, d),
                (Err(e), _) | (_, Err(e)) => {
                    warn!("lock screen: {e}");
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            };
            if wait_client(&up) && wait_client(&down) {
                serve_one(&sh, up, down);
            }
        }
    });
}

fn serve_one(sh: &Arc<Shared>, mut up: File, mut down: File) {
    match read_frame::<Up>(&mut up) {
        Ok(Up::Hello { proto: PROTO }) => {}
        Ok(Up::Hello { proto }) => {
            warn!("lock screen: helper speaks version {proto}, not {PROTO}: install it again");
            return;
        }
        _ => return,
    }
    info!("lock screen: the helper has the mouse and keyboard");
    let (tx, rx) = mpsc::channel::<Down>();
    // Our own input thread first lets go, then the helper takes over.
    sh.input_here(InputCmd::Suspend);
    push_world(sh, &tx);
    let _ = tx.send(Down::Refresh);
    if sh.control() == Computer::Mac && sh.connected() {
        let (x, y) = mac_point(sh);
        let _ = tx.send(Down::GoRemote { x, y });
    }
    *RELAY.lock().unwrap() = Some(tx);
    RELAYING.store(true, Ordering::Release);
    let writer = std::thread::spawn(move || {
        while let Ok(d) = rx.recv() {
            if write_frame(&mut down, &d).is_err() {
                return;
            }
        }
    });
    let why = loop {
        match read_frame::<Up>(&mut up) {
            Ok(Up::Host(m)) => {
                sh.send(m);
            }
            Ok(Up::Control { mac }) => {
                let c = if mac { Computer::Mac } else { Computer::Win };
                sh.set_control(c);
                sh.event(Event::ControlChanged(c));
            }
            Ok(Up::Hotkey(i)) => sh.event(Event::Hotkey(i as usize)),
            Ok(Up::Hello { .. }) => {}
            Err(e) => break e,
        }
    };
    RELAYING.store(false, Ordering::Release);
    *RELAY.lock().unwrap() = None;
    let _ = writer.join();
    info!("lock screen: mouse and keyboard back in this session ({why})");
    copy_helper_log(sh);
    crate::input::restore_system_cursor();
    let mac = (sh.control() == Computer::Mac && sh.connected()).then(|| mac_point(sh));
    if mac.is_none() {
        sh.set_control(Computer::Win);
    }
    sh.input_here(InputCmd::Resume { mac });
}

fn mac_point(sh: &Shared) -> (f64, f64) {
    sh.mac_cursor.lock().unwrap().as_ref().map(|c| (c.1, c.2)).unwrap_or((100.0, 100.0))
}

/// The helper logs next to its program; keep a copy with Glide's own logs.
fn copy_helper_log(sh: &Shared) {
    if let Some(d) = install_dir() {
        let _ = std::fs::copy(d.join("log.txt"), sh.dir.join("log-lock.txt"));
    }
}

/// Folder with the newer state.toml: Glide's own, or the helper's when
/// monitors were switched before anybody signed in.
pub fn newest_state(user: &Path) -> PathBuf {
    let t = |d: &Path| std::fs::metadata(d.join("state.toml")).and_then(|m| m.modified()).ok();
    match install_dir() {
        Some(d) if t(&d).is_some() && t(&d) > t(user) => d,
        _ => user.to_path_buf(),
    }
}

// -------------------------------------------------------------- the helper --

/// Name of the desktop that receives the keyboard right now.
fn input_desktop() -> Option<String> {
    unsafe {
        let d = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if d.is_null() {
            return None;
        }
        let mut buf = [0u16; 64];
        let mut n = 0u32;
        let ok = GetUserObjectInformationW(d as _, UOI_NAME, buf.as_mut_ptr() as _, (buf.len() * 2) as u32, &mut n);
        CloseDesktop(d);
        (ok != 0).then(|| {
            let e = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..e])
        })
    }
}

fn on_lock_desktop() -> bool {
    input_desktop().is_some_and(|d| d.eq_ignore_ascii_case("Winlogon"))
}

fn helper_main(user: &Path, stop: &str) {
    HELPER.store(true, Ordering::Relaxed);
    let Some(dir) = install_dir() else { return };
    glide_core::logger::init(dir.clone());
    let stop = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(stop).as_ptr()) };
    if stop.is_null() {
        warn!("helper: {}", last_error("stop event"));
        return;
    }
    let stopped = |ms: u32| unsafe { WaitForSingleObject(stop, ms) } != WAIT_TIMEOUT;
    info!("helper: Glide {} in session {}, input desktop {:?}", glide_core::VERSION, my_session(), input_desktop());
    // The lock picture is shown on the normal desktop first, where Glide
    // itself still works: wait for the password screen.
    while !on_lock_desktop() {
        if stopped(100) {
            return;
        }
    }
    let r = match open_relay() {
        Some((up, down)) => run_relay(up, down, &stopped),
        None => run_alone(user, dir, &stopped),
    };
    info!("helper: done ({})", r.err().unwrap_or_else(|| "ok".into()));
}

fn open_relay() -> Option<(File, File)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    let s = my_session();
    let open = |dir: &str, write: bool| {
        std::fs::OpenOptions::new()
            .read(!write)
            .write(write)
            // The other end may learn who we are, never act as us.
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(pipe_name(s, dir))
            .ok()
    };
    // Right after a previous helper left, Glide needs a moment for new pipes.
    for _ in 0..10 {
        if let Some(up) = open("up", true) {
            for _ in 0..10 {
                if let Some(down) = open("down", false) {
                    return Some((up, down));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    None
}

fn start_input(sh: &Arc<Shared>) -> std::thread::JoinHandle<()> {
    let s = sh.clone();
    let h = std::thread::Builder::new().name("input".into()).spawn(move || crate::input::run(s)).unwrap();
    let t = Instant::now();
    while sh.input_hwnd.load(Ordering::Acquire) == 0 && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }
    h
}

/// Glide runs in this session: be its hands on the lock screen.
fn run_relay(mut up: File, mut down: File, stopped: &dyn Fn(u32) -> bool) -> Result<(), String> {
    write_frame(&mut up, &Up::Hello { proto: PROTO }).map_err(|e| e.to_string())?;
    let Down::Config { toml } = read_frame(&mut down)? else { return Err("unexpected first message".into()) };
    let cfg: Config = toml::from_str(&toml).map_err(|_| "bad config")?;
    let (bindings, _) = cfg.bindings();
    let world = World::new(cfg.monitors());
    let (ev_tx, ev_rx) = mpsc::channel::<Event>();
    let dir = install_dir().ok_or("no folder")?;
    let sh = Arc::new(Shared::new(cfg, bindings, world, dir.join("config.toml"), dir, ev_tx));
    info!("helper: relaying for the signed-in Glide");

    // One writer for everything that goes up, in order.
    let (out_tx, out_rx) = mpsc::channel::<Up>();
    let broken = Arc::new(AtomicBool::new(false));
    let b = broken.clone();
    std::thread::spawn(move || {
        while let Ok(m) = out_rx.recv() {
            if write_frame(&mut up, &m).is_err() {
                b.store(true, Ordering::Relaxed);
                return;
            }
        }
    });
    let (host_tx, host_rx) = mpsc::channel::<HostMsg>();
    let o = out_tx.clone();
    std::thread::spawn(move || {
        while let Ok(m) = host_rx.recv() {
            if o.send(Up::Host(m)).is_err() {
                return;
            }
        }
    });
    let o = out_tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = ev_rx.recv() {
            let m = match e {
                Event::Hotkey(i) => Up::Hotkey(i as u32),
                Event::ControlChanged(c) => Up::Control { mac: c == Computer::Mac },
                _ => continue,
            };
            if o.send(m).is_err() {
                return;
            }
        }
    });

    let input = start_input(&sh);
    let s = sh.clone();
    let b = broken.clone();
    let mut last = toml;
    std::thread::spawn(move || loop {
        match read_frame::<Down>(&mut down) {
            Ok(Down::Config { toml }) => {
                if toml != last {
                    if let Ok(c) = toml::from_str::<Config>(&toml) {
                        *s.bindings.write().unwrap() = c.bindings().0;
                        let mut nw = World::new(c.monitors());
                        std::mem::swap(&mut nw.displays, &mut s.world.lock().unwrap().displays);
                        *s.world.lock().unwrap() = nw;
                        *s.cfg.write().unwrap() = c;
                    }
                    last = toml;
                }
            }
            Ok(Down::World { win, mac, sources, connected }) => {
                let mut w = s.world.lock().unwrap();
                w.displays = [win, mac];
                for (a, b) in w.sources.iter_mut().zip(sources) {
                    *a = b.map(|m| if m { Computer::Mac } else { Computer::Win });
                }
                w.mac_connected = connected;
                drop(w);
                *s.out.lock().unwrap() = connected.then(|| host_tx.clone());
            }
            Ok(Down::Refresh) => s.input(InputCmd::Refresh),
            Ok(Down::GoRemote { x, y }) => s.input(InputCmd::GoRemote { x, y }),
            Ok(Down::GoLocal { point }) => s.input(InputCmd::GoLocal { point }),
            Ok(Down::FromMac(m)) => s.input(InputCmd::FromMac(m)),
            Err(_) => {
                b.store(true, Ordering::Relaxed);
                return;
            }
        }
    });

    while !stopped(100) && on_lock_desktop() && !broken.load(Ordering::Relaxed) {}
    let st = &sh.stats;
    info!(
        "helper: raw mouse events {}, moves sent {}, keys sent {}",
        st.raw_events.load(Ordering::Relaxed),
        st.moves_sent.load(Ordering::Relaxed),
        st.keys_sent.load(Ordering::Relaxed)
    );
    // Silently: Glide in the session carries on from here.
    sh.input(InputCmd::Suspend);
    sh.input(InputCmd::Quit);
    let _ = input.join();
    std::thread::sleep(Duration::from_millis(50)); // let the last messages out
    Ok(())
}

/// Nobody is signed in (or Glide is not running there): talk to the Mac
/// directly.  Reads the user's settings, writes only next to the program.
fn run_alone(user: &Path, dir: PathBuf, stopped: &dyn Fn(u32) -> bool) -> Result<(), String> {
    // No details in the log: it is readable by everyone.
    let cfg = Config::load(&user.join("config.toml")).map_err(|_| "the user's config.toml cannot be read")?;
    let (bindings, _) = cfg.bindings();
    let mut world = World::new(cfg.monitors());
    crate::load_state(&newest_state(user), &mut world);
    let (tx, rx) = mpsc::channel();
    let sh = Arc::new(Shared::new(cfg, bindings, world, dir.join("config.toml"), dir.clone(), tx));
    for f in ["mac-hw.txt", "mac-last.txt"] {
        if let Ok(b) = std::fs::read(user.join(f)) {
            if b.len() < 128 {
                let _ = std::fs::write(dir.join(f), b);
            }
        }
    }
    info!("helper: nobody signed in, connecting to the Mac directly");
    let input = start_input(&sh);
    let s = sh.clone();
    let _ = std::thread::Builder::new().name("hub".into()).spawn(move || crate::hub::run(s, rx));
    let s = sh.clone();
    let _ = std::thread::Builder::new().name("net".into()).spawn(move || crate::net_host::run(s));
    let shape = || crate::displays::enumerate().iter().map(|d| (d.os.key.clone(), d.os.rect.x as i64, d.os.rect.y as i64)).collect::<Vec<_>>();
    let mut seen = shape();
    let mut t = Instant::now();
    while !stopped(100) && on_lock_desktop() {
        // No tray window here to be told about display changes.
        if t.elapsed() > Duration::from_secs(2) {
            t = Instant::now();
            let now = shape();
            if now != seen {
                seen = now;
                sh.event(Event::DisplaysChanged { explicit: true });
            }
        }
    }
    sh.quitting.store(true, Ordering::Relaxed);
    sh.input(InputCmd::Quit); // tells the Mac if it had control
    let _ = input.join();
    std::thread::sleep(Duration::from_millis(100));
    crate::net_host::drop_connection(&sh, "signing in");
    Ok(())
}

// ------------------------------------------------------------- the service --

static USER_DIR: OnceLock<String> = OnceLock::new();
static STATUS: AtomicIsize = AtomicIsize::new(0);
static WAKE: Mutex<Option<mpsc::Sender<bool>>> = Mutex::new(None);

fn service_main(user: &str) {
    let _ = USER_DIR.set(user.to_string());
    let mut name = wide(SERVICE);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_proc) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
}

fn set_service_state(state: u32) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE } else { 0 },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 3000,
    };
    unsafe { SetServiceStatus(STATUS.load(Ordering::Acquire) as _, &st) };
}

/// `true` = stop, `false` = the session changed (locked, unlocked, ...).
unsafe extern "system" fn service_ctrl(code: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    let quit = matches!(code, SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN);
    if quit || code == SERVICE_CONTROL_SESSIONCHANGE {
        if let Some(tx) = WAKE.lock().unwrap().as_ref() {
            let _ = tx.send(quit);
        }
    }
    0
}

unsafe extern "system" fn service_proc(_: u32, _: *mut *mut u16) {
    let (tx, rx) = mpsc::channel();
    *WAKE.lock().unwrap() = Some(tx);
    let h = RegisterServiceCtrlHandlerExW(wide(SERVICE).as_ptr(), Some(service_ctrl), null());
    if h.is_null() {
        return;
    }
    STATUS.store(h as isize, Ordering::Release);
    set_service_state(SERVICE_RUNNING);
    let mut child: Option<Child> = None;
    loop {
        let want = wanted_session();
        if let Some(c) = &child {
            if want != Some(c.session) || !c.alive() {
                child = None; // Drop stops it
            }
        }
        if let (Some(s), None) = (want, &child) {
            child = Child::spawn(s).ok();
        }
        // While a helper should run, look after it; else sleep until the
        // session changes.
        let wait = if want.is_some() { Duration::from_secs(1) } else { Duration::from_secs(3600) };
        if let Ok(true) = rx.recv_timeout(wait) {
            break;
        }
    }
    drop(child);
    set_service_state(SERVICE_STOPPED);
}

/// The session at the screen, if it is locked or nobody is signed in.
fn wanted_session() -> Option<u32> {
    unsafe {
        let s = WTSGetActiveConsoleSessionId();
        if s == u32::MAX {
            return None;
        }
        let mut p: *mut u16 = null_mut();
        let mut n = 0u32;
        if WTSQuerySessionInformationW(null_mut(), s, WTSSessionInfoEx, &mut p, &mut n) == 0 || p.is_null() {
            return None;
        }
        let i = &*(p as *const WTSINFOEXW);
        let l = &i.Data.WTSInfoExLevel1;
        let nobody = l.UserName[0] == 0;
        // SessionFlags: 0 = locked, 1 = unlocked.
        let locked = i.Level == 1 && l.SessionFlags == 0;
        WTSFreeMemory(p as _);
        (nobody || locked).then_some(s)
    }
}

struct Child {
    session: u32,
    process: HANDLE,
    stop: HANDLE,
}

impl Child {
    fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }

    fn spawn(session: u32) -> Result<Child, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let user = USER_DIR.get().ok_or("no folder")?;
        unsafe {
            let ev = format!(r"Global\glide-lock-stop-{}-{}", GetCurrentProcessId(), N.fetch_add(1, Ordering::Relaxed));
            let stop = CreateEventW(null(), 1, 0, wide(&ev).as_ptr());
            if stop.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
                if !stop.is_null() {
                    CloseHandle(stop);
                }
                return Err("stop event".into());
            }
            let r = (|| {
                let mut own = null_mut();
                if OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID, &mut own) == 0 {
                    return Err(last_error("OpenProcessToken"));
                }
                // Same account (only SYSTEM may use the lock screen's desktop)
                // but without its privileges.
                let mut token = null_mut();
                let ok = CreateRestrictedToken(own, DISABLE_MAX_PRIVILEGE, 0, null(), 0, null(), 0, null(), &mut token);
                CloseHandle(own);
                if ok == 0 {
                    return Err(last_error("CreateRestrictedToken"));
                }
                if SetTokenInformation(token, TokenSessionId, &session as *const _ as _, 4) == 0 {
                    let e = last_error("session");
                    CloseHandle(token);
                    return Err(e);
                }
                let mut desktop = wide(r"winsta0\Winlogon");
                let mut si: STARTUPINFOW = std::mem::zeroed();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                si.lpDesktop = desktop.as_mut_ptr();
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let mut cmd = wide(&format!("\"{}\" --lock-helper \"{user}\" \"{ev}\"", exe.display()));
                let ok = CreateProcessAsUserW(token, wide(&exe.to_string_lossy()).as_ptr(), cmd.as_mut_ptr(), null(), null(), 0, CREATE_NO_WINDOW, null(), null(), &si, &mut pi);
                let e = last_error("CreateProcessAsUser");
                CloseHandle(token);
                if ok == 0 {
                    return Err(e);
                }
                CloseHandle(pi.hThread);
                Ok(pi.hProcess)
            })();
            match r {
                Ok(process) => Ok(Child { session, process, stop }),
                Err(e) => {
                    CloseHandle(stop);
                    if let Some(d) = install_dir() {
                        let _ = std::fs::write(d.join("service-error.txt"), &e);
                    }
                    Err(e)
                }
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            SetEvent(self.stop);
            if WaitForSingleObject(self.process, 2000) == WAIT_TIMEOUT {
                TerminateProcess(self.process, 1);
            }
            CloseHandle(self.process);
            CloseHandle(self.stop);
        }
    }
}

// ------------------------------------------------------------ installation --

/// C:\Program Files\Glide (asked from Windows, not from the environment).
pub fn install_dir() -> Option<PathBuf> {
    use windows_sys::Win32::UI::Shell::{SHGetSpecialFolderPathW, CSIDL_PROGRAM_FILES};
    let mut buf = [0u16; 260];
    unsafe {
        if SHGetSpecialFolderPathW(null_mut(), buf.as_mut_ptr(), CSIDL_PROGRAM_FILES as i32, 0) == 0 {
            return None;
        }
    }
    let n = buf.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])).join("Glide"))
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn open_service(access: u32, manager: u32) -> Option<(Sc, Sc)> {
    unsafe {
        let m = OpenSCManagerW(null(), null(), manager);
        if m.is_null() {
            return None;
        }
        let m = Sc(m);
        let s = OpenServiceW(m.0, wide(SERVICE).as_ptr(), access);
        (!s.is_null()).then(|| (Sc(s), m))
    }
}

/// "off", "on", or "old" (installed by a Glide with other pipe messages, or
/// before the lock screen last changed).
pub fn state() -> &'static str {
    if open_service(SERVICE_QUERY_STATUS, SC_MANAGER_CONNECT).is_none() {
        return "off";
    }
    let num = |f: &str| {
        let s = install_dir().and_then(|d| std::fs::read_to_string(d.join(f)).ok())?;
        s.trim().parse::<u32>().ok()
    };
    if num("proto.txt") == Some(PROTO) && num("rev.txt").is_some_and(|r| r >= REV) {
        "on"
    } else {
        "old"
    }
}

fn remove_service() {
    if let Some((s, _m)) = open_service(SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE_ACCESS, SC_MANAGER_CONNECT) {
        unsafe {
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            ControlService(s.0, SERVICE_CONTROL_STOP, &mut st);
            for _ in 0..50 {
                if QueryServiceStatus(s.0, &mut st) == 0 || st.dwCurrentState == SERVICE_STOPPED {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            DeleteService(s.0);
        }
    }
}

const DELETE_ACCESS: u32 = 0x0001_0000;

fn netsh(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    let mut sys = [0u16; 260];
    let n = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(sys.as_mut_ptr(), 260) } as usize;
    let exe = PathBuf::from(String::from_utf16_lossy(&sys[..n])).join("netsh.exe");
    std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).status().is_ok_and(|s| s.success())
}

/// Runs elevated.
fn install(user: &Path) -> Result<(), String> {
    let dir = install_dir().ok_or("Program Files not found")?;
    let user = user.to_string_lossy().trim_end_matches('\\').to_string();
    if user.contains('"') {
        return Err("bad folder name".into());
    }
    remove_service();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = std::fs::remove_file(dir.join("install-error.txt"));
    let exe = dir.join("glide-lock.exe");
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut last = String::new();
    for _ in 0..30 {
        match std::fs::copy(&me, &exe) {
            Ok(_) => {
                last.clear();
                break;
            }
            Err(e) => last = e.to_string(), // the old helper is still exiting
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !last.is_empty() {
        return Err(format!("copy: {last}"));
    }
    crate::install::unblock(&exe);
    let port = Config::load(&Path::new(&user).join("config.toml"))
        .ok()
        .and_then(|c| c.network.listen.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()))
        .unwrap_or(glide_core::DEFAULT_PORT);
    netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={RULE}")]);
    // Before signing in the Mac connects to the helper: local network only.
    if !netsh(&[
        "advfirewall", "firewall", "add", "rule", &format!("name={RULE}"), "dir=in", "action=allow", "protocol=TCP",
        &format!("localport={port}"), &format!("program={}", exe.display()), "remoteip=localsubnet", "profile=any",
    ]) {
        return Err("firewall rule".into());
    }
    unsafe {
        let m = OpenSCManagerW(null(), null(), SC_MANAGER_CREATE_SERVICE | SC_MANAGER_CONNECT);
        if m.is_null() {
            return Err(last_error("OpenSCManager"));
        }
        let m = Sc(m);
        let cmd = format!("\"{}\" --lock-service \"{user}\"", exe.display());
        let s = CreateServiceW(
            m.0,
            wide(SERVICE).as_ptr(),
            wide("Glide lock screen").as_ptr(),
            SERVICE_START | SERVICE_CHANGE_CONFIG,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            wide(&cmd).as_ptr(),
            null(),
            null_mut(),
            null(),
            null(), // LocalSystem
            null(),
        );
        if s.is_null() {
            return Err(last_error("CreateService"));
        }
        let s = Sc(s);
        let text = wide("Lets Glide's mouse and keyboard sharing work on the lock and sign-in screens.");
        let d = SERVICE_DESCRIPTIONW { lpDescription: text.as_ptr() as *mut u16 };
        ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DESCRIPTION, &d as *const _ as _);
        std::fs::write(dir.join("proto.txt"), PROTO.to_string()).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("rev.txt"), REV.to_string()).map_err(|e| e.to_string())?;
        if StartServiceW(s.0, 0, null()) == 0 {
            return Err(last_error("StartService"));
        }
    }
    Ok(())
}

/// Runs elevated.
fn uninstall() -> Result<(), String> {
    remove_service();
    netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={RULE}")]);
    if let Some(d) = install_dir() {
        for _ in 0..20 {
            if !d.join("glide-lock.exe").exists() || std::fs::remove_file(d.join("glide-lock.exe")).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        for f in ["proto.txt", "rev.txt", "state.toml", "mac-hw.txt", "log.txt", "log.1.txt", "cursor-hidden", "install-error.txt", "service-error.txt"] {
            let _ = std::fs::remove_file(d.join(f));
        }
        let _ = std::fs::remove_dir(d); // only if nothing else is in it
    }
    Ok(())
}

/// Panel switch: asks Windows for administrator rights once.
pub fn request(sh: &Arc<Shared>, on: bool) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let Ok(exe) = std::env::current_exe() else { return };
    let args = if on { format!("--lock-install \"{}\"", sh.dir.display()) } else { "--lock-uninstall".to_string() };
    let sh = sh.clone();
    std::thread::spawn(move || {
        let r = unsafe {
            ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide(&exe.to_string_lossy()).as_ptr(), wide(&args).as_ptr(), null(), 0)
        };
        if r as isize <= 32 {
            info!("lock screen: administrator prompt declined");
            return;
        }
        let want = if on { "on" } else { "off" };
        let t = Instant::now();
        while state() != want && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(300));
        }
        info!("lock screen: support is {}", state());
        if state() != want {
            let e = install_dir().and_then(|d| std::fs::read_to_string(d.join("install-error.txt")).ok()).unwrap_or_default();
            warn!("lock screen: {e}");
            let tr = crate::tray::turkish(&sh);
            sh.set_error(Some(glide_core::prefs::pick(tr, "Lock screen support could not be installed", "Kilit ekranı desteği kurulamadı").into()));
        }
        sh.tray_refresh();
    });
}
