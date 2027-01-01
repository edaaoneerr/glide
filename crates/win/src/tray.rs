//! Tray icon + menu, clipboard listener, display/power notifications.
//! Runs on its own thread so a modal menu never stalls the input thread.

use glide_core::prefs::pick;
use crate::shared::*;
use glide_core::layout::Computer;
use glide_core::{info, warn};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static mut TASKBAR_CREATED: u32 = 0;
static mut ICONS: [isize; 3] = [0; 3]; // offline, windows, mac
const WM_TRAY: u32 = 0x8000 + 10;
const CF_UNICODETEXT_: u32 = 13;
const CF_DIB_: u32 = 8;
const CF_DIBV5_: u32 = 17;
/// Clipboard sequence number after our own last write (echo suppression).
static OUR_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn png_format() -> u32 {
    static F: OnceLock<u32> = OnceLock::new();
    *F.get_or_init(|| unsafe { RegisterClipboardFormatW(wide("PNG").as_ptr()) })
}

const ID_DETECT: usize = 100;
const ID_EDITOR: usize = 101;
const ID_CONFIG: usize = 102;
const ID_RELOAD: usize = 103;
const ID_COPYKEY: usize = 104;
const ID_DIAG: usize = 105;
const ID_LOGS: usize = 106;
const ID_AUTOSTART: usize = 107;
const ID_QUIT: usize = 108;
const ID_AUDIO_OUT: usize = 109;
const ID_AUDIO_MIC: usize = 110;
const ID_PANEL: usize = 111;
const ID_PIN: usize = 112;
const ID_HOTKEY0: usize = 200;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_w(dst: &mut [u16], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

/// The two Glide screens: bright while the Mac is connected, faded when not.
/// Pre-rendered for the usual tray sizes (100 % .. 300 % scaling).
const TRAY_PNGS: [[(i32, &[u8]); 6]; 2] = [
    [
        (16, include_bytes!("../assets/tray-off-16.png")),
        (20, include_bytes!("../assets/tray-off-20.png")),
        (24, include_bytes!("../assets/tray-off-24.png")),
        (32, include_bytes!("../assets/tray-off-32.png")),
        (40, include_bytes!("../assets/tray-off-40.png")),
        (48, include_bytes!("../assets/tray-off-48.png")),
    ],
    [
        (16, include_bytes!("../assets/tray-on-16.png")),
        (20, include_bytes!("../assets/tray-on-20.png")),
        (24, include_bytes!("../assets/tray-on-24.png")),
        (32, include_bytes!("../assets/tray-on-32.png")),
        (40, include_bytes!("../assets/tray-on-40.png")),
        (48, include_bytes!("../assets/tray-on-48.png")),
    ],
];

/// Tray icon (0 = not connected, 1 = connected) at the system's small-icon size; None if
/// Windows cannot read the PNG (then the drawn fallback is used).
unsafe fn glide_icon(idx: usize) -> Option<HICON> {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    let want = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()).max(16);
    let set = &TRAY_PNGS[idx];
    let &(size, png) = set.iter().find(|(s, _)| *s >= want).unwrap_or(&set[set.len() - 1]);
    let h = CreateIconFromResourceEx(png.as_ptr(), png.len() as u32, 1, 0x0003_0000, size, size, 0);
    (!h.is_null()).then_some(h)
}

