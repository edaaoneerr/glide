//! The input thread: the latency critical path on Windows.
//!
//! Local mode (Windows has control):
//! * Only a low-level *keyboard* hook is installed (hotkeys, stuck-key
//!   bookkeeping).  Keyboard events are rare; the hook returns in microseconds.
//! * No mouse hook.  Physical mouse movement goes straight to Windows and is
//!   never re-generated or delayed.
//! * Raw input (asynchronous, cannot delay the cursor or games) is registered
//!   *only* while some monitor shows the Mac, to notice the cursor pushing
//!   against an edge.  When both monitors show Windows there is zero mouse
//!   processing in this app.
//! * The cursor is confined (ClipCursor) to monitors that physically show
//!   Windows, so it never disappears into a desktop shown on no screen.
//!
//! Remote mode (Mac has control):
//! * A low-level mouse hook swallows local mouse events, raw input provides the
//!   precise relative motion (works with 8 kHz mice), coalesced to at most
//!   `max_move_rate_hz` packets/s with a high resolution timer.
//! * The Windows cursor is parked on a monitor that currently shows the Mac,
//!   i.e. physically invisible.
//!
//! Reverse mode (the Mac's OWN mouse/keyboard drive Windows):
//! * Entered when the Mac reports its own cursor pushing an edge toward a
//!   monitor that shows Windows (AgentMsg::LocalEdge).  The Mac then swallows
//!   its local input and forwards it; we inject it with SendInput (absolute
//!   moves: no second acceleration).  Nothing changes for the Windows mouse:
//!   no hook, and touching it ends reverse mode at once.

use crate::shared::*;
use glide_core::hotkey::{Hotkey, Trigger};
use glide_core::keymap;
use glide_core::layout::{Computer, Dir, Rect, Route};
use glide_core::proto::{AgentMsg, HostMsg};
use glide_core::{info, warn};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// dwExtraInfo stamped on everything we inject, so our hooks let it through.
pub const MAGIC: usize = 0x4D4B_564D;

const LLKHF_EXTENDED_: u32 = 0x01;
const LLKHF_INJECTED_: u32 = 0x10;

struct Disp {
    key: String,
    rect: Rect,
    visible: bool,
}

