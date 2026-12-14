//! Raw FFI to CoreGraphics, CoreFoundation, Carbon hotkeys and the
//! Objective-C runtime.  No binding crates: fewer dependencies, nothing that
//! can drift between versions.
#![allow(non_upper_case_globals, non_snake_case, dead_code)]

use std::ffi::{c_char, c_void, CString};

pub type Id = *mut c_void;
pub type Sel = *mut c_void;
pub type CGDirectDisplayID = u32;
pub type CGEventRef = *mut c_void;
pub type CGEventSourceRef = *mut c_void;
pub type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

// CGEventType
pub const kCGEventLeftMouseDown: u32 = 1;
pub const kCGEventLeftMouseUp: u32 = 2;
pub const kCGEventRightMouseDown: u32 = 3;
pub const kCGEventRightMouseUp: u32 = 4;
pub const kCGEventMouseMoved: u32 = 5;
pub const kCGEventLeftMouseDragged: u32 = 6;
pub const kCGEventRightMouseDragged: u32 = 7;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGEventKeyUp: u32 = 11;
pub const kCGEventFlagsChanged: u32 = 12;
pub const kCGEventScrollWheel: u32 = 22;
pub const kCGEventOtherMouseDown: u32 = 25;
pub const kCGEventOtherMouseUp: u32 = 26;
pub const kCGEventOtherMouseDragged: u32 = 27;

// CGEventField
pub const kCGMouseEventNumber: u32 = 0;
pub const kCGMouseEventClickState: u32 = 1;
pub const kCGMouseEventButtonNumber: u32 = 3;
pub const kCGMouseEventDeltaX: u32 = 4;
pub const kCGMouseEventDeltaY: u32 = 5;
pub const kCGKeyboardEventAutorepeat: u32 = 8;
pub const kCGKeyboardEventKeyboardType: u32 = 10;
pub const kCGScrollWheelEventIsContinuous: u32 = 88;

// CGEventFlags
pub const kCGEventFlagMaskAlphaShift: u64 = 0x0001_0000;
pub const kCGEventFlagMaskShift: u64 = 0x0002_0000;
pub const kCGEventFlagMaskControl: u64 = 0x0004_0000;
pub const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
pub const kCGEventFlagMaskCommand: u64 = 0x0010_0000;
pub const kCGEventFlagMaskNumericPad: u64 = 0x0020_0000;
pub const kCGEventFlagMaskSecondaryFn: u64 = 0x0080_0000;
pub const kCGEventFlagMaskNonCoalesced: u64 = 0x0000_0100;
// device dependent (IOLLEvent.h)
pub const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
pub const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
pub const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
pub const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
pub const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
pub const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
pub const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
pub const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

pub const kCGHIDEventTap: u32 = 0;
pub const kCGSessionEventTap: u32 = 1;
pub const kCGEventSourceStateHIDSystemState: i32 = 1;
pub const kCGScrollEventUnitPixel: u32 = 0;
pub const kCGScrollEventUnitLine: u32 = 1;
pub const kCGHeadInsertEventTap: u32 = 0;
pub const kCGEventTapOptionListenOnly: u32 = 1;
pub const kCGEventTapOptionDefault: u32 = 0;
/// CGEventField kCGEventSourceUserData: stamped on events we post.
pub const kCGEventSourceUserData: u32 = 42;