/// A tiny generated icon: two monitors; the colour shows who has control.
/// `dot` adds a green "connected" dot in the corner.
unsafe fn make_icon(color: u32, dot: bool) -> HICON {
    let (w, h) = (16i32, 16i32);
    let mut color_bits = vec![0u32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let left = (1..=6).contains(&x) && (3..=10).contains(&y);
            let right = (9..=14).contains(&x) && (3..=10).contains(&y);
            let stand = (y == 12) && ((3..=4).contains(&x) || (11..=12).contains(&x));
            let edge = (x == 1 || x == 6 || x == 9 || x == 14 || y == 3 || y == 10) && (left || right);
            let in_dot = dot && (11..=15).contains(&x) && (11..=15).contains(&y) && !((x == 11 || x == 15) && (y == 11 || y == 15));
            let px = if in_dot {
                0xFF30_D158
            } else if edge || stand {
                0xFF20_2020
            } else if left || right {
                color
            } else {
                0
            };
            color_bits[(y * w + x) as usize] = px;
        }
    }
    let hbm_color = CreateBitmap(w, h, 1, 32, color_bits.as_ptr() as _);
    let mask = vec![0u8; (w * h / 8) as usize];
    let hbm_mask = CreateBitmap(w, h, 1, 1, mask.as_ptr() as _);
    let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: hbm_mask, hbmColor: hbm_color };
    let icon = CreateIconIndirect(&ii);
    DeleteObject(hbm_color);
    DeleteObject(hbm_mask);
    icon
}

mod devnotify {
    use windows_sys::Win32::Foundation::HWND;

    #[repr(C)]
    pub struct DevBroadcastHdr {
        pub dbch_size: u32,
        pub dbch_devicetype: u32,
        pub dbch_reserved: u32,
    }

    #[repr(C)]
    struct DevBroadcastDeviceInterfaceW {
        dbcc_size: u32,
        dbcc_devicetype: u32,
        dbcc_reserved: u32,
        dbcc_classguid: [u8; 16],
        dbcc_name: [u16; 1],
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterDeviceNotificationW(
            hrecipient: HWND,
            notificationfilter: *const std::ffi::c_void,
            flags: u32,
        ) -> *mut std::ffi::c_void;
    }

    /// Subscribe specifically to monitor arrival/removal events
    /// (`GUID_DEVINTERFACE_MONITOR = {E6F07B5F-EE97-4A90-B076-33F57BF4EAA7}`),
    /// so manual OSD input switches fire an immediate event distinct from USB
    /// device plug/unplug notifications.
    pub unsafe fn register_monitors(hwnd: HWND) -> bool {
        let guid: [u8; 16] = [
            0x5F, 0x7B, 0xF0, 0xE6, // 0xE6F07B5F LE
            0x97, 0xEE,             // 0xEE97 LE
            0x90, 0x4A,             // 0x4A90 LE
            0xB0, 0x76, 0x33, 0xF5, 0x7B, 0xF4, 0xEA, 0xA7,
        ];
        let filter = DevBroadcastDeviceInterfaceW {
            dbcc_size: std::mem::size_of::<DevBroadcastDeviceInterfaceW>() as u32,
            dbcc_devicetype: 5, // DBT_DEVTYP_DEVICEINTERFACE
            dbcc_reserved: 0,
            dbcc_classguid: guid,
            dbcc_name: [0],
        };
        !RegisterDeviceNotificationW(hwnd, &filter as *const _ as *const std::ffi::c_void, 0).is_null()
    }
}

unsafe fn register_monitor_notifications(hwnd: HWND) {
    if !devnotify::register_monitors(hwnd) {
        warn!("RegisterDeviceNotificationW(monitor) failed");
    }
}

const GUID_CONSOLE_DISPLAY_STATE: windows_sys::core::GUID = windows_sys::core::GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

fn guid_eq(a: &windows_sys::core::GUID, b: &windows_sys::core::GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

pub fn run(shared: Arc<Shared>) {
    let _ = SHARED.set(shared.clone());
    unsafe {
        let off = glide_icon(0).unwrap_or_else(|| make_icon(0xFF80_8080, false)) as isize;
        let on = glide_icon(1).unwrap_or_else(|| make_icon(0xFF29_7BE6, true)) as isize;
        ICONS = [off, on, on]; // not connected, Windows has control, Mac has control
        let hinst = GetModuleHandleW(null());
        let cls = wide("glide_tray");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: cls.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, cls.as_ptr(), wide("Glide tray").as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        register_monitor_notifications(hwnd);
        // Windows' displays going dark by its own timeout: monitors with
        // automatic input then show the Mac (see hub::park_win_monitors).
        windows_sys::Win32::System::Power::RegisterPowerSettingNotification(hwnd as _, &GUID_CONSOLE_DISPLAY_STATE, 0);
        TASKBAR_CREATED = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        shared.tray_hwnd.store(hwnd as isize, Ordering::Release);
        add_icon(hwnd);
        AddClipboardFormatListener(hwnd);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        remove_icon(hwnd);
    }
}

unsafe fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut n: NOTIFYICONDATAW = std::mem::zeroed();
    n.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = hwnd;
    n.uID = 1;
    n
}