struct State {
    shared: Arc<Shared>,
    hwnd: HWND,
    remote: bool,
    kb_hook: HHOOK,
    mouse_hook: HHOOK,
    raw_on: bool,
    timer: HANDLE,
    timer_armed: bool,
    // layout cache (refreshed on InputCmd::Refresh)
    disps: Vec<Disp>,
    exits: bool,
    clip: Option<RECT>,
    // keyboard bookkeeping
    mod_bits: u8,
    local_down: HashMap<u16, (u32, u32, bool)>, // hid -> (vk, scan, extended)
    remote_down: HashSet<u16>,
    hotkey_swallow: HashSet<u16>,
    bindings: Vec<(Hotkey, usize, bool)>, // hotkey, index, control==Win
    mouse_bindings: bool,
    mouse_swallow: u8, // bit per button swallowed (hotkey)
    // motion
    acc: (f32, f32),
    speed: f32,
    interval: Duration,
    last_send: Instant,
    push: i32,
    edge_threshold: i32,
    block_fullscreen: bool,
    last_abs: Option<(i32, i32)>,
    prev_fg: HWND,
    last_edge_log: Instant,
    // reverse mode (Mac's own devices drive Windows)
    /// The lock-screen helper has the devices (InputCmd::Suspend).
    suspended: bool,
    reverse: bool,
    rev_pos: (f64, f64),
    rev_last_inject: Instant,
    rev_speed: f64,
    rev_buttons: u8,
    rev_keys: HashSet<u16>,
    rev_since: Instant,
    /// Where the Mac's cursor should be and how far it was pushed past the
    /// edge toward Windows (only while the Mac is locked, see `way_back`).
    mac_pos: Option<(f64, f64)>,
    mac_push: f64,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| match s.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None, // re-entrancy (hook during our own call): skip
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Windows pointer speed slider (1..20) -> multiplier, as Windows applies it
/// with "Enhance pointer precision" off.
pub fn windows_pointer_speed() -> f32 {
    const T: [f32; 20] = [
        1.0 / 32.0, 1.0 / 16.0, 1.0 / 8.0, 2.0 / 8.0, 3.0 / 8.0, 4.0 / 8.0, 5.0 / 8.0, 6.0 / 8.0, 7.0 / 8.0, 1.0,
        1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0, 3.25, 3.5,
    ];
    let mut v: i32 = 10;
    unsafe {
        SystemParametersInfoW(SPI_GETMOUSESPEED, 0, &mut v as *mut _ as _, 0);
    }
    T[(v.clamp(1, 20) - 1) as usize]
}

pub fn run(shared: Arc<Shared>) {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let cls = wide("glide_input");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        // 1x1 fully transparent tool window: receives raw input and can take
        // focus while the Mac is controlled (so Windows apps get no keys).
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
            cls.as_ptr(),
            wide("glide").as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        // Highest priority for this thread only: hook callbacks must be quick.
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let mut timer = CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
        if timer.is_null() {
            timer = CreateWaitableTimerExW(null(), null(), 0, TIMER_ALL_ACCESS);
        }
        let cfg = shared.cfg.read().unwrap().clone();
        let speed = if cfg.input.mac_pointer_speed > 0.0 { cfg.input.mac_pointer_speed as f32 } else { windows_pointer_speed() };
        info!("input thread up; Mac pointer speed x{speed}");
        shared.input_hwnd.store(hwnd as isize, Ordering::Release);
        restore_cursor_after_crash(&shared);
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                shared: shared.clone(),
                hwnd,
                remote: false,
                kb_hook: null_mut(),
                mouse_hook: null_mut(),
                raw_on: false,
                timer,
                timer_armed: false,
                disps: Vec::new(),
                exits: false,
                clip: None,
                mod_bits: 0,
                local_down: HashMap::new(),
                remote_down: HashSet::new(),
                hotkey_swallow: HashSet::new(),
                bindings: Vec::new(),
                mouse_bindings: false,
                mouse_swallow: 0,
                acc: (0.0, 0.0),
                speed,
                interval: Duration::from_micros(1_000_000 / cfg.input.max_move_rate_hz.clamp(60, 8000) as u64),
                last_send: Instant::now(),
                push: 0,
                edge_threshold: cfg.input.edge_threshold.max(0),
                block_fullscreen: cfg.input.block_edge_when_fullscreen,
                last_abs: None,
                prev_fg: null_mut(),
                last_edge_log: Instant::now(),
                suspended: false,
                reverse: false,
                rev_pos: (0.0, 0.0),
                rev_last_inject: Instant::now() - Duration::from_secs(1),
                rev_speed: if cfg.input.mac_input_speed > 0.0 { cfg.input.mac_input_speed } else { 1.0 },
                rev_buttons: 0,
                rev_keys: HashSet::new(),
                rev_since: Instant::now(),
                mac_pos: None,
                mac_push: 0.0,
            })
        });
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), hinst, 0);
        if kb.is_null() {
            warn!("keyboard hook failed: {}", GetLastError());
        }
        with(|s| s.kb_hook = kb);
        // Re-apply the clip when the foreground app changes (apps/games may reset it).
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(), Some(fg_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        with(refresh);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            let r = MsgWaitForMultipleObjectsEx(1, &timer, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            if r == WAIT_OBJECT_0 {
                with(|s| {
                    s.timer_armed = false;
                    flush_motion(s, true);
                });
            }
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    with(|s| {
                        if s.remote {
                            go_local(s, None);
                        }
                        ClipCursor(null());
                        blank_cursor(&s.shared, false);
                        UnhookWindowsHookEx(s.kb_hook);
                    });
                    return;
                }
                DispatchMessageW(&msg);
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            on_raw(lp);
            0
        }
        WM_INPUT_CMD => {
            let cmd = *Box::from_raw(lp as *mut InputCmd);
            let suspended = with(|s| s.suspended).unwrap_or(false);
            match cmd {
                InputCmd::Suspend => {
                    with(suspend);
                }
                InputCmd::Resume { mac } => {
                    with(|s| {
                        s.suspended = false;
                        refresh(s);
                        if let Some((x, y)) = mac {
                            go_remote(s, x, y);
                        }
                    });
                }
                InputCmd::Quit => PostQuitMessage(0),
                _ if suspended => {}
                InputCmd::GoRemote { x, y } => {
                    with(|s| go_remote(s, x, y));
                }
                InputCmd::GoLocal { point } => {
                    with(|s| {
                        if s.reverse && !s.shared.connected() {
                            stop_reverse(s, false);
                        }
                        if s.remote {
                            go_local(s, point);
                        } else if let Some((x, y)) = point {
                            refresh(s);
                            SetCursorPos(x, y);
                        } else {
                            refresh(s);
                        }
                    });
                }
                InputCmd::Refresh => {
                    with(refresh);
                }
                InputCmd::FromMac(m) => {
                    with(|s| from_mac(s, m));
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn fg_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    with(|s| {
        if !s.remote && !s.suspended {
            apply_clip(s);
        }
    });
}

// ------------------------------------------------------------ layout cache --

fn refresh(s: &mut State) {
    let shared = s.shared.clone();
    {
        let w = shared.world.lock().unwrap();
        s.disps = w.displays[0]
            .iter()
            .map(|d| Disp { key: d.key.clone(), rect: d.rect, visible: w.display_visible(Computer::Win, d) })
            .collect();
        s.exits = w.has_exits(Computer::Win);
    }
    let rev_sp = shared.cfg.read().unwrap().input.mac_input_speed;
    s.rev_speed = if rev_sp > 0.0 { rev_sp } else { 1.0 };
    let b = shared.bindings.read().unwrap();
    s.bindings = b
        .iter()
        .enumerate()
        .map(|(i, b)| (b.hotkey, i, b.action.control == glide_core::layout::ControlSpec::Win))
        .collect();
    s.mouse_bindings = b.iter().any(|b| matches!(b.hotkey.trigger, Trigger::Mouse(_)));
    drop(b);
    info!(
        "refresh: visible [{}] hidden [{}] exits={} remote={}",
        s.disps.iter().filter(|d| d.visible).map(|d| d.key.as_str()).collect::<Vec<_>>().join(","),
        s.disps.iter().filter(|d| !d.visible).map(|d| d.key.as_str()).collect::<Vec<_>>().join(","),
        s.exits,
        s.remote
    );
    if s.remote {
        // A monitor may just have left Windows (its input switched), and
        // Windows moved the cursor to the edge of another one: park again.
        let park = s.shared.world.lock().unwrap().park_point(Computer::Win);
        park_cursor(s, park);
    }
    if !s.remote {
        apply_clip(s);
        // Escape hatch: if the cursor is now on a hidden display, bring it back.
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        if let Some(q) = correct_hidden(s, p.x, p.y) {
            unsafe { SetCursorPos(q.0, q.1) };
        }
    }
    update_raw(s);
}

fn any_hidden(s: &State) -> bool {
    s.disps.iter().any(|d| !d.visible) && s.disps.iter().any(|d| d.visible)
}

fn update_raw(s: &mut State) {
    let want = s.remote || s.reverse || s.exits || any_hidden(s) || s.mouse_bindings;
    if want == s.raw_on {
        return;
    }
    let dev = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: if want { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if want { s.hwnd } else { null_mut() },
    };
    unsafe {
        if RegisterRawInputDevices(&dev, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 {
            warn!("RegisterRawInputDevices({want}) failed: {}", GetLastError());
            return;
        }
    }
    s.raw_on = want;
    info!("edge watching (raw input) {}", if want { "on" } else { "off: zero mouse processing" });
}

fn apply_clip(s: &mut State) {
    let vis: Vec<Rect> = s.disps.iter().filter(|d| d.visible).map(|d| d.rect).collect();
    let hidden = s.disps.iter().any(|d| !d.visible);
    let want = if vis.is_empty() || !hidden {
        None
    } else {
        let mut u = vis[0];
        for r in &vis[1..] {
            u = u.union(r);
        }
        let overlaps = s.disps.iter().any(|d| !d.visible && d.rect.intersects(&u));
        if overlaps {
            None // non-rectangular: enforced per event in on_raw
        } else {
            Some(RECT { left: u.x as i32, top: u.y as i32, right: u.right() as i32, bottom: u.bottom() as i32 })
        }
    };
    unsafe {
        let mut cur: RECT = std::mem::zeroed();
        GetClipCursor(&mut cur);
        let vs = virtual_screen();
        let cur_is_free = cur.left <= vs.left && cur.top <= vs.top && cur.right >= vs.right && cur.bottom >= vs.bottom;
        let cur_is_ours = s.clip.map_or(false, |c| rect_eq(&c, &cur));
        match want {
            Some(r) => {
                // Respect a clip set by a game/app (it is inside our region anyway).
                // A clip with no area is not an app's: when the main display
                // moves, Windows squeezes our own old clip to a line, and the
                // cursor could never leave it.
                let squeezed = cur.right - cur.left <= 1 || cur.bottom - cur.top <= 1;
                if cur_is_free || cur_is_ours || squeezed || !rect_inside(&cur, &r) {
                    let ok = ClipCursor(&r);
                    if s.clip.map_or(true, |c| !rect_eq(&c, &r)) {
                        info!("clip -> ({},{})-({},{}) ok={ok}", r.left, r.top, r.right, r.bottom);
                    }
                    s.clip = Some(r);
                } else {
                    info!("clip kept (app clip {},{}-{},{})", cur.left, cur.top, cur.right, cur.bottom);
                }
            }
            None => {
                if cur_is_ours {
                    ClipCursor(null());
                }
                s.clip = None;
            }
        }
    }
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}
fn rect_inside(a: &RECT, b: &RECT) -> bool {
    a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom
}

fn virtual_screen() -> RECT {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

/// If (x,y) lies on a hidden display, return the nearest visible point.
fn correct_hidden(s: &State, x: i32, y: i32) -> Option<(i32, i32)> {
    let (fx, fy) = (x as f64, y as f64);
    let on = s.disps.iter().find(|d| d.rect.contains(fx, fy))?;
    if on.visible {
        return None;
    }
    s.disps
        .iter()
        .filter(|d| d.visible)
        .map(|d| {
            let (cx, cy) = d.rect.clamp(fx, fy);
            ((cx - fx).powi(2) + (cy - fy).powi(2), cx as i32, cy as i32)
        })
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
        .map(|t| (t.1, t.2))
}

// --------------------------------------------------------------- switching --

/// Give the devices up without telling the Mac: whoever takes over (the
/// lock-screen helper, or Glide itself after unlocking) carries on.
fn suspend(s: &mut State) {
    if s.suspended {
        return;
    }
    flush_motion(s, true);
    for hid in std::mem::take(&mut s.remote_down) {
        s.shared.send(HostMsg::Key { hid, down: false, repeat: false });
    }
    if s.reverse {
        stop_reverse(s, true);
    }
    blank_cursor(&s.shared, false);
    unsafe {
        if !s.mouse_hook.is_null() {
            UnhookWindowsHookEx(s.mouse_hook);
            s.mouse_hook = null_mut();
        }
        ClipCursor(null());
        if s.remote {
            restore_focus(s);
        }
    }
    s.clip = None;
    s.remote = false;
    s.mod_bits = 0;
    s.local_down.clear();
    s.hotkey_swallow.clear();
    s.mouse_swallow = 0;
    s.push = 0;
    s.disps.clear();
    s.exits = false;
    s.mouse_bindings = false;
    update_raw(s);
    s.suspended = true;
    info!("input: handed over (lock screen)");
}

fn go_remote(s: &mut State, x: f64, y: f64) {
    if !s.shared.connected() {
        return;
    }
    if s.reverse {
        stop_reverse(s, false); // Enter below also ends it on the Mac
    }
    unsafe {
        // 1. Release keys Windows believes are held (e.g. Ctrl+Alt of the hotkey).
        release_local_keys(s);
        // 2. Swallow the local mouse.
        if s.mouse_hook.is_null() {
            s.mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), GetModuleHandleW(null()), 0);
            if s.mouse_hook.is_null() {
                warn!("mouse hook failed: {}", GetLastError());
                return;
            }
        }
        s.remote = true;
        s.mac_pos = Some((x, y));
        s.mac_push = 0.0;
        s.shared.set_control(Computer::Mac);
        s.acc = (0.0, 0.0);
        s.push = 0;
        // 3. Park the Windows cursor where nobody can see it.
        ClipCursor(null());
        s.clip = None;
        let park = s.shared.world.lock().unwrap().park_point(Computer::Win);
        let (px, py) = park_cursor(s, park);
        // 4. Keyboard focus to our invisible window so Windows apps (and games
        //    reading raw keyboard) are not fed keystrokes meant for the Mac.
        take_focus(s, px, py);
        update_raw(s);
    }
    s.shared.send(HostMsg::Enter { x, y });
    s.shared.event(Event::ControlChanged(Computer::Mac));
    info!("control -> Mac at ({x},{y})");
}

/// Put the Windows cursor where nobody sees it while the Mac has control: on
/// a monitor that shows the Mac.  If Windows sees no such monitor (it left
/// Windows when its input switched), Windows itself drops the cursor at the
/// edge of the remaining monitor, where a sliver of it stays visible: then
/// the cursor is made blank until control comes back.
fn park_cursor(s: &State, park: Option<(f64, f64)>) -> (i32, i32) {
    let (px, py) = match park {
        Some((x, y)) => (x as i32, y as i32),
        None => {
            let v = virtual_screen();
            (v.right - 1, v.bottom - 1)
        }
    };
    unsafe { SetCursorPos(px, py) };
    blank_cursor(&s.shared, park.is_none());
    (px, py)
}

static BLANK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Blank (or restore) the system cursors.  A marker file makes sure a crash
/// can never leave the cursor invisible: the next start restores it.
pub fn blank_cursor(shared: &Shared, on: bool) {
    let marker = shared.dir.join("cursor-hidden");
    if BLANK.swap(on, Ordering::AcqRel) == on {
        return;
    }
    unsafe {
        if on {
            let _ = std::fs::write(&marker, b"1");
            let and = [0xFFu8; 128];
            let xor = [0u8; 128];
            let hinst = GetModuleHandleW(null());
            for id in [32512u32, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651] {
                let c = CreateCursor(hinst, 0, 0, 32, 32, and.as_ptr() as _, xor.as_ptr() as _);
                if !c.is_null() {
                    SetSystemCursor(c, id); // takes ownership of c
                }
            }
            info!("Windows cursor blanked (no monitor shows the Mac on Windows)");
        } else {
            SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0);
            let _ = std::fs::remove_file(&marker);
            info!("Windows cursor restored");
        }
    }
}

/// Back from the lock screen: whatever the helper did to the cursor is undone.
pub fn restore_system_cursor() {
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0) };
}

