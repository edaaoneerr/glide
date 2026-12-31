//! Reads which external monitors got a display engine (see
//! `glide_core::engines`) and can free one by turning the monitor that holds
//! two off and on again in software.
//!
//! The registry keys and `CGSConfigureDisplayEnabled` are not documented by
//! Apple: when one is missing we do nothing.

use crate::displays;
use crate::ffi::*;
use glide_core::engines::{starved, Mapping, Port, Starved};
use glide_core::{info, warn};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(port: u32, matching: *mut c_void, it: *mut u32) -> i32;
    fn IOIteratorNext(it: u32) -> u32;
    fn IOObjectRelease(o: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(e: u32, key: CFTypeRef, alloc: *const c_void, opts: u32) -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFStringCreateWithCString(alloc: *const c_void, s: *const c_char, enc: u32) -> CFTypeRef;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, len: isize, enc: u32) -> u8;
    fn CFNumberGetValue(n: CFTypeRef, ty: isize, out: *mut c_void) -> u8;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(d: CFTypeRef, k: CFTypeRef) -> CFTypeRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGRestorePermanentDisplayConfiguration();
}

extern "C" {
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

const UTF8: u32 = 0x0800_0100;

/// An owned CF object.
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn cfstr(s: &str) -> Cf {
    let c = CString::new(s).unwrap();
    Cf(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
}

unsafe fn as_i64(v: CFTypeRef) -> Option<i64> {
    if v.is_null() || CFGetTypeID(v) != CFNumberGetTypeID() {
        return None;
    }
    let mut n = 0i64;
    // kCFNumberSInt64Type
    (CFNumberGetValue(v, 4, &mut n as *mut i64 as *mut c_void) != 0).then_some(n)
}

unsafe fn as_string(v: CFTypeRef) -> Option<String> {
    if v.is_null() || CFGetTypeID(v) != CFStringGetTypeID() {
        return None;
    }
    let mut buf = [0 as c_char; 256];
    (CFStringGetCString(v, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0)
        .then(|| CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
}

fn prop(entry: u32, key: &str) -> Cf {
    let k = cfstr(key);
    Cf(unsafe { IORegistryEntryCreateCFProperty(entry, k.0, std::ptr::null(), 0) })
}

fn each_service(class: &str, mut f: impl FnMut(u32)) {
    let c = CString::new(class).unwrap();
    unsafe {
        let mut it = 0u32;
        if IOServiceGetMatchingServices(0, IOServiceMatching(c.as_ptr()), &mut it) != 0 {
            return;
        }
        loop {
            let o = IOIteratorNext(it);
            if o == 0 {
                break;
            }
            f(o);
            IOObjectRelease(o);
        }
        IOObjectRelease(it);
    }
}

pub fn read() -> (Vec<Port>, Vec<Mapping>) {
    let mut ports = Vec::new();
    each_service("IOPortTransportStateDisplayPort", |e| unsafe {
        let num = |k: &str| as_i64(prop(e, k).0).unwrap_or(-1);
        let act = prop(e, "Active");
        ports.push(Port {
            name: as_string(prop(e, "TransportDescription").0).unwrap_or_default(),
            active: !act.0.is_null() && CFGetTypeID(act.0) == CFBooleanGetTypeID() && CFBooleanGetValue(act.0) != 0,
            hpd: num("HPD_State"),
            sinks: num("SinkCount"),
            lanes: num("LaneCount"),
        });
    });
    let mut maps = Vec::new();
    each_service("AppleDisplayConnectionManager", |e| unsafe {
        let list = prop(e, "ConnectionMapping");
        if list.0.is_null() || CFGetTypeID(list.0) != CFArrayGetTypeID() {
            return;
        }
        for i in 0..CFArrayGetCount(list.0) {
            let d = CFArrayGetValueAtIndex(list.0, i);
            if d.is_null() || CFGetTypeID(d) != CFDictionaryGetTypeID() {
                continue;
            }
            // Borrowed from the array: not released here.
            let get = |k: &str| CFDictionaryGetValue(d, cfstr(k).0);
            let Some(product_id) = as_i64(get("ProductID")) else { continue };
            let p = get("PipeIDs");
            let pipes = if p.is_null() {
                None
            } else if CFGetTypeID(p) == CFArrayGetTypeID() {
                Some(CFArrayGetCount(p) as usize)
            } else {
                continue; // not the format we know
            };
            maps.push(Mapping { product: as_string(get("ProductName")).unwrap_or_default(), product_id, pipes });
        }
    });
    (ports, maps)
}

pub fn report() -> String {
    use std::fmt::Write;
    let (ports, maps) = read();
    let mut s = String::new();
    for p in &ports {
        let _ = writeln!(s, "port {} active {} hpd {} sinks {} lanes {}", p.name, p.active, p.hpd, p.sinks, p.lanes);
    }
    for m in &maps {
        let _ = writeln!(s, "monitor {} model {} engines {:?}", m.product, m.model(), m.pipes);
    }
    let _ = writeln!(s, "without an engine: {:?}", starved(&ports, &maps).map(|x| x.dark.product));
    s
}

static REPAIRING: AtomicBool = AtomicBool::new(false);

/// While true the display list is in flux on purpose: don't move the main
/// display and don't report the list to Windows.
pub fn repairing() -> bool {
    REPAIRING.load(Ordering::Relaxed)
}

fn set_enabled(id: CGDirectDisplayID, on: bool) -> Result<(), String> {
    type Enable = unsafe extern "C" fn(*mut c_void, CGDirectDisplayID, bool) -> i32;
    unsafe {
        // RTLD_DEFAULT
        let f = dlsym(-2isize as *mut c_void, c"CGSConfigureDisplayEnabled".as_ptr());
        if f.is_null() {
            return Err("CGSConfigureDisplayEnabled is missing on this macOS".into());
        }
        let f: Enable = std::mem::transmute(f);
        let mut cfg = std::ptr::null_mut();
        let e = CGBeginDisplayConfiguration(&mut cfg);
        if e != 0 {
            return Err(format!("begin: {e}"));
        }
        let e = f(cfg, id, on);
        if e != 0 {
            CGCancelDisplayConfiguration(cfg);
            return Err(format!("enable {on}: {e}"));
        }
        // kCGConfigureForAppOnly: macOS undoes it by itself if we exit.
        match CGCompleteDisplayConfiguration(cfg, 0) {
            0 => Ok(()),
            e => Err(format!("complete: {e}")),
        }
    }
}

fn wait_for(max: Duration, mut ok: impl FnMut() -> bool) -> Option<Duration> {
    let t = Instant::now();
    while t.elapsed() < max {
        if ok() {
            return Some(t.elapsed());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Turn the monitor holding two engines off until the dark one has a picture,
/// then on again.  One attempt; the monitor is always turned back on.
pub fn repair(s: &Starved) -> Result<String, String> {
    let active = displays::enumerate();
    let holders: Vec<_> =
        active.iter().filter(|d| !d.os.builtin && unsafe { CGDisplayModelNumber(d.id) } == s.holder.model()).collect();
    let [holder] = holders[..] else {
        return Err(format!("{} not found once among the displays", s.holder.product));
    };
    // With the lid closed this would leave the Mac without any display, and
    // it may go to sleep.
    if active.len() < 2 {
        return Err("no other display is on (lid closed)".into());
    }
    if REPAIRING.swap(true, Ordering::SeqCst) {
        return Err("already running".into());
    }
    let id = holder.id;
    let has_engine = |model: u32| read().1.iter().any(|m| m.model() == model && m.pipes.is_some());
    let is_active = || displays::enumerate().iter().any(|d| d.id == id);

    let off = set_enabled(id, false);
    let lit = off.is_ok().then(|| wait_for(Duration::from_secs(8), || has_engine(s.dark.model()))).flatten();
    let mut back = None;
    for _ in 0..3 {
        if let Err(e) = set_enabled(id, true) {
            warn!("engines: turning {} on: {e}", s.holder.product);
        }
        back = wait_for(Duration::from_secs(4), is_active);
        if back.is_some() {
            break;
        }
    }
    if back.is_none() {
        unsafe { CGRestorePermanentDisplayConfiguration() };
        back = wait_for(Duration::from_secs(5), is_active);
    }
    REPAIRING.store(false, Ordering::SeqCst);
    off?;
    match (lit, back) {
        (Some(l), Some(b)) if has_engine(s.dark.model()) => {
            Ok(format!("{} got an engine after {l:.1?}, {} back after {b:.1?}", s.dark.product, s.holder.product))
        }
        (_, None) => Err(format!("{} did not come back", s.holder.product)),
        _ => Err(format!("{} still has no engine", s.dark.product)),
    }
}

/// The holder/dark pair already reported on this connection (0 = none).
static SEEN: AtomicU32 = AtomicU32::new(0);
static COUNT: AtomicU32 = AtomicU32::new(0);

/// Called once a second while the displays are awake.  For now it only
/// writes to the log: the repair is not proven on hardware yet.
pub fn tick() {
    if repairing() {
        return;
    }
    let (ports, maps) = read();
    let Some(s) = starved(&ports, &maps) else {
        COUNT.store(0, Ordering::Relaxed);
        SEEN.store(0, Ordering::Relaxed);
        return;
    };
    // A normal connection passes through this state for about a second.
    if COUNT.fetch_add(1, Ordering::Relaxed) < 5 {
        return;
    }
    let pair = s.dark.model() << 16 | s.holder.model();
    if SEEN.swap(pair, Ordering::Relaxed) != pair {
        info!("engines: {} is connected but dark, {} holds both display engines", s.dark.product, s.holder.product);
    }
}

/// `--free-engine`: one repair by hand, for a trial.
pub fn repair_now() -> Result<String, String> {
    let (ports, maps) = read();
    let s = starved(&ports, &maps).ok_or("no monitor is waiting for an engine, nothing done")?;
    repair(&s)
}
