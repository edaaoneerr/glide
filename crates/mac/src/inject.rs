//! Turns host messages into real macOS input events.
//!
//! Cursor visibility: events are posted at the HID level from an event source
//! in the HID system state, exactly like a physical mouse, and on entry the
//! cursor is warped *and* a real mouse-moved event is posted.  macOS therefore
//! draws the cursor immediately and we never depend on a user setting.
//! The cursor is hidden only while Windows has control and the Mac has no
//! display showing Windows to park it on (the monitor dropped off the Mac
//! when its input switched): otherwise half of it stayed at the edge.  Local-event suppression after warps is disabled (interval 0), so
//! there is no 250 ms freeze after a jump.

use crate::ffi::*;
use glide_core::config::{Input, MacOpts};
use glide_core::keymap::{self, *};
use glide_core::layout::{Dir, OsDisplay, Rect};
use glide_core::proto::AgentMsg;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

static CURSOR_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hide the Mac cursor although Glide is a background app (the same
/// private CoreGraphics connection property other KVMs use).
pub fn hide_cursor() {
    use std::sync::atomic::Ordering;
    if CURSOR_HIDDEN.swap(true, Ordering::AcqRel) {
        return;
    }
    // AppKit/CoreGraphics cursor calls only take effect reliably on the
    // main thread (this used to run on the network thread).
    on_main(Box::new(|| unsafe {
        extern "C" {
            fn dlsym(handle: *mut std::ffi::c_void, name: *const std::ffi::c_char) -> *mut std::ffi::c_void;
        }
        let rtld_default = -2isize as *mut std::ffi::c_void;
        let conn = dlsym(rtld_default, c"_CGSDefaultConnection".as_ptr());
        let setp = dlsym(rtld_default, c"CGSSetConnectionProperty".as_ptr());
        if !conn.is_null() && !setp.is_null() {
            let conn: unsafe extern "C" fn() -> i32 = std::mem::transmute(conn);
            let setp: unsafe extern "C" fn(i32, i32, Id, Id) -> i32 = std::mem::transmute(setp);
            let c = conn();
            let yes = msg!(Id; class("NSNumber"), "numberWithBool:", true => bool);
            setp(c, c, nsstring("SetsCursorInBackground"), yes);
        }
        CGDisplayHideCursor(CGMainDisplayID());
        glide_core::info!("Mac cursor hidden");
    }));
}

/// Windows has control and the Mac cursor was put away (parked or hidden);
/// cleared when the Mac's own mouse moves it.
/// THE half cursor (measured on real hardware: "parked" but at the ASUS
/// edge): mouse events we posted just before leaving carry the old edge
/// position and are applied by macOS after our warp, moving the cursor back.
/// For half a second after parking, put it back whenever it is not there.
fn guard_park(x: f64, y: f64) {
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let gen = GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let mut fixed = 0;
        for _ in 0..24 {
            std::thread::sleep(Duration::from_millis(25));
            if GEN.load(std::sync::atomic::Ordering::Relaxed) != gen || !PARKED.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let p = now_pos();
            if (p.x - x).abs() > 1.0 || (p.y - y).abs() > 1.0 {
                unsafe { CGWarpMouseCursorPosition(CGPoint { x, y }) };
                fixed += 1;
            }
        }
        if fixed > 0 {
            glide_core::info!("park: cursor pulled back {fixed}x after leaving, re-parked at ({x},{y})");
        }
    });
}

pub fn diag_state() -> String {
    use std::sync::atomic::Ordering;
    format!("cursor hidden by Glide {}  parked {}", CURSOR_HIDDEN.load(Ordering::Relaxed), PARKED.load(Ordering::Relaxed))
}