/// At start: restore the cursor if a previous run died while it was blank.
pub fn restore_cursor_after_crash(shared: &Shared) {
    if shared.dir.join("cursor-hidden").exists() {
        BLANK.store(true, Ordering::Release);
        blank_cursor(shared, false);
    }
}

fn go_local(s: &mut State, point: Option<(i32, i32)>) {
    flush_motion(s, true);
    blank_cursor(&s.shared, false);
    s.shared.send(HostMsg::Leave);
    s.remote = false;
    s.shared.set_control(Computer::Win);
    unsafe {
        if !s.mouse_hook.is_null() {
            UnhookWindowsHookEx(s.mouse_hook);
            s.mouse_hook = null_mut();
        }
        restore_focus(s);
    }
    s.push = 0;
    s.mouse_swallow = 0;
    refresh(s);
    let p = point.or_else(|| {
        s.disps.iter().find(|d| d.visible).map(|d| {
            let (x, y) = d.rect.center();
            (x as i32, y as i32)
        })
    });
    if let Some((x, y)) = p {
        unsafe { SetCursorPos(x, y) };
    }
    s.shared.event(Event::ControlChanged(Computer::Win));
    info!("control -> Windows at {p:?}");
}

unsafe fn take_focus(s: &mut State, x: i32, y: i32) {
    if crate::lockscreen::is_helper() {
        return; // the password box keeps its focus; the hook swallows the keys
    }
    let fg = GetForegroundWindow();
    if fullscreen(fg) {
        // Never steal focus from a fullscreen game: it could minimise or
        // change display mode.  Keys are swallowed by the hook anyway.
        s.prev_fg = null_mut();
        return;
    }
    s.prev_fg = fg;
    SetWindowPos(s.hwnd, HWND_TOPMOST, x, y, 1, 1, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    let fg_thread = GetWindowThreadProcessId(fg, null_mut());
    let me = GetCurrentThreadId();
    if fg_thread != 0 && fg_thread != me {
        AttachThreadInput(me, fg_thread, 1);
        SetForegroundWindow(s.hwnd);
        AttachThreadInput(me, fg_thread, 0);
    } else {
        SetForegroundWindow(s.hwnd);
    }
}

unsafe fn restore_focus(s: &mut State) {
    ShowWindow(s.hwnd, SW_HIDE);
    if !s.prev_fg.is_null() && IsWindow(s.prev_fg) != 0 {
        let t = GetWindowThreadProcessId(s.prev_fg, null_mut());
        let me = GetCurrentThreadId();
        AttachThreadInput(me, t, 1);
        SetForegroundWindow(s.prev_fg);
        AttachThreadInput(me, t, 0);
    }
    s.prev_fg = null_mut();
}

pub fn fullscreen(h: HWND) -> bool {
    unsafe {
        if h.is_null() || h == GetDesktopWindow() || h == GetShellWindow() {
            return false;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(h, &mut r) == 0 {
            return false;
        }
        let m = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(m, &mut mi);
        let mr = mi.rcMonitor;
        r.left <= mr.left && r.top <= mr.top && r.right >= mr.right && r.bottom >= mr.bottom
    }
}

unsafe fn release_local_keys(s: &mut State) {
    if s.local_down.is_empty() {
        return;
    }
    let mut inputs: Vec<INPUT> = Vec::new();
    for (_, &(vk, scan, ext)) in s.local_down.iter() {
        let mut i: INPUT = std::mem::zeroed();
        i.r#type = INPUT_KEYBOARD;
        i.Anonymous.ki = KEYBDINPUT {
            wVk: vk as u16,
            wScan: scan as u16,
            dwFlags: KEYEVENTF_KEYUP | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 },
            time: 0,
            dwExtraInfo: MAGIC,
        };
        inputs.push(i);
    }
    SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
    // Physical key-ups will arrive later; they must not be forwarded to the
    // Mac (it never saw the downs): mark them.
    for (h, _) in s.local_down.drain() {
        s.remote_down.remove(&h);
    }
}

// ------------------------------------------------------------------ hooks --

unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lp as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo == MAGIC {
            return CallNextHookEx(null_mut(), code, wp, lp);
        }
        let down = wp == WM_KEYDOWN as usize || wp == WM_SYSKEYDOWN as usize;
        if let Some(swallow) = with(|s| on_key(s, k, down)) {
            if swallow {
                return 1;
            }
        }
    }
    CallNextHookEx(null_mut(), code, wp, lp)
}

