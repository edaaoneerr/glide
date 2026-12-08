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

const IMAGE_TYPES: [&str; 2] = ["public.png", "public.tiff"];

unsafe fn nsdata_bytes(d: Id) -> Option<Vec<u8>> {
    if d.is_null() {
        return None;
    }
    let n = msg!(usize; d, "length");
    let p = msg!(*const u8; d, "bytes");
    if p.is_null() || n == 0 {
        return None;
    }
    Some(std::slice::from_raw_parts(p, n).to_vec())
}

unsafe fn nsdata(v: &[u8]) -> Id {
    msg!(Id; class("NSData"), "dataWithBytes:length:", v.as_ptr() => *const u8, v.len() => usize)
}

/// NSBitmapImageRep -> file bytes (4 = PNG, 1 = BMP).
unsafe fn rep_bytes(rep: Id, kind: usize) -> Option<Vec<u8>> {
    let props = msg!(Id; class("NSDictionary"), "dictionary");
    nsdata_bytes(msg!(Id; rep, "representationUsingType:properties:", kind => usize, props => Id))
}

/// Image on the pasteboard (plus its text, if any).  Only when the image is
/// the preferred representation, so copying styled text from an editor that
/// also offers a picture preview still transfers as text.
pub fn get_rich() -> Option<monkvm_core::clip::ClipData> {
    unsafe {
        let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
        let r = (|| {
            let p = pb();
            let types = msg!(Id; p, "types");
            if types.is_null() || msg!(usize; types, "count") == 0 {
                return None;
            }
            let first = from_nsstring(msg!(Id; types, "objectAtIndex:", 0usize => usize)).unwrap_or_default();
            let text = from_nsstring(msg!(Id; p, "stringForType:", nsstring("public.utf8-plain-text") => Id));
            let first_is_image = IMAGE_TYPES.contains(&first.as_str()) || first.starts_with("public.jpeg");
            if text.is_some() && !first_is_image {
                return None;
            }
            let mut png = nsdata_bytes(msg!(Id; p, "dataForType:", nsstring("public.png") => Id));
            let src = match &png {
                Some(v) => nsdata(v),
                None => msg!(Id; p, "dataForType:", nsstring("public.tiff") => Id),
            };
            if src.is_null() {
                return None;
            }
            let rep = msg!(Id; class("NSBitmapImageRep"), "imageRepWithData:", src => Id);
            if rep.is_null() {
                return None;
            }
            if png.is_none() {
                png = rep_bytes(rep, 4);
            }
            let bmp = rep_bytes(rep, 1);
            let d = monkvm_core::clip::ClipData { text, png, bmp };
            d.has_image().then_some(d)
        })();
        msg!((); pool, "drain");
        r
    }
}

pub fn set_rich(d: &monkvm_core::clip::ClipData) {
    unsafe {
        let pool = msg!(Id; msg!(Id; class("NSAutoreleasePool"), "alloc"), "init");
        let p = pb();
        msg!(isize; p, "clearContents");
        let src = d.png.as_deref().or(d.bmp.as_deref()).map(|v| nsdata(v));
        if let Some(png) = &d.png {
            msg!(bool; p, "setData:forType:", nsdata(png) => Id, nsstring("public.png") => Id);
        }
        if let Some(src) = src {
            let rep = msg!(Id; class("NSBitmapImageRep"), "imageRepWithData:", src => Id);
            if !rep.is_null() {
                let tiff = msg!(Id; rep, "TIFFRepresentation");
                if !tiff.is_null() {
                    msg!(bool; p, "setData:forType:", tiff => Id, nsstring("public.tiff") => Id);
                }
            }
        }
        if let Some(t) = &d.text {
            msg!(bool; p, "setString:forType:", nsstring(t) => Id, nsstring("public.utf8-plain-text") => Id);
        }
        msg!((); pool, "drain");
    }
}