unsafe fn add_icon(hwnd: HWND) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    n.uCallbackMessage = WM_TRAY;
    fill(&mut n);
    Shell_NotifyIconW(NIM_ADD, &n);
}

unsafe fn remove_icon(hwnd: HWND) {
    let n = nid(hwnd);
    Shell_NotifyIconW(NIM_DELETE, &n);
}

unsafe fn fill(n: &mut NOTIFYICONDATAW) {
    let Some(sh) = SHARED.get() else { return };
    let idx = if !sh.connected() {
        0
    } else if sh.control() == Computer::Mac {
        2
    } else {
        1
    };
    n.hIcon = ICONS[idx] as HICON;
    copy_w(&mut n.szTip, &status_line(sh));
}

/// A short Windows notification (the panel is closed when a hotkey is used).
pub fn notify(sh: &Shared, text: String) {
    post_boxed(sh.tray_hwnd.load(Ordering::Acquire), WM_TRAY_NOTE, text);
}

pub fn status_line(sh: &Shared) -> String {
    let w = sh.world.lock().unwrap();
    let mons: Vec<String> = w
        .monitors
        .iter()
        .enumerate()
        .map(|(i, m)| format!("{}: {}", m.name, w.sources[i].map(|c| c.name()).unwrap_or("?")))
        .collect();
    drop(w);
    let tr = turkish(sh);
    let conn = if sh.connected() { pick(tr, "Mac connected", "Mac bağlı") } else { pick(tr, "Mac not connected", "Mac bağlı değil") };
    let err = sh.last_error.lock().unwrap().clone().map(|e| format!(" | {e}")).unwrap_or_default();
    format!("Glide | {} | {}: {} | {conn}{err}", mons.join(", "), pick(tr, "Control", "Kontrol"), sh.control().name())
}

unsafe fn update_icon(hwnd: HWND) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_ICON | NIF_TIP;
    fill(&mut n);
    Shell_NotifyIconW(NIM_MODIFY, &n);
}

unsafe fn menu(hwnd: HWND) {
    let Some(sh) = SHARED.get() else { return };
    let tr = turkish(sh);
    let m = CreatePopupMenu();
    let add = |id: usize, text: &str, flags: u32| {
        AppendMenuW(m, MF_STRING | flags, id, wide(text).as_ptr());
    };
    for line in status_line(sh).split(" | ").skip(1) {
        add(0, line, MF_GRAYED);
    }
    if let Some(p) = sh.peer.lock().unwrap().clone() {
        let rtt = sh.stats.last_rtt_us.load(Ordering::Relaxed);
        add(0, &format!("{p}  RTT {:.2} ms", rtt as f64 / 1000.0), MF_GRAYED);
    }
    // Everything else lives in the panel (left click): only status,
    // start-up options and Quit here.
    AppendMenuW(m, MF_SEPARATOR, 0, null());
    add(ID_AUTOSTART, pick(tr, "Start with Windows", "Windows açılışında başlat"), if crate::autostart::enabled() { MF_CHECKED } else { 0 });
    if let Some(pinned) = crate::autostart::tray_pinned() {
        add(ID_PIN, pick(tr, "Always show on the taskbar", "Görev çubuğunda hep göster"), if pinned { MF_CHECKED } else { 0 });
    }
    AppendMenuW(m, MF_SEPARATOR, 0, null());
    add(ID_QUIT, pick(tr, "Quit", "Çıkış"), 0);
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, null());
    DestroyMenu(m);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    on_command(sh, cmd as usize);
}