/// Returns true to swallow the key.
fn on_key(s: &mut State, k: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    // AltGr produces a fake LCtrl (scancode 0x21D).  Never treat it as Ctrl.
    if k.scanCode & 0x200 != 0 {
        return s.remote;
    }
    let ext = k.flags & LLKHF_EXTENDED_ != 0;
    let hid = match k.vkCode {
        0x13 => Some(0x48),
        0x90 => Some(0x53),
        _ if k.scanCode != 0 && k.flags & LLKHF_INJECTED_ == 0 => {
            keymap::scancode_to_hid(k.scanCode as u16, ext).or_else(|| keymap::vk_to_hid(k.vkCode))
        }
        _ => keymap::vk_to_hid(k.vkCode).or_else(|| keymap::scancode_to_hid(k.scanCode as u16, ext)),
    };
    let Some(hid) = hid else {
        return s.remote; // unknown key: never leak it to the wrong computer
    };
    let bit = keymap::modifier_bit(hid);
    if bit != 0 {
        if down {
            s.mod_bits |= bit;
        } else {
            s.mod_bits &= !bit;
        }
    }

    // Hotkeys (same on both computers: the keyboard is on Windows).
    if bit == 0 {
        if !down && s.hotkey_swallow.remove(&hid) {
            return true;
        }
        if down && s.hotkey_swallow.contains(&hid) {
            return true; // auto-repeat of a hotkey
        }
        if down {
            let mods = Hotkey::mods_from_hid_bits(s.mod_bits);
            if let Some(&(_, idx, to_win)) =
                s.bindings.iter().find(|(h, _, _)| h.mods == mods && h.trigger == Trigger::Key(hid))
            {
                s.hotkey_swallow.insert(hid);
                fire_hotkey(s, idx, to_win);
                return true;
            }
        }
    }

    if s.remote {
        let was = s.remote_down.contains(&hid);
        if down {
            s.remote_down.insert(hid);
        } else if !was {
            return true; // released a key that was pressed on Windows: drop
        } else {
            s.remote_down.remove(&hid);
        }
        s.shared.send(HostMsg::Key { hid, down, repeat: down && was });
        s.shared.stats.keys_sent.fetch_add(1, Ordering::Relaxed);
        true
    } else {
        if down {
            s.local_down.insert(hid, (k.vkCode, k.scanCode, ext));
            false
        } else if s.remote_down.remove(&hid) {
            true // pressed on the Mac, released after switching back
        } else {
            s.local_down.remove(&hid);
            false
        }
    }
}

