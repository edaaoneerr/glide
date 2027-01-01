//! glide-core: platform independent pieces of the KVM.
//!
//! * `layout`  – physical monitor model and cursor routing (the "dynamic" part)
//! * `config`  – TOML configuration shared by both platforms
//! * `proto`   – wire messages between the Windows host and the macOS agent
//! * `net`     – authenticated + encrypted transport (Noise NNpsk0 over TCP)
//! * `keymap`  – Windows scancode / VK  <->  USB HID usage  <->  macOS keycode
//! * `hotkey`  – hotkey string parsing ("Ctrl+Alt+F1", "XButton2")
//! * `logger`  – tiny rotating file logger (no dependencies, no telemetry)

pub mod audio;
pub mod clip;
pub mod config;
pub mod edid;
pub mod engines;
pub mod hotkey;
pub mod keymap;
pub mod layout;
pub mod logger;
pub mod net;
pub mod prefs;
pub mod releases;
pub mod proto;

/// CI stamps builds (tag "v0.2.0" -> "0.2.0", else 0.1.<run number>);
/// local builds use the crate version.
pub const VERSION: &str = match option_env!("GLIDE_VERSION") {
    Some(v) => strip_v(v),
    None => env!("CARGO_PKG_VERSION"),
};

const fn strip_v(s: &str) -> &str {
    let b = s.as_bytes();
    if !b.is_empty() && b[0] == b'v' {
        match std::str::from_utf8(b.split_at(1).1) {
            Ok(x) => x,
            Err(_) => s,
        }
    } else {
        s
    }
}

/// True if version `a` is newer than `b` ("0.1.12" > "0.1.9").
pub fn version_newer(a: &str, b: &str) -> bool {
    let p = |s: &str| -> Vec<u64> { s.trim_start_matches('v').split('.').map(|x| x.parse().unwrap_or(0)).collect() };
    p(a) > p(b)
}
pub const PROTOCOL_VERSION: u32 = 2;
pub const DEFAULT_PORT: u16 = 24810;

#[cfg(test)]
mod version_tests {
    #[test]
    fn newer() {
        assert!(super::version_newer("v0.1.12", "0.1.9"));
        assert!(!super::version_newer("0.1.9", "0.1.9"));
        assert!(!super::version_newer("0.1.8", "0.1.10"));
        assert!(super::version_newer("0.2.0", "0.1.25"));
        assert_eq!(super::strip_v("v0.2.0"), "0.2.0");
        assert_eq!(super::strip_v("0.1.30"), "0.1.30");
    }
}