pub type CGEventTapCallBack = unsafe extern "C" fn(proxy: *mut c_void, ty: u32, event: CGEventRef, user: *mut c_void) -> CGEventRef;
pub type CGDisplayReconfigurationCallBack = unsafe extern "C" fn(display: CGDirectDisplayID, flags: u32, user: *mut c_void);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGGetActiveDisplayList(max: u32, displays: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    pub fn CGDisplayBounds(d: CGDirectDisplayID) -> CGRect;
    pub fn CGDisplayVendorNumber(d: CGDirectDisplayID) -> u32;
    pub fn CGDisplayModelNumber(d: CGDirectDisplayID) -> u32;
    pub fn CGDisplaySerialNumber(d: CGDirectDisplayID) -> u32;
    pub fn CGDisplayIsBuiltin(d: CGDirectDisplayID) -> u32;
    pub fn CGDisplayMirrorsDisplay(d: CGDirectDisplayID) -> CGDirectDisplayID;
    pub fn CGDisplayPixelsWide(d: CGDirectDisplayID) -> usize;
    pub fn CGMainDisplayID() -> CGDirectDisplayID;
    pub fn CGDisplayShowCursor(d: CGDirectDisplayID) -> i32;
    pub fn CGDisplayHideCursor(d: CGDirectDisplayID) -> i32;
    pub fn CGCursorIsVisible() -> u32;
    pub fn CGDisplayRegisterReconfigurationCallback(cb: CGDisplayReconfigurationCallBack, user: *mut c_void) -> i32;
    pub fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
    pub fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
    pub fn CGConfigureDisplayOrigin(config: *mut c_void, d: CGDirectDisplayID, x: i32, y: i32) -> i32;
    pub fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
    pub fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    pub fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;

    pub fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    pub fn CGEventSourceSetLocalEventsSuppressionInterval(src: CGEventSourceRef, seconds: f64);
    pub fn CGEventCreate(src: CGEventSourceRef) -> CGEventRef;
    pub fn CGEventGetLocation(e: CGEventRef) -> CGPoint;
    pub fn CGEventCreateMouseEvent(src: CGEventSourceRef, ty: u32, p: CGPoint, button: u32) -> CGEventRef;
    pub fn CGEventCreateKeyboardEvent(src: CGEventSourceRef, key: u16, down: bool) -> CGEventRef;
    pub fn CGEventCreateScrollWheelEvent2(src: CGEventSourceRef, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
    pub fn CGEventSetType(e: CGEventRef, ty: u32);
    pub fn CGEventSetFlags(e: CGEventRef, f: u64);
    pub fn CGEventSetIntegerValueField(e: CGEventRef, field: u32, v: i64);
    pub fn CGEventGetIntegerValueField(e: CGEventRef, field: u32) -> i64;
    pub fn CGEventGetDoubleValueField(e: CGEventRef, field: u32) -> f64;
    pub fn CGEventGetFlags(e: CGEventRef) -> u64;
    pub fn CGEventPost(tap: u32, e: CGEventRef);
    pub fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: CGEventTapCallBack, user: *mut c_void) -> *mut c_void;
    pub fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    pub fn CGPreflightPostEventAccess() -> bool;
    pub fn CGRequestPostEventAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
    pub fn CFRunLoopGetMain() -> *mut c_void;
    pub fn CFRunLoopGetCurrent() -> *mut c_void;
    pub fn CFRunLoopRun();
    pub fn CFRunLoopAddSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    pub fn CFRunLoopRemoveSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    pub static kCFRunLoopCommonModes: *const c_void;
    pub static kCFBooleanTrue: *const c_void;
    pub fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        n: isize,
        kcb: *const c_void,
        vcb: *const c_void,
    ) -> *const c_void;
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    pub static kAXTrustedCheckOptionPrompt: *const c_void;
}

// Carbon hot keys (no permission needed).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EventHotKeyID {
    pub signature: u32,
    pub id: u32,
}
#[repr(C)]
pub struct EventTypeSpec {
    pub event_class: u32,
    pub event_kind: u32,
}
pub type EventHandlerUPP = unsafe extern "C" fn(next: *mut c_void, event: *mut c_void, user: *mut c_void) -> i32;
pub const cmdKey: u32 = 0x100;
pub const shiftKey: u32 = 0x200;
pub const optionKey: u32 = 0x800;
pub const controlKey: u32 = 0x1000;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    pub fn GetApplicationEventTarget() -> *mut c_void;
    pub fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandlerUPP,
        n: u32,
        list: *const EventTypeSpec,
        user: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn RegisterEventHotKey(code: u32, mods: u32, id: EventHotKeyID, target: *mut c_void, opts: u32, out: *mut *mut c_void) -> i32;
    pub fn UnregisterEventHotKey(r: *mut c_void) -> i32;
    pub fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        ty: u32,
        out_ty: *mut u32,
        size: usize,
        out_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