fn fire_hotkey(s: &mut State, idx: usize, to_win: bool) {
    // Control-to-Windows hotkeys are executed right here as well, so getting
    // the keyboard back never depends on any other thread or the network.
    if to_win && s.remote {
        go_local(s, None);
    }
    s.shared.event(Event::Hotkey(idx));
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = &*(lp as *const MSLLHOOKSTRUCT);
        if m.dwExtraInfo != MAGIC {
            return 1; // remote mode: local mouse goes nowhere on Windows
        }
    }
    CallNextHookEx(null_mut(), code, wp, lp)
}

// -------------------------------------------------------------- raw input --

unsafe fn on_raw(lp: LPARAM) {
    let mut buf = [0u8; 64];
    let mut size = buf.len() as u32;
    let hdr = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    if GetRawInputData(lp as HRAWINPUT, RID_INPUT, buf.as_mut_ptr() as _, &mut size, hdr) == u32::MAX {
        return;
    }
    let ri = &*(buf.as_ptr() as *const RAWINPUT);
    if ri.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    let m = ri.data.mouse;
    let injected = ri.header.hDevice.is_null(); // SendInput (our reverse moves)
    with(|s| {
        if s.reverse {
            if injected {
                return;
            }
            // The Windows mouse was touched: it takes over again.
            stop_reverse(s, true);
        }
        on_mouse(s, &m)
    });
}

