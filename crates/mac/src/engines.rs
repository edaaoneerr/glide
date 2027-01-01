//! Keeps one fast monitor from taking both display engines of the Mac (see
//! `glide_core::engines`): macOS gets that monitor's EDID without the modes
//! that need two.
//!
//! The limit is gone after a restart, a reconnect and maybe after sleep, so
//! `watch` looks all the time and sets it again when the monitor holds two.
//! Glide quitting does not undo it.
//!
//! The registry keys and the `IOAVService` calls are not documented by Apple:
//! when one is missing we do nothing.

use crate::ffi::*;
use glide_core::engines::{one_engine_edid, starved, Keeper, Mapping, Port, Step};
use glide_core::{info, warn};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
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
    fn CFDataGetTypeID() -> usize;
    fn CFDataCreate(alloc: *const c_void, bytes: *const u8, len: isize) -> CFTypeRef;
    fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
    fn CFDataGetLength(d: CFTypeRef) -> isize;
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

// --------------------------------------------------------- the limit --

type Create = unsafe extern "C" fn(*const c_void, u32) -> CFTypeRef;
type CopyEdid = unsafe extern "C" fn(CFTypeRef, *mut CFTypeRef) -> i32;
type SetEdid = unsafe extern "C" fn(CFTypeRef, u32, CFTypeRef) -> i32;

struct Calls {
    create: Create,
    copy: CopyEdid,
    set: SetEdid,
}

fn calls() -> Option<Calls> {
    let f = |n: &CStr| {
        // RTLD_DEFAULT
        let p = unsafe { dlsym(-2isize as *mut c_void, n.as_ptr()) };
        (!p.is_null()).then_some(p)
    };
    unsafe {
        Some(Calls {
            create: std::mem::transmute::<*mut c_void, Create>(f(c"IOAVServiceCreateWithService")?),
            copy: std::mem::transmute::<*mut c_void, CopyEdid>(f(c"IOAVServiceCopyEDID")?),
            set: std::mem::transmute::<*mut c_void, SetEdid>(f(c"IOAVServiceSetVirtualEDIDMode")?),
        })
    }
}

/// Run `f` with the one external monitor of this model and the EDID macOS
/// has for it.  Two of the same model: we cannot tell them apart.
fn with_monitor<T>(c: &Calls, model: u32, f: impl FnOnce(CFTypeRef, &[u8]) -> Result<T, String>) -> Result<T, String> {
    let mut found: Vec<(Cf, Vec<u8>)> = Vec::new();
    each_service("DCPAVServiceProxy", |e| unsafe {
        if as_string(prop(e, "Location").0).as_deref() != Some("External") {
            return;
        }
        let av = Cf((c.create)(std::ptr::null(), e));
        if av.0.is_null() {
            return;
        }
        let mut d: CFTypeRef = std::ptr::null();
        let r = (c.copy)(av.0, &mut d);
        let d = Cf(d);
        if r != 0 || d.0.is_null() || CFGetTypeID(d.0) != CFDataGetTypeID() {
            return;
        }
        let b = std::slice::from_raw_parts(CFDataGetBytePtr(d.0), CFDataGetLength(d.0) as usize).to_vec();
        if b.len() >= 128 && u16::from_le_bytes([b[10], b[11]]) as u32 == model {
            found.push((av, b));
        }
    });
    match &found[..] {
        [(av, edid)] => f(av.0, edid),
        l => Err(format!("found {} times", l.len())),
    }
}

fn limit(c: &Calls, model: u32) -> Result<(), String> {
    with_monitor(c, model, |av, edid| {
        let new = one_engine_edid(edid).ok_or("no mode to take out, or an EDID Glide does not know how to change")?;
        let data = Cf(unsafe { CFDataCreate(std::ptr::null(), new.as_ptr(), new.len() as isize) });
        match unsafe { (c.set)(av, 1, data.0) } {
            0 => Ok(()),
            e => Err(format!("{e:#x}")),
        }
    })
}

/// `--engines-reset`: the monitor's own EDID again.
pub fn reset(dir: &Path) -> String {
    let Some(c) = calls() else { return "not possible on this macOS\n".into() };
    let mut s = String::new();
    for model in load(&dir.join(FILE)) {
        let r = with_monitor(&c, model, |av, _| match unsafe { (c.set)(av, 0, std::ptr::null()) } {
            0 => Ok(()),
            e => Err(format!("{e:#x}")),
        });
        s += &format!("model {model}: {r:?}\n");
    }
    s
}

/// Models that once left another monitor dark, one per line.
const FILE: &str = "one-engine.txt";

fn load(p: &Path) -> Vec<u32> {
    let t = std::fs::read_to_string(p).unwrap_or_default();
    t.lines().filter_map(|l| l.split_whitespace().next()?.parse().ok()).collect()
}

fn remember(p: &PathBuf, m: &Mapping) {
    let mut t = std::fs::read_to_string(p).unwrap_or_default();
    t += &format!("{} {}\n", m.model(), m.product);
    if let Err(e) = std::fs::write(p, t) {
        warn!("engines: {}: {e}", p.display());
    }
}

/// Twice a second: the limit has to be back before Windows gives up on a
/// monitor it just switched to the Mac (7 s).
pub fn watch(dir: &Path) {
    let file = dir.join(FILE);
    let Some(c) = calls() else {
        info!("engines: not available on this macOS");
        return;
    };
    let _ = std::thread::Builder::new().name("engines".into()).spawn(move || {
        let mut known = load(&file);
        let mut keeper = Keeper::default();
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if crate::power::displays_asleep() {
                keeper.step(start.elapsed(), false, &[], &[], &known);
                continue;
            }
            let (ports, maps) = read();
            match keeper.step(start.elapsed(), true, &ports, &maps, &known) {
                Step::Nothing => {}
                Step::Learn(m) => {
                    info!("engines: {} holds both display engines and leaves another monitor dark", m.product);
                    remember(&file, &m);
                    known.push(m.model());
                }
                Step::Limit(m) => match limit(&c, m.model()) {
                    Ok(()) => info!("engines: {} limited to the modes one engine can drive", m.product),
                    Err(e) => warn!("engines: {} not limited: {e}", m.product),
                },
            }
        }
    });
}
