//! Tray panel: a borderless popup above the tray icon with a blurred
//! (acrylic) backdrop and the shared HTML UI in WebView2.
//!
//! The WebView exists only while the panel is open (plus 30 s, so reopening
//! is instant); closed, it costs nothing.  Runs on the tray thread.

use crate::shared::*;
use glide_core::{info, warn};
use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use wry::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};

const HTML: &str = include_str!("../../../packaging/ui/panel.html");
pub const WM_PANEL_SHOW: u32 = 0x8000 + 20;
const TIMER_TICK: usize = 1;
const TIMER_DROP: usize = 2;
const W: i32 = 360;
const H: i32 = 640;

struct Panel {
    hwnd: HWND,
    web: Option<wry::WebView>,
    /// Taken while the WebView is being created (see `open`).
    ctx: Option<wry::WebContext>,
    backdrop: bool,
    shown_at: std::time::Instant,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
    static SHARED: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

struct Hw(HWND);
impl HasWindowHandle for Hw {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let h = Win32WindowHandle::new(NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(h)) })
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// From any thread: open the panel (e.g. a pairing request arrived).
pub fn show(shared: &Arc<Shared>) {
    let h = shared.tray_hwnd.load(std::sync::atomic::Ordering::Acquire);
    if h != 0 {
        unsafe { PostMessageW(h as _, WM_PANEL_SHOW, 0, 0) };
    }
}

pub fn is_open() -> bool {
    PANEL.with(|p| p.borrow().as_ref().map_or(false, |p| unsafe { IsWindowVisible(p.hwnd) } != 0))
}

/// Tray thread: left click on the icon.
pub fn toggle(shared: &Arc<Shared>) {
    // A click on the icon while open first deactivates the panel (which
    // hides it); do not immediately reopen it.
    let recently = PANEL.with(|p| p.borrow().as_ref().map_or(false, |p| p.shown_at.elapsed().as_millis() < 250));
    if is_open() || recently {
        hide();
    } else {
        open(shared);
    }
}

fn light_theme() -> bool {
    use windows_sys::Win32::System::Registry::*;
    let mut v: u32 = 1;
    let mut n = 4u32;
    let k = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    unsafe { RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut _ as _, &mut n) };
    v != 0
}

unsafe fn ensure_window() -> HWND {
    if let Some(h) = PANEL.with(|p| p.borrow().as_ref().map(|p| p.hwnd)) {
        return h;
    }
    let cls = wide("glide_panel");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: GetModuleHandleW(null()),
        hIcon: LoadIconW(GetModuleHandleW(null()), 1 as _),
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hbrBackground: GetStockObject(BLACK_BRUSH) as _,
        lpszMenuName: null(),
        lpszClassName: cls.as_ptr(),
    };
    RegisterClassW(&wc);
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        cls.as_ptr(),
        wide("Glide").as_ptr(),
        WS_POPUP,
        0,
        0,
        W,
        H,
        null_mut(),
        null_mut(),
        GetModuleHandleW(null()),
        null(),
    );
    // Rounded corners, acrylic backdrop (Windows 11 22H2+).
    let round: u32 = 2; // DWMWCP_ROUND
    DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const _ as _, 4);
    let dark: u32 = (!light_theme()) as u32;
    DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const _ as _, 4);
    let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
    DwmExtendFrameIntoClientArea(hwnd, &m);
    let acrylic: u32 = 3; // DWMSBT_TRANSIENTWINDOW
    let backdrop = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE as u32, &acrylic as *const _ as _, 4) == 0;
    info!("panel window created (backdrop {})", if backdrop { "acrylic" } else { "none" });
    let dir = glide_core::config::config_dir().join("webview");
    PANEL.with(|p| {
        *p.borrow_mut() = Some(Panel {
            hwnd,
            web: None,
            ctx: Some(wry::WebContext::new(Some(dir))),
            backdrop,
            shown_at: std::time::Instant::now(),
        })
    });
    hwnd
}

/// Place the panel next to the tray (bottom right, or wherever the taskbar is).
unsafe fn place(hwnd: HWND) {
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(mon, &mut mi);
    let (mut dx, mut dy) = (96u32, 96u32);
    GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    let s = dx as f64 / 96.0;
    let wk = mi.rcWork;
    let w = (W as f64 * s) as i32;
    let h = ((H as f64 * s) as i32).min(wk.bottom - wk.top - (16.0 * s) as i32);
    let m = (10.0 * s) as i32;
    let x = (pt.x - w / 2).clamp(wk.left + m, wk.right - w - m);
    let taskbar_top = wk.top > mi.rcMonitor.top;
    let y = if taskbar_top { wk.top + m } else { wk.bottom - h - m };
    SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
}