fn on_mouse(s: &mut State, m: &RAWMOUSE) {
    s.shared.stats.raw_events.fetch_add(1, Ordering::Relaxed);
    let (dx, dy) = if m.usFlags as u32 & MOUSE_MOVE_ABSOLUTE as u32 != 0 {
        // Tablets / remote desktop: convert absolute 0..65535 to deltas.
        let vs = virtual_screen();
        let x = vs.left + (m.lLastX as i64 * (vs.right - vs.left) as i64 / 65535) as i32;
        let y = vs.top + (m.lLastY as i64 * (vs.bottom - vs.top) as i64 / 65535) as i32;
        let d = s.last_abs.map(|(px, py)| (x - px, y - py)).unwrap_or((0, 0));
        s.last_abs = Some((x, y));
        d
    } else {
        (m.lLastX, m.lLastY)
    };
    let flags = unsafe { m.Anonymous.Anonymous.usButtonFlags } as u32;
    let data = unsafe { m.Anonymous.Anonymous.usButtonData } as i16;

    // Mouse-button hotkeys (XButton1/2, Ctrl+Middle ...)
    let mut skip_buttons = 0u32;
    if s.mouse_bindings && flags != 0 {
        let mods = Hotkey::mods_from_hid_bits(s.mod_bits);
        for (btn, dn, up) in [(3u8, 0x10u32, 0x20u32), (4, 0x40, 0x80), (5, 0x100, 0x200)] {
            if flags & dn != 0 {
                if let Some(&(_, idx, to_win)) =
                    s.bindings.iter().find(|(h, _, _)| h.mods == mods && h.trigger == Trigger::Mouse(btn))
                {
                    s.mouse_swallow |= 1 << btn;
                    skip_buttons |= dn;
                    fire_hotkey(s, idx, to_win);
                }
            }
            if flags & up != 0 && s.mouse_swallow & (1 << btn) != 0 {
                s.mouse_swallow &= !(1 << btn);
                skip_buttons |= up;
            }
        }
    }

    if s.remote {
        if dx != 0 || dy != 0 {
            s.acc.0 += dx as f32 * s.speed;
            s.acc.1 += dy as f32 * s.speed;
            flush_motion(s, false);
            if crate::hub::MAC_LOCKED.load(Ordering::Relaxed) || crate::lockscreen::is_helper() {
                if way_back(s, dx as f64 * s.speed as f64, dy as f64 * s.speed as f64) {
                    return;
                }
            } else {
                s.mac_pos = None; // not followed: the Mac tells its edges
            }
        }
        let flags = flags & !skip_buttons;
        if flags != 0 {
            flush_motion(s, true);
            const B: [(u32, u8, bool); 10] = [
                (0x001, 1, true), (0x002, 1, false), (0x004, 2, true), (0x008, 2, false), (0x010, 3, true),
                (0x020, 3, false), (0x040, 4, true), (0x080, 4, false), (0x100, 5, true), (0x200, 5, false),
            ];
            for (f, button, down) in B {
                if flags & f != 0 {
                    s.shared.send(HostMsg::Button { button, down });
                }
            }
            if flags & 0x400 != 0 {
                s.shared.send(HostMsg::Wheel { dx: 0, dy: data as i32 });
            }
            if flags & 0x800 != 0 {
                s.shared.send(HostMsg::Wheel { dx: data as i32, dy: 0 });
            }
        }
        return;
    }

    if dx == 0 && dy == 0 {
        return;
    }
    edge_check(s, dx, dy);
}

/// While the Mac is locked, coming back to Windows must not depend on it:
/// follow its cursor here and cross as soon as it is pushed past the edge of
/// a monitor whose neighbour shows Windows.  True = back on Windows.
fn way_back(s: &mut State, dx: f64, dy: f64) -> bool {
    let shared = s.shared.clone();
    let w = shared.world.lock().unwrap();
    let ds = w.cursor_displays(Computer::Mac);
    let Some(first) = ds.first() else { return false };
    let (ox, oy) = s.mac_pos.unwrap_or_else(|| first.rect.center());
    let cur = ds.iter().find(|d| d.rect.contains(ox, oy)).unwrap_or(first);
    let (x, y) = (ox + dx, oy + dy);
    if ds.iter().any(|d| d.rect.contains(x, y)) {
        s.mac_pos = Some((x, y));
        s.mac_push = 0.0;
        return false;
    }
    let r = cur.rect;
    let (cx, cy) = (x.clamp(r.x, r.right() - 1.0), y.clamp(r.y, r.bottom() - 1.0));
    s.mac_pos = Some((cx, cy));
    let (px, py) = (x - cx, y - cy);
    let dir = match (px.abs() >= py.abs(), px < 0.0, py < 0.0) {
        (true, true, _) => Dir::Left,
        (true, false, _) => Dir::Right,
        (false, _, true) => Dir::Up,
        (false, _, false) => Dir::Down,
    };
    match w.route(Computer::Mac, &cur.key, cx, cy, dir) {
        Route::Switch { to: Computer::Win, x, y, .. } => {
            s.mac_push += px.abs().max(py.abs());
            // More than the Mac needs: normally its own answer comes first.
            if s.mac_push < 60.0 {
                return false;
            }
            drop(w);
            info!("back to Windows without waiting for the locked Mac ({dir:?})");
            go_local(s, Some((x as i32, y as i32)));
            return true;
        }
        Route::Warp { x, y } => s.mac_pos = Some((x, y)),
        _ => {}
    }
    false
}

fn flush_motion(s: &mut State, force: bool) {
    if s.acc == (0.0, 0.0) {
        return;
    }
    let now = Instant::now();
    let since = now.duration_since(s.last_send);
    if force || since >= s.interval {
        s.shared.send(HostMsg::Move { dx: s.acc.0, dy: s.acc.1 });
        s.shared.stats.moves_sent.fetch_add(1, Ordering::Relaxed);
        s.acc = (0.0, 0.0);
        s.last_send = now;
    } else if !s.timer_armed {
        let due: i64 = -((s.interval - since).as_nanos() as i64 / 100).max(1);
        unsafe {
            SetWaitableTimerEx(s.timer, &due, 0, None, null(), null(), 0);
        }
        s.timer_armed = true;
    }
}

fn buttons_held() -> bool {
    unsafe {
        (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_RBUTTON as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_MBUTTON as i32) as u16 & 0x8000) != 0
    }
}

