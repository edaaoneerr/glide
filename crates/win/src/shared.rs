//! State shared between the Windows threads.
//!
//! Threads:
//! * input  – hooks + raw input + cursor; the latency critical path.  Owns the
//!            local/remote switch.  Never blocks on the network.
//! * hub    – brains: hotkey actions, routing of Mac edge events, heartbeat.
//! * net    – accept loop + one reader thread + one writer thread per peer.
//! * ddc    – monitor input switching (slow I2C, never on the input thread).
//! * tray   – tray icon, menu, clipboard, display/power notifications.

use crate::displays::WinDisplay;
use glide_core::config::{Action, Binding, Config};
use glide_core::layout::{Computer, World};
use glide_core::proto::{AgentMsg, HostMsg};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, RwLock};
use std::time::Instant;

pub enum Event {
    Hotkey(usize),
    Action(Action),
    /// Cursor left Windows by an edge (already handled by the input thread);
    /// the hub only needs to update status.
    ControlChanged(Computer),
    Connected { name: String, peer: String },
    Disconnected { reason: String },
    Agent(AgentMsg),
    /// Display topology / monitor device event.  `explicit` = WM_DISPLAYCHANGE
    /// or monitor device arrival/removal (not generic USB DBT_DEVNODES_CHANGED).
    DisplaysChanged { explicit: bool },
    DetectSources,
    /// Both computers' displays were turned back on by `[power]`, woken by
    /// input on `by` (its picture comes back first).
    DisplaysWoke { by: glide_core::layout::Computer },
    Suspending,
    Resumed,
    /// Windows' own displays turned off (idle timeout) or back on.
    WinDisplays { on: bool },
    ReloadConfig,
    LocalClipboard(String),
    LocalClipboardRich(glide_core::clip::ClipData),
    Quit,
}

/// Commands for the input thread (posted as WM_APP + boxed payload).
pub enum InputCmd {
    /// Hand control to the Mac; cursor appears at this Mac point.
    GoRemote { x: f64, y: f64 },
    /// Take control back; put the Windows cursor here (None = keep / centre).
    GoLocal { point: Option<(i32, i32)> },
    /// Layout/sources/connection changed: recompute clip + edge watching.
    Refresh,
    /// Edge push / input from the Mac's own devices (reverse direction).
    FromMac(AgentMsg),
    Quit,
}

#[derive(Default)]
pub struct Stats {
    pub raw_events: AtomicU64,
    pub moves_sent: AtomicU64,
    pub keys_sent: AtomicU64,
    pub edge_switches: AtomicU64,
    pub last_rtt_us: AtomicU64,
}

pub struct Shared {
    pub cfg_path: PathBuf,
    pub dir: PathBuf,
    pub cfg: RwLock<Config>,
    pub bindings: RwLock<Vec<Binding>>,
    pub world: Mutex<World>,
    pub win_displays: Mutex<Vec<WinDisplay>>,
    /// 0 = Windows, 1 = Mac
    pub control: AtomicU8,
    pub out: Mutex<Option<Sender<HostMsg>>>,
    pub peer: Mutex<Option<String>>,
    pub hub: Mutex<Sender<Event>>,
    pub input_hwnd: AtomicIsize,
    pub tray_hwnd: AtomicIsize,
    pub mac_cursor: Mutex<Option<(String, f64, f64)>>,
    pub last_error: Mutex<Option<String>>,
    pub clipboard_echo: Mutex<Option<String>>,
    /// Problem reported by the Mac audio side (shown in the panel).
    pub audio_note: Mutex<Option<String>>,
    pub stats: Stats,
    pub started: Instant,
    pub quitting: AtomicBool,
}

pub const WM_INPUT_CMD: u32 = 0x8000 + 1; // WM_APP + 1
pub const WM_TRAY_REFRESH: u32 = 0x8000 + 2;

impl Shared {
    pub fn control(&self) -> Computer {
        if self.control.load(Ordering::Acquire) == 1 {
            Computer::Mac
        } else {
            Computer::Win
        }
    }

    pub fn set_control(&self, c: Computer) {
        self.control.store(c as u8, Ordering::Release);
    }

    /// Queue a message for the Mac.  Never blocks; returns false when offline.
    pub fn send(&self, m: HostMsg) -> bool {
        if matches!(m, HostMsg::Move { .. } | HostMsg::Key { .. } | HostMsg::Button { .. } | HostMsg::Wheel { .. }) {
            crate::power::touch();
        }
        match self.out.lock().unwrap().as_ref() {
            Some(tx) => tx.send(m).is_ok(),
            None => false,
        }
    }

    pub fn connected(&self) -> bool {
        self.out.lock().unwrap().is_some()
    }

    pub fn event(&self, e: Event) {
        let _ = self.hub.lock().unwrap().send(e);
    }

    pub fn input(&self, c: InputCmd) {
        post_boxed(self.input_hwnd.load(Ordering::Acquire), WM_INPUT_CMD, c);
    }

    pub fn tray_refresh(&self) {
        let h = self.tray_hwnd.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h as _, WM_TRAY_REFRESH, 0, 0);
            }
        }
    }

    pub fn set_error(&self, e: Option<String>) {
        *self.last_error.lock().unwrap() = e;
        self.tray_refresh();
    }
}

pub fn post_boxed<T>(hwnd: isize, msg: u32, v: T) {
    if hwnd == 0 {
        return;
    }
    let p = Box::into_raw(Box::new(v));
    unsafe {
        if windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, msg, 0, p as isize) == 0 {
            drop(Box::from_raw(p));
        }
    }
}