/// Native menus in Turkish?  (Panel setting, else the Windows UI language.)
pub fn turkish(sh: &Shared) -> bool {
    let sys = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3FF == 0x1F;
    glide_core::prefs::turkish(&sh.dir, sys)
}

pub fn describe(sh: &Shared, a: &glide_core::config::Action) -> String {
    use glide_core::layout::{ControlSpec, SourceOp};
    let tr = turkish(sh);
    let w = sh.world.lock().unwrap();
    let mut parts: Vec<String> = a
        .sources
        .iter()
        .filter_map(|(i, op)| {
            let n = &w.monitors[*i].name;
            match op {
                SourceOp::Set(c) => Some(format!("{n}→{}", c.name())),
                SourceOp::Toggle => Some(format!("{n} {}", pick(tr, "switch", "değiştir"))),
                SourceOp::Keep => None,
            }
        })
        .collect();
    match a.control {
        ControlSpec::Win => parts.push(pick(tr, "keyboard/mouse→Windows", "klavye/fare→Windows").into()),
        ControlSpec::Mac => parts.push(pick(tr, "keyboard/mouse→Mac", "klavye/fare→Mac").into()),
        _ => {}
    }
    parts.join(", ")
}

fn on_command(sh: &Arc<Shared>, id: usize) {
    match id {
        0 => {}
        ID_PANEL => crate::panel::show(sh),
        ID_PIN => {
            let on = !crate::autostart::tray_pinned().unwrap_or(false);
            if let Err(e) = crate::autostart::set_tray_pinned(on) {
                warn!("tray pin: {e}");
            }
        }
        ID_DETECT => sh.event(Event::DetectSources),
        ID_EDITOR => crate::editor::open(sh),
        ID_CONFIG => open_path(&sh.cfg_path.to_string_lossy()),
        ID_RELOAD => sh.event(Event::ReloadConfig),
        ID_COPYKEY => {
            let k = sh.cfg.read().unwrap().network.key.clone();
            set_clipboard(&k);
        }
        ID_DIAG => {
            let p = crate::diag::write_report(sh);
            open_path(&p.to_string_lossy());
        }
        ID_LOGS => {
            if let Some(p) = glide_core::logger::path() {
                open_path(&p.to_string_lossy());
            }
        }
        ID_AUTOSTART => {
            let on = !crate::autostart::enabled();
            if let Err(e) = crate::autostart::set(on) {
                warn!("autostart: {e}");
            }
        }
        ID_AUDIO_OUT => {
            use glide_core::layout::SourceOp;
            crate::audio::set_route(sh, SourceOp::Toggle, SourceOp::Keep)
        }
        ID_AUDIO_MIC => {
            use glide_core::layout::SourceOp;
            crate::audio::set_route(sh, SourceOp::Keep, SourceOp::Toggle)
        }
        ID_QUIT => crate::quit(sh),
        i if i >= ID_HOTKEY0 => sh.event(Event::Hotkey(i - ID_HOTKEY0)),
        _ => {}
    }
}