fn open(shared: &Arc<Shared>) {
    SHARED.with(|s| *s.borrow_mut() = Some(shared.clone()));
    unsafe {
        let hwnd = ensure_window();
        place(hwnd);
        KillTimer(hwnd, TIMER_DROP);
        if PANEL.with(|p| p.borrow().as_ref().is_some_and(|p| p.web.is_none())) {
            // Creating the WebView runs a message loop: the tray's other
            // messages (state refresh, a second click) are handled inside it
            // and use PANEL too.  So PANEL must not be borrowed meanwhile.
            let taken = PANEL.with(|p| p.borrow_mut().as_mut().and_then(|p| p.ctx.take().map(|c| (c, p.backdrop))));
            let Some((mut ctx, backdrop)) = taken else { return }; // already being created
            let web = build_web(hwnd, &mut ctx, backdrop);
            PANEL.with(|p| {
                if let Some(p) = p.borrow_mut().as_mut() {
                    p.web = web;
                    p.ctx = Some(ctx);
                }
            });
        } else {
            PANEL.with(|p| {
                if let Some(w) = p.borrow().as_ref().and_then(|p| p.web.as_ref()) {
                    let _ = w.set_visible(true);
                }
            });
        }
        PANEL.with(|p| {
            if let Some(p) = p.borrow_mut().as_mut() {
                p.shown_at = std::time::Instant::now();
            }
        });
        resize_web(hwnd);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        PANEL.with(|p| {
            if let Some(w) = p.borrow().as_ref().and_then(|p| p.web.as_ref()) {
                let _ = w.focus();
            }
        });
        SetTimer(hwnd, TIMER_TICK, 1000, None);
    }
    crate::update::panel_opened(shared);
    push_state();
}

fn hide() {
    crate::audiotest::stop();
    PANEL.with(|p| {
        if let Some(p) = p.borrow().as_ref() {
            unsafe {
                ShowWindow(p.hwnd, SW_HIDE);
                KillTimer(p.hwnd, TIMER_TICK);
                // Free the WebView (and its processes) if not reopened soon.
                SetTimer(p.hwnd, TIMER_DROP, 30_000, None);
            }
        }
    });
}

fn build_web(hwnd: HWND, ctx: &mut wry::WebContext, backdrop: bool) -> Option<wry::WebView> {
    let init = format!(
        "document.documentElement.classList.add('embedded','win'{});",
        if backdrop { "" } else { ",'opaque'" }
    );
    let r = wry::WebViewBuilder::new_with_web_context(ctx)
        .with_html(HTML)
        .with_transparent(true)
        .with_devtools(false)
        .with_initialization_script(init)
        .with_ipc_handler(|req: wry::http::Request<String>| on_ipc(req.body()))
        .build_as_child(&Hw(hwnd));
    match r {
        Ok(w) => Some(w),
        Err(e) => {
            warn!("panel: WebView2 unavailable: {e}");
            None
        }
    }
}

unsafe fn resize_web(hwnd: HWND) {
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    PANEL.with(|p| {
        if let Some(w) = p.borrow().as_ref().and_then(|p| p.web.as_ref()) {
            let _ = w.set_bounds(wry::Rect {
                position: wry::dpi::PhysicalPosition::new(0, 0).into(),
                size: wry::dpi::PhysicalSize::new((rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32).into(),
            });
        }
    });
}

fn on_ipc(body: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return };
    let Some(sh) = SHARED.with(|s| s.borrow().clone()) else { return };
    match v["cmd"].as_str() {
        Some("ready") => {
            crate::audio::list_inputs_async(&sh);
            push_state()
        }
        Some("close") => hide(),
        _ => crate::hub::ui_command(&sh, &v, false),
    }
}

pub const WM_PANEL_LEVEL: u32 = 0x8000 + 21;

/// From any thread: refresh the sound test meters (tray thread owns the panel).
pub fn post_level(shared: &Shared) {
    let h = shared.tray_hwnd.load(std::sync::atomic::Ordering::Acquire);
    if h != 0 {
        unsafe { PostMessageW(h as _, WM_PANEL_LEVEL, 0, 0) };
    }
}

/// Meters only: no full re-render.
pub fn push_level() {
    if !is_open() {
        return;
    }
    let js = format!("window.glide && glide.level && glide.level({})", crate::audiotest::level_json());
    PANEL.with(|p| {
        if let Some(w) = p.borrow().as_ref().and_then(|p| p.web.as_ref()) {
            let _ = w.evaluate_script(&js);
        }
    });
}

/// Send the current state to the open panel.  Called on every tray refresh
/// and once a second while open (RTT, cursor position).
pub fn push_state() {
    if !is_open() {
        return;
    }
    let Some(sh) = SHARED.with(|s| s.borrow().clone()) else { return };
    let js = format!("window.glide && glide.update({})", crate::hub::ui_state(&sh));
    PANEL.with(|p| {
        if let Some(w) = p.borrow().as_ref().and_then(|p| p.web.as_ref()) {
            let _ = w.evaluate_script(&js);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            if (wp & 0xFFFF) as u32 == WA_INACTIVE {
                hide();
            }
            0
        }
        WM_TIMER => {
            if wp == TIMER_TICK {
                push_state();
            } else if wp == TIMER_DROP {
                KillTimer(hwnd, TIMER_DROP);
                if IsWindowVisible(hwnd) == 0 {
                    // Dropped outside the borrow: closing it sends messages.
                    let web = PANEL.with(|p| p.borrow_mut().as_mut().and_then(|p| p.web.take()));
                    drop(web);
                    info!("panel webview released");
                }
            }
            0
        }
        WM_SIZE => {
            resize_web(hwnd);
            0
        }
        0x02E0 => {
            // WM_DPICHANGED: adopt the suggested DPI-scaled rect once and keep WebView synced.
            if lp != 0 {
                let r = &*(lp as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                resize_web(hwnd);
            }
            0
        }
        WM_ERASEBKGND => 1,
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
