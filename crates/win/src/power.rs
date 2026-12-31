//! Turning the monitors off together (config `[power]`).
//!
//! A monitor wired to both computers stays on while either of them sends a
//! picture.  When the person is away, both computers turn their displays off:
//! Windows by itself (its own timeout, or `minutes` here) and the Mac when
//! told (`HostMsg::Power`).  Input on either side wakes both.
//!
//! Cost: one GetLastInputInfo every 2 s; nothing on the input path except a
//! relaxed atomic store per forwarded event.

use crate::shared::Shared;
use glide_core::info;
use glide_core::proto::HostMsg;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

/// Last input forwarded to the Mac, ms since `epoch`.
static FORWARDED: AtomicU64 = AtomicU64::new(0);
/// Last local use of the Mac (trackpad/keyboard there), ms since `epoch`.
static MAC_USED: AtomicU64 = AtomicU64::new(0);
static ASLEEP: AtomicBool = AtomicBool::new(false);

/// Glide itself turned the displays off on both computers.
pub fn asleep() -> bool {
    ASLEEP.load(Ordering::Relaxed)
}

pub fn touch() {
    FORWARDED.store(epoch().elapsed().as_millis() as u64, Ordering::Relaxed);
}

/// The Mac reported local use (it woke up by itself, or is being used).
pub fn mac_active(shared: &Arc<Shared>) {
    MAC_USED.store(epoch().elapsed().as_millis() as u64, Ordering::Relaxed);
    if ASLEEP.swap(false, Ordering::Relaxed) {
        info!("power: Mac used, waking Windows displays");
        wake_windows();
        shared.send(HostMsg::Power { on: true, idle_secs: 0 });
        shared.event(crate::shared::Event::DisplaysWoke { by: glide_core::layout::Computer::Mac });
    }
}

/// The Mac is in use (its own trackpad/keyboard): it stays on, and the
/// idle clock restarts.  Windows' displays are left as they are.
pub fn mac_busy() {
    MAC_USED.store(epoch().elapsed().as_millis() as u64, Ordering::Relaxed);
    ASLEEP.store(false, Ordering::Relaxed);
}

pub fn windows_idle_ms() -> u64 {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let tick = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
    if unsafe { GetLastInputInfo(&mut li) } == 0 {
        return 0;
    }
    tick.wrapping_sub(li.dwTime) as u64
}

/// Since Windows' mouse/keyboard was last used on the Mac.
pub fn forwarded_idle_ms() -> u64 {
    (epoch().elapsed().as_millis() as u64).saturating_sub(FORWARDED.load(Ordering::Relaxed))
}

fn idle_ms() -> u64 {
    let now = epoch().elapsed().as_millis() as u64;
    let fwd = now.saturating_sub(FORWARDED.load(Ordering::Relaxed));
    let mac = now.saturating_sub(MAC_USED.load(Ordering::Relaxed));
    windows_idle_ms().min(fwd).min(mac)
}

/// The "turn off the display after" value of the active Windows power plan
/// (plugged in), in seconds; 0 = never.
fn windows_timeout_secs() -> u32 {
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::Power::{PowerGetActiveScheme, PowerReadACValueIndex};
    const VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
    const OFF: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
    unsafe {
        let mut scheme: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(std::ptr::null_mut(), &mut scheme) != 0 || scheme.is_null() {
            return 0;
        }
        let mut v = 0u32;
        let r = PowerReadACValueIndex(std::ptr::null_mut(), scheme, &VIDEO, &OFF, &mut v);
        windows_sys::Win32::Foundation::LocalFree(scheme as _);
        if r == 0 {
            v
        } else {
            0
        }
    }
}

fn sleep_windows() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, HWND_BROADCAST, SC_MONITORPOWER, WM_SYSCOMMAND};
    unsafe {
        PostMessageW(HWND_BROADCAST, WM_SYSCOMMAND, SC_MONITORPOWER as usize, 2);
    }
}