pub fn open_path(p: &str) {
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(p).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let sh = SHARED.get();
    match msg {
        WM_TRAY => {
            let ev = (lp & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                if let Some(sh) = sh {
                    crate::panel::toggle(sh);
                }
            } else if ev == WM_RBUTTONUP {
                menu(hwnd);
            }
            0
        }
        WM_TRAY_NOTE => {
            let text = *Box::from_raw(lp as *mut String);
            let mut n = nid(hwnd);
            n.uFlags = NIF_INFO;
            n.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
            copy_w(&mut n.szInfoTitle, "Glide");
            copy_w(&mut n.szInfo, &text);
            Shell_NotifyIconW(NIM_MODIFY, &n);
            0
        }
        WM_TRAY_REFRESH => {
            update_icon(hwnd);
            crate::panel::push_state();
            if let Some(sh) = sh {
                crate::hub::push_mac_state(sh);
            }
            0
        }
        crate::panel::WM_PANEL_LEVEL => {
            crate::panel::push_level();
            0
        }
        crate::panel::WM_PANEL_SHOW => {
            if let Some(sh) = sh {
                if !crate::panel::is_open() {
                    crate::panel::toggle(sh);
                } else {
                    crate::panel::push_state();
                }
            }
            0
        }
        WM_DISPLAYCHANGE => {
            if let Some(sh) = sh {
                sh.event(Event::DisplaysChanged { explicit: true });
            }
            0
        }
        WM_DEVICECHANGE => {
            // DBT_DEVICEARRIVAL (0x8000) / DBT_DEVICEREMOVECOMPLETE (0x8004)
            // for our GUID_DEVINTERFACE_MONITOR subscription = definite monitor
            // hotplug / input switch event.  DBT_DEVNODES_CHANGED (0x0007) also
            // fires for USB/Bluetooth devices, so treat it as non-explicit.
            if (wp == 0x8000 || wp == 0x8004) && lp != 0 {
                let hdr = &*(lp as *const devnotify::DevBroadcastHdr);
                if hdr.dbch_devicetype == 5 {
                    if let Some(sh) = sh {
                        sh.event(Event::DisplaysChanged { explicit: true });
                    }
                }
            } else if wp == 0x0007 {
                if let Some(sh) = sh {
                    sh.event(Event::DisplaysChanged { explicit: false });
                }
            }
            1
        }
        WM_POWERBROADCAST => {
            if let Some(sh) = sh {
                match wp as u32 {
                    0x4 => sh.event(Event::Suspending), // PBT_APMSUSPEND
                    0x7 | 0x12 => sh.event(Event::Resumed),
                    // PBT_POWERSETTINGCHANGE: console display off (0) / on (1) / dimmed (2).
                    0x8013 if lp != 0 => {
                        let ps = &*(lp as *const windows_sys::Win32::System::Power::POWERBROADCAST_SETTING);
                        if guid_eq(&ps.PowerSetting, &GUID_CONSOLE_DISPLAY_STATE) && ps.DataLength >= 4 {
                            let v = std::ptr::read_unaligned(ps.Data.as_ptr() as *const u32);
                            sh.event(Event::WinDisplays { on: v != 0 });
                        }
                    }
                    _ => {}
                }
            }
            1
        }
        WM_CLIPBOARDUPDATE => {
            if GetClipboardSequenceNumber() == OUR_SEQ.load(Ordering::Relaxed) {
                return 0; // our own write (from the Mac)
            }
            if let (Some(sh), Some(d)) = (sh, get_clipboard_rich()) {
                sh.event(Event::LocalClipboardRich(d));
                return 0;
            }
            if let (Some(sh), Some(t)) = (sh, get_clipboard()) {
                if t.len() <= 4 * 1024 * 1024 {
                    sh.event(Event::LocalClipboard(t));
                }
            }
            0
        }
        // Windows is really going (every program agreed).  It waits up to
        // 5 s for the answer, so the monitors switch before this returns.
        WM_ENDSESSION if wp != 0 => {
            if let Some(sh) = sh {
                crate::hub::session_ending(sh, lp as u32);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ if msg == TASKBAR_CREATED && msg != 0 => {
            add_icon(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn get_clipboard() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT_) == 0 {
            return None;
        }
        for _ in 0..5 {
            if OpenClipboard(null_mut()) != 0 {
                let h = GetClipboardData(CF_UNICODETEXT_);
                let mut out = None;
                if !h.is_null() {
                    let p = GlobalLock(h as _) as *const u16;
                    if !p.is_null() {
                        let mut n = 0;
                        while *p.add(n) != 0 {
                            n += 1;
                        }
                        out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                        GlobalUnlock(h as _);
                    }
                }
                CloseClipboard();
                return out;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

pub fn set_clipboard(text: &str) {
    if crate::lockscreen::is_helper() {
        return;
    }
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let owner = SHARED.get().map(|s| s.tray_hwnd.load(Ordering::Acquire)).unwrap_or(0);
        for _ in 0..5 {
            if OpenClipboard(owner as _) != 0 {
                EmptyClipboard();
                let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
                if !h.is_null() {
                    let p = GlobalLock(h) as *mut u16;
                    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                    GlobalUnlock(h);
                    if SetClipboardData(CF_UNICODETEXT_, h as _).is_null() {
                        GlobalFree(h);
                    }
                }
                CloseClipboard();
                OUR_SEQ.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
                info!("clipboard set ({} chars)", text.chars().count());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        warn!("clipboard busy");
    }
}

unsafe fn read_format(fmt: u32) -> Option<Vec<u8>> {
    let h = GetClipboardData(fmt);
    if h.is_null() {
        return None;
    }
    let n = GlobalSize(h as _);
    let p = GlobalLock(h as _) as *const u8;
    if p.is_null() || n == 0 {
        return None;
    }
    let v = std::slice::from_raw_parts(p, n).to_vec();
    GlobalUnlock(h as _);
    Some(v)
}

unsafe fn put_format(fmt: u32, data: &[u8]) -> bool {
    let h = GlobalAlloc(GMEM_MOVEABLE, data.len());
    if h.is_null() {
        return false;
    }
    let p = GlobalLock(h) as *mut u8;
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    GlobalUnlock(h);
    if SetClipboardData(fmt, h as _).is_null() {
        GlobalFree(h);
        return false;
    }
    true
}

/// Clipboard with an image (PNG and/or DIB), plus text if present.
/// None when there is no image: the plain text path handles that.
fn get_clipboard_rich() -> Option<glide_core::clip::ClipData> {
    use glide_core::clip::{dib_to_bmp, ClipData};
    unsafe {
        let png_f = png_format();
        let has_png = png_f != 0 && IsClipboardFormatAvailable(png_f) != 0;
        let has_dib = IsClipboardFormatAvailable(CF_DIBV5_) != 0 || IsClipboardFormatAvailable(CF_DIB_) != 0;
        if !has_png && !has_dib {
            return None;
        }
        for _ in 0..5 {
            if OpenClipboard(null_mut()) != 0 {
                let mut d = ClipData::default();
                if has_png {
                    d.png = read_format(png_f);
                }
                if d.png.is_none() {
                    let dib = read_format(CF_DIBV5_).or_else(|| read_format(CF_DIB_));
                    d.bmp = dib.and_then(|b| dib_to_bmp(&b));
                }
                CloseClipboard();
                if !d.has_image() {
                    return None;
                }
                d.text = get_clipboard();
                return Some(d);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

/// Put an image (and optional text) from the Mac on the clipboard.
pub fn set_clipboard_rich(d: &glide_core::clip::ClipData) {
    if crate::lockscreen::is_helper() {
        return;
    }
    use glide_core::clip::bmp_to_dib;
    unsafe {
        let owner = SHARED.get().map(|s| s.tray_hwnd.load(Ordering::Acquire)).unwrap_or(0);
        for _ in 0..5 {
            if OpenClipboard(owner as _) != 0 {
                EmptyClipboard();
                let mut what = Vec::new();
                if let Some(png) = &d.png {
                    if png_format() != 0 && put_format(png_format(), png) {
                        what.push("png");
                    }
                }
                if let Some((dib, hsize)) = d.bmp.as_deref().and_then(bmp_to_dib) {
                    let f = if hsize >= 124 { CF_DIBV5_ } else { CF_DIB_ };
                    if put_format(f, dib) {
                        what.push("dib");
                    }
                }
                if let Some(t) = &d.text {
                    let w: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
                    let bytes = std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2);
                    if put_format(CF_UNICODETEXT_, bytes) {
                        what.push("text");
                    }
                }
                CloseClipboard();
                OUR_SEQ.store(GetClipboardSequenceNumber(), Ordering::Relaxed);
                info!("clipboard image set ({} bytes: {})", d.size(), what.join("+"));
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        warn!("clipboard busy");
    }
}