// libdispatch: run a closure on the main thread (event driven UI updates).
extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(q: *const c_void, ctx: *mut c_void, f: unsafe extern "C" fn(*mut c_void));
    pub fn pthread_set_qos_class_self_np(qos: u32, prio: i32) -> i32;
}

pub fn on_main(f: Box<dyn FnOnce() + Send>) {
    unsafe extern "C" fn tramp(ctx: *mut c_void) {
        let f: Box<Box<dyn FnOnce() + Send>> = Box::from_raw(ctx as *mut _);
        f();
    }
    let b: Box<Box<dyn FnOnce() + Send>> = Box::new(f);
    unsafe { dispatch_async_f(&_dispatch_main_q as *const c_void, Box::into_raw(b) as *mut c_void, tramp) }
}

// ----------------------------------------------------------- objc runtime --

#[link(name = "objc")]
extern "C" {
    pub fn objc_getClass(name: *const c_char) -> Id;
    pub fn sel_registerName(name: *const c_char) -> Sel;
    pub fn objc_msgSend();
    pub fn objc_allocateClassPair(sup: Id, name: *const c_char, extra: usize) -> Id;
    pub fn objc_registerClassPair(cls: Id);
    pub fn class_addMethod(cls: Id, sel: Sel, imp: *const c_void, types: *const c_char) -> bool;
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "Foundation", kind = "framework")]
extern "C" {}

pub fn class(name: &str) -> Id {
    let c = CString::new(name).unwrap();
    unsafe { objc_getClass(c.as_ptr()) }
}

pub fn sel(name: &str) -> Sel {
    let c = CString::new(name).unwrap();
    unsafe { sel_registerName(c.as_ptr()) }
}

/// Typed objc_msgSend: `msg!(RetType; obj, "selector:", arg => ArgType, ...)`
#[macro_export]
macro_rules! msg {
    ($ret:ty; $obj:expr, $sel:expr $(, $a:expr => $t:ty)* $(,)?) => {{
        #[allow(clippy::missing_transmute_annotations)]
        let f: unsafe extern "C" fn($crate::ffi::Id, $crate::ffi::Sel $(, $t)*) -> $ret =
            std::mem::transmute($crate::ffi::objc_msgSend as *const ());
        f($obj as $crate::ffi::Id, $crate::ffi::sel($sel) $(, $a)*)
    }};
}

#[cfg(target_arch = "x86_64")]
#[link(name = "objc")]
extern "C" {
    fn objc_msgSend_stret();
}

/// Call a getter that returns an NSRect/CGRect (x86_64 needs the _stret
/// variant for structs this large; arm64 does not).
pub unsafe fn msg_rect(obj: Id, selector: &str) -> CGRect {
    #[cfg(target_arch = "x86_64")]
    {
        let f: unsafe extern "C" fn(*mut CGRect, Id, Sel) = std::mem::transmute(objc_msgSend_stret as *const ());
        let mut r = CGRect::default();
        f(&mut r, obj, sel(selector));
        r
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let f: unsafe extern "C" fn(Id, Sel) -> CGRect = std::mem::transmute(objc_msgSend as *const ());
        f(obj, sel(selector))
    }
}

pub unsafe fn nsstring(s: &str) -> Id {
    let ns = msg!(Id; class("NSString"), "alloc");
    let ns = msg!(Id; ns, "initWithBytes:length:encoding:", s.as_ptr() => *const u8, s.len() => usize, 4usize => usize);
    msg!(Id; ns, "autorelease")
}

pub unsafe fn from_nsstring(s: Id) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let p = msg!(*const c_char; s, "UTF8String");
    if p.is_null() {
        return None;
    }
    Some(std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
}