fn edge_check(s: &mut State, dx: i32, dy: i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    if let Some((x, y)) = correct_hidden(s, p.x, p.y) {
        // Something (an app, a game) removed our clip and the cursor wandered
        // onto a monitor that shows the Mac: bring it back and re-clip.
        unsafe { SetCursorPos(x, y) };
        info!("cursor was on a hidden display at ({},{}) -> back to ({x},{y})", p.x, p.y);
        apply_clip(s);
        return;
    }
    if !s.exits && !any_hidden(s) {
        return;
    }
    let (fx, fy) = (p.x as f64, p.y as f64);
    let Some(d) = s.disps.iter().find(|d| d.visible && d.rect.contains(fx, fy)) else { return };
    let r = d.rect;
    let vis_at = |x: f64, y: f64| s.disps.iter().any(|d| d.visible && d.rect.contains(x, y));
    let mut cand: Option<(Dir, i32)> = None;
    if dx < 0 && fx <= r.x && !vis_at(fx - 1.0, fy) {
        cand = Some((Dir::Left, -dx));
    } else if dx > 0 && fx >= r.right() - 1.0 && !vis_at(fx + 1.0, fy) {
        cand = Some((Dir::Right, dx));
    }
    if dy < 0 && fy <= r.y && !vis_at(fx, fy - 1.0) && cand.map_or(true, |c| -dy > c.1) {
        cand = Some((Dir::Up, -dy));
    } else if dy > 0 && fy >= r.bottom() - 1.0 && !vis_at(fx, fy + 1.0) && cand.map_or(true, |c| dy > c.1) {
        cand = Some((Dir::Down, dy));
    }
    let Some((dir, amount)) = cand else {
        s.push = 0;
        return;
    };
    s.push += amount;
    if s.push <= s.edge_threshold {
        return;
    }
    s.push = 0;
    if buttons_held() {
        return; // never switch in the middle of a drag
    }
    if s.block_fullscreen && fullscreen(unsafe { GetForegroundWindow() }) {
        return;
    }
    let key = d.key.clone();
    let route = s.shared.world.lock().unwrap().route(Computer::Win, &key, fx, fy, dir);
    if route != Route::Wall || s.last_edge_log.elapsed() > Duration::from_secs(2) {
        s.last_edge_log = Instant::now();
        info!("edge {dir:?} at ({fx},{fy}) on {key} -> {route:?}");
    }
    match route {
        Route::Wall => {}
        Route::Warp { x, y } => unsafe {
            SetCursorPos(x as i32, y as i32);
        },
        Route::Switch { to: Computer::Mac, x, y, .. } => {
            s.shared.stats.edge_switches.fetch_add(1, Ordering::Relaxed);
            go_remote(s, x, y);
        }
        Route::Switch { .. } => {}
    }
}

// ----------------------------------------------------------- reverse mode --

fn from_mac(s: &mut State, m: AgentMsg) {
    match m {
        AgentMsg::LocalEdge { display, x, y, dir } => local_edge(s, &display, x, y, dir),
        _ if !s.reverse => {} // late packets after reverse mode ended
        _ if !s.shared.connected() => stop_reverse(s, false),
        AgentMsg::RMove { dx, dy } => rev_move(s, dx as f64, dy as f64),
        AgentMsg::RButton { button, down } => rev_button(s, button, down),
        AgentMsg::RWheel { dx, dy } => unsafe {
            if dy != 0 {
                send_mouse(MOUSEEVENTF_WHEEL, dy, 0, 0);
            }
            if dx != 0 {
                send_mouse(MOUSEEVENTF_HWHEEL, dx, 0, 0);
            }
        },
        AgentMsg::RKey { hid, down } => rev_key(s, hid, down),
        _ => {}
    }
}

/// The Mac's own mouse pushed an edge: cross to Windows if that edge leads here.
fn local_edge(s: &mut State, display: &str, x: f64, y: f64, dir: Dir) {
    // On its lock screen the Mac moves its own cursor around: that must not
    // take the mouse and keyboard away from whoever works on Windows.
    if s.reverse || crate::hub::MAC_LOCKED.load(Ordering::Relaxed) {
        return;
    }
    if !s.shared.cfg.read().unwrap().input.mac_input_to_windows {
        return;
    }
    let route = s.shared.world.lock().unwrap().route(Computer::Mac, display, x, y, dir);
    let Route::Switch { to: Computer::Win, x, y, .. } = route else {
        if let Route::Warp { x, y } = route {
            s.shared.send(HostMsg::Warp { x, y });
        }
        return;
    };
    let p = (x as i32, y as i32);
    if s.remote {
        go_local(s, Some(p)); // Windows mouse was driving the Mac: Leave first
    } else {
        refresh(s);
        unsafe { SetCursorPos(p.0, p.1) };
    }
    s.reverse = true;
    s.rev_since = Instant::now();
    s.rev_pos = (x, y);
    s.rev_last_inject = Instant::now();
    s.rev_buttons = 0;
    s.rev_keys.clear();
    update_raw(s); // to notice the Windows mouse taking over
    s.shared.send(HostMsg::Remote { on: true });
    s.shared.stats.edge_switches.fetch_add(1, Ordering::Relaxed);
    info!("Mac's own mouse/keyboard -> Windows at {p:?} (from {display} {dir:?})");
}

/// Leave reverse mode; `tell_mac` = the Mac must stop forwarding (otherwise
/// an Enter or the disconnect does that).
fn stop_reverse(s: &mut State, tell_mac: bool) {
    if !s.reverse {
        return;
    }
    s.reverse = false;
    unsafe {
        for b in 1..=5u8 {
            if s.rev_buttons & (1 << (b - 1)) != 0 {
                rev_button_raw(b, false);
            }
        }
        let keys: Vec<u16> = s.rev_keys.drain().collect();
        for hid in keys {
            inject_key(hid, false);
        }
    }
    s.rev_buttons = 0;
    if tell_mac {
        s.shared.send(HostMsg::Remote { on: false });
    }
    update_raw(s);
    info!("reverse mode off");
}

unsafe fn send_mouse(flags: u32, data: i32, dx: i32, dy: i32) {
    let mut i: INPUT = std::mem::zeroed();
    i.r#type = INPUT_MOUSE;
    i.Anonymous.mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: MAGIC };
    SendInput(1, &i, std::mem::size_of::<INPUT>() as i32);
}

