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
use monkvm_core::info;
use monkvm_core::proto::HostMsg;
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
    }
}

/// The Mac is in use (its own trackpad/keyboard): it stays on, and the
/// idle clock restarts.  Windows' displays are left as they are.
pub fn mac_busy() {
    MAC_USED.store(epoch().elapsed().as_millis() as u64, Ordering::Relaxed);
    ASLEEP.store(false, Ordering::Relaxed);
}

fn windows_idle_ms() -> u64 {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let tick = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
    if unsafe { GetLastInputInfo(&mut li) } == 0 {
        return 0;
    }
    tick.wrapping_sub(li.dwTime) as u64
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
        if !asleep && idle >= secs as u64 * 1000 {
            info!("power: idle {} s, displays off on both computers", idle / 1000);
            ASLEEP.store(true, Ordering::Relaxed);
            if p.mode == "custom" {
                sleep_windows();
            }
            shared.send(HostMsg::Power { on: false, idle_secs: secs.min(120) });
        } else if asleep && idle < 3000 {
            info!("power: input, displays on");
            ASLEEP.store(false, Ordering::Relaxed);
            shared.send(HostMsg::Power { on: true, idle_secs: 0 });
        }
    }
}