/// Wake Windows' displays: a zero-length mouse move counts as input.
fn wake_windows() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT};
    let i = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 } } };
    unsafe {
        SendInput(1, &i, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn run(shared: Arc<Shared>) {
    epoch();
    let mut ask_mac_at: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let p = shared.cfg.read().unwrap().power.clone();
        let secs = match p.mode.as_str() {
            "windows" => windows_timeout_secs(),
            "custom" => p.minutes.max(1) * 60,
            _ => 0,
        };
        if secs == 0 {
            ASLEEP.store(false, Ordering::Relaxed);
            continue;
        }
        let idle = idle_ms();
        let asleep = ASLEEP.load(Ordering::Relaxed);
        // In use through Glide (typing/moving on the Mac) or on the Mac
        // itself: Windows sees no input of its own and would blank its
        // displays by its own timeout; the monitors then jump to the Mac.
        // Keep them on while the person is busy elsewhere.
        if !asleep && idle < secs as u64 * 1000 && windows_idle_ms() > idle + 2000 {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_DISPLAY_REQUIRED};
            unsafe {
                SetThreadExecutionState(ES_DISPLAY_REQUIRED);
            }
        }
        if let Some(t) = ask_mac_at {
            // The Mac had 2 s to say it is in use (mac_busy resets the idle
            // clock).  Still idle: Windows' displays go off too.
            ask_mac_at = None;
            if idle >= secs as u64 * 1000 && t.elapsed() >= Duration::from_millis(1500) {
                info!("power: Mac idle too, Windows displays off");
                ASLEEP.store(true, Ordering::Relaxed);
                sleep_windows();
            } else {
                info!("power: Mac in use, Windows displays stay on");
            }
            continue;
        }
        if !asleep && idle >= secs as u64 * 1000 {
            info!("power: idle {} s, displays off on both computers", idle / 1000);
            let sent = shared.send(HostMsg::Power { on: false, idle_secs: secs.min(120) });
            if p.mode == "custom" && sent {
                // Ask first: blanking Windows while the Mac is in use made
                // its monitors jump to the Mac unseen by Glide.
                ask_mac_at = Some(Instant::now());
                continue;
            }
            ASLEEP.store(true, Ordering::Relaxed);
            if p.mode == "custom" {
                sleep_windows();
            }
        } else if asleep && idle < 3000 {
            ASLEEP.store(false, Ordering::Relaxed);
            if crate::hub::mac_needed(&shared) {
                info!("power: input, displays on (Mac too: a monitor shows it)");
                shared.send(HostMsg::Power { on: true, idle_secs: 0 });
            } else {
                info!("power: input, Windows displays on (no monitor needs the Mac)");
            }
            shared.event(crate::shared::Event::DisplaysWoke { by: glide_core::layout::Computer::Win });
        }
    }
}

// ------------------------------------------------- Mac sleep / wake -----

/// Keep the Mac out of idle system sleep while the displays-off-together
/// feature is on: the Mac's displays still go dark with Windows', and the
/// Windows mouse wakes them.  A Mac in real sleep drops the connection and
/// can only be woken over the network (best effort, see `wake_mac`).
pub fn keep_awake(_shared: &Arc<Shared>) -> bool {
    // Always while connected: a Mac in real sleep cannot be woken from here
    // (MacBooks on Wi-Fi ignore Wake-on-LAN); its displays still go dark.
    true
}

pub fn send_keep_awake(shared: &Arc<Shared>) {
    if shared.connected() {
        shared.send(HostMsg::KeepAwake { on: keep_awake(shared) });
    }
}

fn hw_file(shared: &Arc<Shared>) -> std::path::PathBuf {
    shared.dir.join("mac-hw.txt")
}

/// Remember the Mac's network hardware address (from the ARP table) for
/// Wake-on-LAN.  Runs once per connection on its own thread.
pub fn learn_mac_hw(shared: &Arc<Shared>, peer: &str) {
    let ip = peer.rsplit_once(':').map(|(h, _)| h).unwrap_or(peer).trim_matches(|c| c == '[' || c == ']').to_string();
    let sh = shared.clone();
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        let Ok(o) = std::process::Command::new("arp").args(["-a", &ip]).creation_flags(0x0800_0000).output() else { return };
        let text = String::from_utf8_lossy(&o.stdout);
        let hw = text
            .split_whitespace()
            .find(|w| w.len() == 17 && w.split(|c| c == '-' || c == ':').count() == 6 && w.split(|c| c == '-' || c == ':').all(|b| b.len() == 2 && u8::from_str_radix(b, 16).is_ok()));
        if let Some(hw) = hw {
            let line = format!("{} {}", hw.replace('-', ":").to_lowercase(), ip);
            if std::fs::read_to_string(hw_file(&sh)).ok().as_deref().map(str::trim) != Some(line.as_str()) {
                info!("power: Mac network address {line}");
                let _ = std::fs::write(hw_file(&sh), &line);
            }
        }
    });
}

/// Send Wake-on-LAN packets to the Mac (best effort: a sleeping MacBook on
/// Wi-Fi often ignores them; "Wake for network access" must be on).
pub fn wake_mac(shared: &Arc<Shared>) -> bool {
    let Ok(s) = std::fs::read_to_string(hw_file(shared)) else {
        info!("power: Mac network address unknown, cannot wake it");
        return false;
    };
    let mut it = s.split_whitespace();
    let (Some(hw), ip) = (it.next(), it.next().map(str::to_string)) else { return false };
    let bytes: Vec<u8> = hw.split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    if bytes.len() != 6 {
        return false;
    }
    let mut pkt = vec![0xFFu8; 6];
    for _ in 0..16 {
        pkt.extend_from_slice(&bytes);
    }
    std::thread::spawn(move || {
        let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return };
        let _ = sock.set_broadcast(true);
        let mut targets = vec!["255.255.255.255:9".to_string()];
        if let Some(ip) = ip {
            if let Some((a, _)) = ip.rsplit_once('.') {
                targets.push(format!("{a}.255:9"));
            }
            targets.push(format!("{ip}:9"));
        }
        for _ in 0..3 {
            for t in &targets {
                let _ = sock.send_to(&pkt, t.as_str());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    info!("power: Wake-on-LAN sent to the Mac ({hw})");
    true
}
