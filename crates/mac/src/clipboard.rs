//! NSPasteboard text.  Read only when control leaves the Mac (no polling).

use crate::ffi::*;
use crate::msg;

unsafe fn pb() -> Id {
    msg!(Id; class("NSPasteboard"), "generalPasteboard")
}

pub fn change_count() -> u64 {
    unsafe { msg!(isize; pb(), "changeCount") as u64 }
}

pub fn get() -> Option<String> {
    unsafe {
        let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
        let s = msg!(Id; pb(), "stringForType:", nsstring("public.utf8-plain-text") => Id);
        let r = from_nsstring(s);
        msg!((); pool, "drain");
        r
    }
}

pub fn set(text: &str) {
    unsafe {
        let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
        let p = pb();
        msg!(isize; p, "clearContents");
        msg!(bool; p, "setString:forType:", nsstring(text) => Id, nsstring("public.utf8-plain-text") => Id);
        msg!((); pool, "drain");
    }
}