unsafe fn inject_abs(x: f64, y: f64) {
    let v = virtual_screen();
    let w = (v.right - v.left - 1).max(1) as f64;
    let h = (v.bottom - v.top - 1).max(1) as f64;
    let nx = ((x - v.left as f64) * 65535.0 / w).round() as i32;
    let ny = ((y - v.top as f64) * 65535.0 / h).round() as i32;
    send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0, nx, ny);
}

fn rev_move(s: &mut State, dx: f64, dy: f64) {
    let speed = s.rev_speed;
    // Only resync from GetCursorPos after idle (>120 ms): SendInput is
    // asynchronous, so reading GetCursorPos during active motion returns the
    // previous position and causes severe rubber-banding / backward snapping.
    if s.rev_last_inject.elapsed() > Duration::from_millis(120) {
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        if (p.x as f64 - s.rev_pos.0).abs() > 1.5 || (p.y as f64 - s.rev_pos.1).abs() > 1.5 {
            s.rev_pos = (p.x as f64, p.y as f64);
        }
    }
    let (ox, oy) = s.rev_pos;
    let (dx, dy) = (dx * speed, dy * speed);
    let (mut x, mut y) = (ox + dx, oy + dy);
    let vis_at = |s: &State, x: f64, y: f64| s.disps.iter().position(|d| d.visible && d.rect.contains(x, y));
    let mut edge: Option<(Dir, f64)> = None;
    if vis_at(s, x, y).is_none() {
        // Same wall sliding as on the Mac: horizontal first, then vertical.
        if vis_at(s, x, oy).is_none() {
            if let Some(i) = vis_at(s, ox, oy) {
                let r = s.disps[i].rect;
                let cx = x.clamp(r.x, r.right() - 1.0);
                edge = Some((if dx < 0.0 { Dir::Left } else { Dir::Right }, (x - cx).abs()));
                x = cx;
            }
        }
        if vis_at(s, x, y).is_none() {
            if let Some(i) = vis_at(s, x, oy).or_else(|| vis_at(s, ox, oy)) {
                let r = s.disps[i].rect;
                let cy = y.clamp(r.y, r.bottom() - 1.0);
                let over = (y - cy).abs();
                if edge.map_or(true, |e| over > e.1) {
                    edge = Some((if dy < 0.0 { Dir::Up } else { Dir::Down }, over));
                }
                y = cy;
            }
        }
        if vis_at(s, x, y).is_none() {
            let q = correct_hidden(s, x as i32, y as i32).or_else(|| {
                s.disps.iter().find(|d| d.visible).map(|d| {
                    let (cx, cy) = d.rect.clamp(x, y);
                    (cx as i32, cy as i32)
                })
            });
            if let Some((qx, qy)) = q {
                x = qx as f64;
                y = qy as f64;
            }
        }
    }
    s.rev_pos = (x, y);
    s.rev_last_inject = Instant::now();
    unsafe { inject_abs(x, y) };
    let Some((dir, _)) = edge else { return };
    if s.rev_buttons != 0 {
        return; // never switch in the middle of a drag
    }
    let Some(i) = vis_at(s, x, y) else { return };
    let key = s.disps[i].key.clone();
    let route = s.shared.world.lock().unwrap().route(Computer::Win, &key, x, y, dir);
    match route {
        // Putting the Mac's cursor back at its edge shows up as a small move
        // the other way: right after crossing it must not lead back.
        Route::Switch { to: Computer::Mac, .. } if s.rev_since.elapsed() < Duration::from_millis(300) => {}
        Route::Switch { to: Computer::Mac, x: mx, y: my, .. } => {
            info!("Mac's own mouse back to the Mac at ({mx},{my})");
            s.shared.stats.edge_switches.fetch_add(1, Ordering::Relaxed);
            // Park the Windows cursor like a normal switch; Enter tells the
            // Mac to stop forwarding and show its cursor there.
            go_remote(s, mx, my);
        }
        Route::Warp { x, y } => {
            s.rev_pos = (x, y);
            unsafe { inject_abs(x, y) };
        }
        _ => {}
    }
}

unsafe fn rev_button_raw(b: u8, down: bool) {
    let (flags, data) = match (b, down) {
        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
        (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (4, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as i32),
        (4, false) => (MOUSEEVENTF_XUP, XBUTTON1 as i32),
        (5, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as i32),
        (5, false) => (MOUSEEVENTF_XUP, XBUTTON2 as i32),
        _ => return,
    };
    send_mouse(flags, data, 0, 0);
}

fn rev_button(s: &mut State, b: u8, down: bool) {
    if !(1..=5).contains(&b) {
        return;
    }
    let bit = 1u8 << (b - 1);
    if down {
        s.rev_buttons |= bit;
    } else if s.rev_buttons & bit == 0 {
        return; // never an up without a down
    } else {
        s.rev_buttons &= !bit;
    }
    unsafe { rev_button_raw(b, down) };
}

/// Keys are injected WITHOUT our magic stamp: the keyboard hook then treats
/// them like typed keys, so the hotkeys work from the Mac keyboard too.
unsafe fn inject_key(hid: u16, down: bool) {
    let Some((scan, ext)) = keymap::hid_to_scancode(hid) else { return };
    let mut i: INPUT = std::mem::zeroed();
    i.r#type = INPUT_KEYBOARD;
    i.Anonymous.ki = KEYBDINPUT {
        wVk: 0,
        wScan: scan,
        dwFlags: KEYEVENTF_SCANCODE | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 } | if down { 0 } else { KEYEVENTF_KEYUP },
        time: 0,
        dwExtraInfo: 0,
    };
    SendInput(1, &i, std::mem::size_of::<INPUT>() as i32);
}

fn rev_key(s: &mut State, hid: u16, down: bool) {
    if down {
        s.rev_keys.insert(hid);
    } else if !s.rev_keys.remove(&hid) {
        return;
    }
    unsafe { inject_key(hid, down) };
}