pub static PARKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PARKED_AT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Parked for more than 300 ms (events we posted just before can still pass
/// the confine tap; they must not count as the Mac's own mouse).
pub fn parked_a_while() -> bool {
    PARKED.load(std::sync::atomic::Ordering::Relaxed)
        && PARKED_AT.try_lock().ok().and_then(|t| *t).map_or(false, |t| t.elapsed() > Duration::from_millis(300))
}

/// Show it again (control comes back, or the Mac's own mouse moved).
pub fn show_cursor() {
    use std::sync::atomic::Ordering;
    if CURSOR_HIDDEN.swap(false, Ordering::AcqRel) {
        on_main(Box::new(|| unsafe {
            CGDisplayShowCursor(CGMainDisplayID());
        }));
    }
}


pub struct Injector {
    src: CGEventSourceRef,
    pub active: bool,
    pos: CGPoint,
    last_post: Instant,
    buttons: u8,
    swallow_up: u8,
    event_num: i64,
    keys: HashSet<u16>,
    mods: HashSet<u16>,
    caps: bool,
    click: (u8, i64, Instant, CGPoint),
    dbl: Duration,
    pub displays: Vec<OsDisplay>,
    pub visible: Vec<String>,
    pub park: Option<(f64, f64)>,
    scroll: (f64, f64),
    last_edge: Instant,
    cur_display: Option<String>,
    remap: HashMap<u16, u16>,
    opts: MacOpts,
    scroll_lines: f64,
    invert: bool,
    pub sink: Box<dyn Fn(AgentMsg) + Send>,
}

unsafe impl Send for Injector {}

fn now_pos() -> CGPoint {
    unsafe {
        let e = CGEventCreate(std::ptr::null_mut());
        let p = CGEventGetLocation(e);
        CFRelease(e as _);
        p
    }
}

impl Injector {
    pub fn new(opts: MacOpts, input: &Input, sink: Box<dyn Fn(AgentMsg) + Send>) -> Injector {
        let src = unsafe {
            // Also disable the 250 ms post-warp local-event suppression on the
            // combined session state (used by CGWarpMouseCursorPosition) so
            // Bluetooth mice / trackpads never freeze at screen edges.
            let combined = CGEventSourceCreate(0); // kCGEventSourceStateCombinedSessionState
            if !combined.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(combined, 0.0);
                CFRelease(combined as _);
            }
            let s = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
            CGEventSourceSetLocalEventsSuppressionInterval(s, 0.0);
            s
        };
        let dbl = unsafe { msg!(f64; class("NSEvent"), "doubleClickInterval") };
        let mut remap = HashMap::new();
        for (a, b) in &opts.remap {
            if let (Some(a), Some(b)) = (keymap::hid_from_name(a), keymap::hid_from_name(b)) {
                remap.insert(a, b);
            }
        }
        Injector {
            src,
            active: false,
            pos: now_pos(),
            last_post: Instant::now() - Duration::from_secs(1),
            buttons: 0,
            swallow_up: 0,
            event_num: 0,
            keys: HashSet::new(),
            mods: HashSet::new(),
            caps: false,
            click: (0, 0, Instant::now() - Duration::from_secs(10), CGPoint::default()),
            dbl: Duration::from_secs_f64(if dbl > 0.0 && dbl < 5.0 { dbl } else { 0.5 }),
            displays: Vec::new(),
            visible: Vec::new(),
            park: None,
            scroll: (0.0, 0.0),
            last_edge: Instant::now(),
            cur_display: None,
            remap,
            scroll_lines: input.mac_scroll_lines.max(0.1),
            invert: input.mac_invert_scroll,
            opts,
            sink,
        }
    }

    fn vis_rects(&self) -> Vec<&OsDisplay> {
        let v: Vec<&OsDisplay> = self.displays.iter().filter(|d| self.visible.contains(&d.key)).collect();
        if v.is_empty() {
            self.displays.iter().collect() // nothing visible: do not trap the cursor
        } else {
            v
        }
    }

    fn vis_at(&self, x: f64, y: f64) -> Option<&OsDisplay> {
        self.vis_rects().into_iter().find(|d| d.rect.contains(x, y))
    }

    fn flags(&self) -> u64 {
        let mut f = kCGEventFlagMaskNonCoalesced;
        for &m in &self.mods {
            f |= match m {
                HID_LCTRL => kCGEventFlagMaskControl | NX_DEVICELCTLKEYMASK,
                HID_RCTRL => kCGEventFlagMaskControl | NX_DEVICERCTLKEYMASK,
                HID_LSHIFT => kCGEventFlagMaskShift | NX_DEVICELSHIFTKEYMASK,
                HID_RSHIFT => kCGEventFlagMaskShift | NX_DEVICERSHIFTKEYMASK,
                HID_LALT => kCGEventFlagMaskAlternate | NX_DEVICELALTKEYMASK,
                HID_RALT => kCGEventFlagMaskAlternate | NX_DEVICERALTKEYMASK,
                HID_LGUI => kCGEventFlagMaskCommand | NX_DEVICELCMDKEYMASK,
                HID_RGUI => kCGEventFlagMaskCommand | NX_DEVICERCMDKEYMASK,
                _ => 0,
            };
        }
        if self.caps {
            f |= kCGEventFlagMaskAlphaShift;
        }
        f
    }

    unsafe fn post(&mut self, e: CGEventRef) {
        if e.is_null() {
            return;
        }
        // Our own events must not count as the Mac's own mouse (reverse.rs).
        CGEventSetIntegerValueField(e, kCGEventSourceUserData, crate::reverse::MAGIC);
        // When interacting with Glide's own open panel, post at the session tap
        // so macOS WindowServer does not stall on self-targeted HID injection.
        let tap = if !crate::lock::locked() && crate::panel::point_in_panel(self.pos.x, self.pos.y) {
            kCGSessionEventTap
        } else {
            kCGHIDEventTap
        };
        CGEventPost(tap, e);
        CFRelease(e as _);
    }

    /// Post a key.  On the lock screen the way differs (see lock.rs).
    unsafe fn post_key(&mut self, code: u16, ty: u32, flags: u64, down: bool, repeat: bool) {
        use crate::lock::Way;
        let mut src = self.src;
        let mut tap = kCGHIDEventTap;
        let locked = crate::lock::locked();
        if locked {
            let modifier = ty == kCGEventFlagsChanged;
            let way = crate::lock::way(down && !repeat && !modifier, code == 0x24 || code == 0x4C);
            if way == Way::Hid && crate::hidpost::key(code, ty, flags, repeat) {
                return;
            }
            if way == Way::Hid {
                crate::lock::refused();
            }
            if way != Way::Tap {
                src = std::ptr::null_mut();
                tap = kCGSessionEventTap;
            }
        }
        let e = CGEventCreateKeyboardEvent(src, code, down);
        if e.is_null() {
            return;
        }
        if ty == kCGEventFlagsChanged {
            CGEventSetType(e, ty);
        } else {
            CGEventSetIntegerValueField(e, kCGKeyboardEventAutorepeat, repeat as i64);
            CGEventSetIntegerValueField(e, kCGKeyboardEventKeyboardType, self.opts.keyboard_type);
        }
        CGEventSetFlags(e, flags);
        if locked {
            CGEventSetIntegerValueField(e, kCGEventSourceUserData, crate::reverse::MAGIC);
            CGEventPost(tap, e);
            CFRelease(e as _);
        } else {
            self.post(e);
        }
    }

    // ------------------------------------------------------------- mouse --

    pub fn enter(&mut self, x: f64, y: f64) {
        self.active = true;
        PARKED.store(false, std::sync::atomic::Ordering::Relaxed);
        self.mods.clear();
        self.keys.clear();
        self.buttons = 0;
        self.swallow_up = 0;
        crate::ui::refresh_status_rect();
        let (x, y) = self.clamp_visible(x, y);
        self.pos = CGPoint { x, y };
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(1);
            CGWarpMouseCursorPosition(self.pos);
        }
        show_cursor();
        // A real move event makes macOS draw the cursor right now.
        self.post_move(0.0, 0.0);
        self.note_display();
    }

    pub fn leave(&mut self) {
        self.release_all();
        self.active = false;
        PARKED.store(true, std::sync::atomic::Ordering::Relaxed);
        *PARKED_AT.lock().unwrap() = Some(Instant::now());
        self.put_away();
    }

    /// After a layout change while Windows has control: macOS moves a
    /// cursor whose display disappeared to the edge of the nearest remaining
    /// one (the half cursor at the ASUS edge).  Put it away again.
    /// Resync tracked cursor coordinates with macOS after a display layout
    /// reconfiguration (e.g. primary display origin shift).
    pub fn sync_pos(&mut self) {
        let p = now_pos();
        let (x, y) = self.clamp_visible(p.x, p.y);
        self.pos = CGPoint { x, y };
    }

    pub fn repark(&mut self) {
        if self.active || !PARKED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.put_away();
    }

    fn put_away(&mut self) {
        if let Some((x, y)) = self.park {
            // Hide the Mac cursor on a monitor that shows Windows.
            unsafe { CGWarpMouseCursorPosition(CGPoint { x, y }) };
            self.pos = CGPoint { x, y };
            guard_park(x, y);
        } else if !self.vis_rects().is_empty() {
            // Nowhere to park (that monitor left the Mac when its input
            // switched): hide the cursor instead of leaving it at the edge.
            hide_cursor();
        }
    }

    fn clamp_visible(&self, x: f64, y: f64) -> (f64, f64) {
        if self.vis_at(x, y).is_some() {
            return (x, y);
        }
        self.vis_rects()
            .iter()
            .map(|d| {
                let (cx, cy) = d.rect.clamp(x, y);
                ((cx - x).powi(2) + (cy - y).powi(2), cx, cy)
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
            .map(|t| (t.1, t.2))
            .unwrap_or((x, y))
    }

    pub fn warp(&mut self, x: f64, y: f64) {
        self.pos = CGPoint { x, y };
        unsafe { CGWarpMouseCursorPosition(self.pos) };
        self.post_move(0.0, 0.0);
        self.note_display();
    }

    pub fn mov(&mut self, dx: f32, dy: f32) {
        if !self.active {
            return;
        }
        // If something else (the MacBook trackpad) moved the cursor, follow it.
        if self.last_post.elapsed() > Duration::from_millis(100) {
            self.pos = now_pos();
        }
        let (dx, dy) = (dx as f64, dy as f64);
        let (ox, oy) = (self.pos.x, self.pos.y);
        let mut x = ox + dx;
        let mut y = oy + dy;
        let mut edge: Option<(Dir, f64)> = None;
        if self.vis_at(x, y).is_none() {
            // Horizontal first, then vertical, each clamped to the display the
            // cursor is on: produces a clean slide along walls.
            if self.vis_at(x, oy).is_none() {
                if let Some(d) = self.vis_at(ox, oy).map(|d| d.rect) {
                    let cx = x.clamp(d.x, d.right() - 1.0);
                    edge = Some((if dx < 0.0 { Dir::Left } else { Dir::Right }, (x - cx).abs()));
                    x = cx;
                }
            }
            if self.vis_at(x, y).is_none() {
                if let Some(d) = self.vis_at(x, oy).or_else(|| self.vis_at(ox, oy)).map(|d| d.rect) {
                    let cy = y.clamp(d.y, d.bottom() - 1.0);
                    let over = (y - cy).abs();
                    if edge.map_or(true, |e| over > e.1) {
                        edge = Some((if dy < 0.0 { Dir::Up } else { Dir::Down }, over));
                    }
                    y = cy;
                }
            }
            if self.vis_at(x, y).is_none() {
                let (cx, cy) = self.clamp_visible(x, y);
                x = cx;
                y = cy;
            }
        }
        self.pos = CGPoint { x, y };
        self.post_move(dx, dy);
        self.note_display();
        if let Some((dir, _)) = edge {
            // Rate limit pushes against a wall (the host answers each one).
            if self.last_edge.elapsed() >= Duration::from_millis(30) {
                self.last_edge = Instant::now();
                if let Some(d) = self.vis_at(x, y) {
                    (self.sink)(AgentMsg::Edge { display: d.key.clone(), x, y, dir });
                }
            }
        }
    }

    fn note_display(&mut self) {
        let k = self.vis_at(self.pos.x, self.pos.y).map(|d| d.key.clone());
        if k.is_some() && k != self.cur_display {
            self.cur_display = k.clone();
            (self.sink)(AgentMsg::Cursor { display: k.unwrap(), x: self.pos.x, y: self.pos.y });
        }
    }

    fn post_move(&mut self, dx: f64, dy: f64) {
        let (ty, btn) = if self.buttons & 1 != 0 {
            (kCGEventLeftMouseDragged, 0)
        } else if self.buttons & 2 != 0 {
            (kCGEventRightMouseDragged, 1)
        } else if self.buttons & 0b11100 != 0 {
            (kCGEventOtherMouseDragged, 2)
        } else {
            (kCGEventMouseMoved, 0)
        };
        unsafe {
            let e = CGEventCreateMouseEvent(self.src, ty, self.pos, btn);
            if self.buttons != 0 {
                CGEventSetIntegerValueField(e, kCGMouseEventNumber, self.event_num);
            }
            CGEventSetIntegerValueField(e, kCGMouseEventDeltaX, dx.round() as i64);
            CGEventSetIntegerValueField(e, kCGMouseEventDeltaY, dy.round() as i64);
            CGEventSetFlags(e, self.flags());
            self.post(e);
        }
        self.last_post = Instant::now();
    }

    pub fn button(&mut self, b: u8, down: bool) {
        if !self.active || !(1..=5).contains(&b) {
            return;
        }
        let bit = 1u8 << (b - 1);
        // Clicking Glide's own menu bar icon via CGEventPost can deadlock
        // AppKit's status-item tracking loop; handle our own icon directly.
        if down && (b == 1 || b == 2) && !crate::lock::locked() && crate::panel::point_in_status_button(self.pos.x, self.pos.y) {
            self.swallow_up |= bit;
            if b == 1 {
                crate::panel::toggle_from_status_item();
            } else {
                crate::ui::popup_status_menu();
            }
            return;
        }
        if !down && self.swallow_up & bit != 0 {
            self.swallow_up &= !bit;
            return;
        }
        if down {
            self.buttons |= bit;
            self.event_num = self.event_num.wrapping_add(1);
        } else if self.buttons & bit == 0 {
            return; // never send an up without a down
        } else {
            self.buttons &= !bit;
        }
        let (ty, cgb) = match (b, down) {
            (1, true) => (kCGEventLeftMouseDown, 0),
            (1, false) => (kCGEventLeftMouseUp, 0),
            (2, true) => (kCGEventRightMouseDown, 1),
            (2, false) => (kCGEventRightMouseUp, 1),
            (_, true) => (kCGEventOtherMouseDown, (b - 1) as u32),
            (_, false) => (kCGEventOtherMouseUp, (b - 1) as u32),
        };
        if down {
            let (pb, n, t, p) = self.click;
            let near = (p.x - self.pos.x).abs() <= 4.0 && (p.y - self.pos.y).abs() <= 4.0;
            let n = if pb == b && near && t.elapsed() <= self.dbl { n + 1 } else { 1 };
            self.click = (b, n, Instant::now(), self.pos);
        }
        unsafe {
            let e = CGEventCreateMouseEvent(self.src, ty, self.pos, cgb);
            CGEventSetIntegerValueField(e, kCGMouseEventNumber, self.event_num);
            CGEventSetIntegerValueField(e, kCGMouseEventButtonNumber, cgb as i64);
            CGEventSetIntegerValueField(e, kCGMouseEventClickState, self.click.1);
            CGEventSetFlags(e, self.flags());
            self.post(e);
        }
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) {
        if !self.active {
            return;
        }
        let inv = if self.invert { -1.0 } else { 1.0 };
        self.scroll.0 += -(dx as f64) / 120.0 * self.scroll_lines * inv;
        self.scroll.1 += dy as f64 / 120.0 * self.scroll_lines * inv;
        let lx = self.scroll.0.trunc() as i32;
        let ly = self.scroll.1.trunc() as i32;
        if lx == 0 && ly == 0 {
            return;
        }
        self.scroll.0 -= lx as f64;
        self.scroll.1 -= ly as f64;
        unsafe {
            let e = CGEventCreateScrollWheelEvent2(self.src, kCGScrollEventUnitLine, 2, ly, lx, 0);
            CGEventSetIntegerValueField(e, kCGScrollWheelEventIsContinuous, 0);
            CGEventSetFlags(e, self.flags());
            self.post(e);
        }
    }

    // ---------------------------------------------------------- keyboard --

    pub fn key(&mut self, hid: u16, down: bool, repeat: bool) {
        if !self.active {
            return;
        }
        let hid = *self.remap.get(&hid).unwrap_or(&hid);
        if (0x7F..=0x81).contains(&hid) || hid >= 0x100 {
            if down && !repeat {
                self.keys.insert(hid);
            } else if !down {
                self.keys.remove(&hid);
            }
            self.media(hid, down);
            return;
        }
        let hid = if self.opts.swap_iso_keys {
            match hid {
                0x35 => 0x64,
                0x64 => 0x35,
                h => h,
            }
        } else {
            hid
        };
        let Some(code) = keymap::hid_to_mac(hid) else { return };
        if hid == HID_CAPS {
            if down && !repeat {
                self.caps = !self.caps;
                let f = self.flags();
                unsafe { self.post_key(code, kCGEventFlagsChanged, f, true, false) };
            }
            return;
        }
        if keymap::is_modifier(hid) {
            if down {
                if !self.mods.insert(hid) {
                    return; // modifier auto-repeat: macOS does not expect it
                }
            } else if !self.mods.remove(&hid) {
                return;
            }
            let f = self.flags();
            unsafe { self.post_key(code, kCGEventFlagsChanged, f, down, false) };
            return;
        }
        if down {
            self.keys.insert(hid);
        } else if !self.keys.remove(&hid) {
            return;
        }
        let mut f = self.flags();
        match code {
            0x7B..=0x7E => f |= kCGEventFlagMaskNumericPad | kCGEventFlagMaskSecondaryFn,
            0x72 | 0x73 | 0x74 | 0x75 | 0x77 | 0x79 => f |= kCGEventFlagMaskSecondaryFn,
            0x7A | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6D | 0x67 | 0x6F | 0x69 | 0x6B | 0x71 | 0x6A
            | 0x40 | 0x4F | 0x50 | 0x5A => f |= kCGEventFlagMaskSecondaryFn,
            0x41 | 0x43 | 0x45 | 0x47 | 0x4B | 0x4C | 0x4E | 0x51..=0x59 | 0x5B | 0x5C => f |= kCGEventFlagMaskNumericPad,
            _ => {}
        }
        unsafe { self.post_key(code, if down { 10 } else { 11 }, f, down, repeat) };
    }

    /// Volume / play keys go through NX system-defined events, like real media keys.
    fn media(&mut self, hid: u16, down: bool) {
        let ty: i64 = match hid {
            MEDIA_VOL_UP => 0,
            MEDIA_VOL_DOWN => 1,
            MEDIA_MUTE => 7,
            MEDIA_PLAY_PAUSE => 16,
            MEDIA_NEXT => 17,
            MEDIA_PREV => 18,
            _ => return,
        };
        let flags: u64 = if down { 0xa00 } else { 0xb00 };
        let data1: i64 = (ty << 16) | ((if down { 0xa } else { 0xb }) << 8);
        unsafe {
            let ev = msg!(Id; class("NSEvent"),
                "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
                14u64 => u64, CGPoint::default() => CGPoint, flags => u64, 0f64 => f64, 0i64 => i64,
                std::ptr::null_mut::<std::ffi::c_void>() => Id, 8i16 => i16, data1 => i64, -1i64 => i64);
            if !ev.is_null() {
                let cg = msg!(CGEventRef; ev, "CGEvent");
                if !cg.is_null() {
                    CGEventSetIntegerValueField(cg, kCGEventSourceUserData, crate::reverse::MAGIC);
                    CGEventPost(kCGHIDEventTap, cg);
                }
            }
        }
    }

    pub fn release_all(&mut self) {
        let was = self.active;
        self.active = true;
        for k in self.keys.clone() {
            self.key(k, false, false);
        }
        for m in self.mods.clone() {
            self.key(m, false, false);
        }
        for b in 1..=5u8 {
            if self.buttons & (1 << (b - 1)) != 0 {
                self.button(b, false);
            }
        }
        self.keys.clear();
        self.mods.clear();
        self.buttons = 0;
        self.swallow_up = 0;
        self.active = was;
    }

    /// For the confine tap: is this point on a display that shows Windows?
    pub fn hidden_rects(&self) -> Vec<Rect> {
        if self.visible.is_empty() {
            return Vec::new();
        }
        self.displays.iter().filter(|d| !self.visible.contains(&d.key)).map(|d| d.rect).collect()
    }

    /// (key, rect, shows the Mac) of every Mac display.
    pub fn display_list(&self) -> Vec<(String, Rect, bool)> {
        self.displays
            .iter()
            .map(|d| (d.key.clone(), d.rect, self.visible.is_empty() || self.visible.contains(&d.key)))
            .collect()
    }

    pub fn visible_rects(&self) -> Vec<Rect> {
        self.vis_rects().iter().map(|d| d.rect).collect()
    }
}
