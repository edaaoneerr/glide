//! Keys posted straight to the HID system, the way a keyboard driver does.
//! Used only on the lock screen (see lock.rs).

use std::ffi::{c_char, c_void};
use std::sync::Mutex;

#[repr(C)]
#[derive(Clone, Copy)]
struct IOGPoint {
    x: i16,
    y: i16,
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
    fn IOServiceOpen(service: u32, task: u32, ty: u32, connect: *mut u32) -> i32;
    fn IOObjectRelease(o: u32) -> i32;
    fn IOHIDPostEvent(connect: u32, ty: u32, at: IOGPoint, data: *const c_void, version: u32, flags: u32, options: u32) -> i32;
}
extern "C" {
    static mach_task_self_: u32;
}

const PARAM_CONNECT: u32 = 1; // kIOHIDParamConnectType
const SET_GLOBAL_FLAGS: u32 = 1; // kIOHIDSetGlobalEventFlags
const FLAGS_CHANGED: u32 = 12;

/// Open connection to the HID system; None = could not be opened.
static CONNECT: Mutex<Option<Option<u32>>> = Mutex::new(None);

fn connect() -> Option<u32> {
    *CONNECT.lock().unwrap().get_or_insert_with(|| unsafe {
        let s = IOServiceGetMatchingService(0, IOServiceMatching(c"IOHIDSystem".as_ptr()));
        if s == 0 {
            return None;
        }
        let mut c = 0u32;
        let r = IOServiceOpen(s, mach_task_self_, PARAM_CONNECT, &mut c);
        IOObjectRelease(s);
        glide_core::info!("hid: open = {r:#x}");
        (r == 0 && c != 0).then_some(c)
    })
}

/// `ty`: 10 key down, 11 key up, 12 modifier changed.  false = not posted.
pub fn key(code: u16, ty: u32, flags: u64, repeat: bool) -> bool {
    let Some(c) = connect() else { return false };
    // NXEventData (48 bytes); for keys: repeat at 2, keyCode at 8.
    let mut data = [0u16; 32];
    data[1] = repeat as u16;
    data[4] = code;
    // Modifiers live in the HID system itself: only their own event sets them.
    let (flags, options) = if ty == FLAGS_CHANGED { (flags as u32, SET_GLOBAL_FLAGS) } else { (0, 0) };
    unsafe { IOHIDPostEvent(c, ty, IOGPoint { x: 0, y: 0 }, data.as_ptr() as _, 2, flags, options) == 0 }
}
