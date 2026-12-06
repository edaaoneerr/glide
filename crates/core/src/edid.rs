//! EDID / PnP identifiers.  Both Windows (DisplayConfig) and macOS
//! (CGDisplayVendorNumber/ModelNumber) expose the EDID manufacturer id and
//! product code, so "GSM5CEC" identifies the LG on both computers no matter
//! how either OS numbers its displays.

/// Decode the compressed 3-letter PnP manufacturer id (EDID bytes 8-9, big endian).
pub fn pnp_from_u16(v: u16) -> Option<String> {
    let c = |n: u16| -> Option<char> {
        let n = n & 0x1f;
        if (1..=26).contains(&n) {
            Some((b'A' + n as u8 - 1) as char)
        } else {
            None
        }
    };
    Some([c(v >> 10)?, c(v >> 5)?, c(v)?].iter().collect())
}

/// Windows' DISPLAYCONFIG_TARGET_DEVICE_NAME.edidManufactureId is the raw
/// EDID word read little endian, i.e. byte swapped.  Try both orders and keep
/// the one that decodes to letters.
pub fn pnp_from_windows(v: u16) -> Option<String> {
    pnp_from_u16(v.swap_bytes()).or_else(|| pnp_from_u16(v))
}

/// Stable display key: e.g. "GSM5CEC", optionally followed by "#<serial>".
pub fn display_key(pnp: &str, product: u16, serial: Option<u32>) -> String {
    match serial {
        Some(s) if s != 0 => format!("{}{:04X}#{}", pnp, product, s),
        _ => format!("{}{:04X}", pnp, product),
    }
}

/// Does configured id `want` (e.g. "GSM5CEC" or "GSM5CEC#1234") match a key?
pub fn key_matches(want: &str, key: &str) -> bool {
    let want = want.trim().to_ascii_uppercase();
    let key = key.to_ascii_uppercase();
    if want.contains('#') {
        want == key
    } else {
        key == want || key.starts_with(&(want.clone() + "#"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lg_and_asus() {
        // GSM = 0x1E6D, AUS = 0x06B3
        assert_eq!(pnp_from_u16(0x1E6D).unwrap(), "GSM");
        assert_eq!(pnp_from_u16(0x06B3).unwrap(), "AUS");
        assert_eq!(pnp_from_windows(0x6D1E).unwrap(), "GSM");
        assert_eq!(display_key("GSM", 0x5CEC, None), "GSM5CEC");
        assert!(key_matches("gsm5cec", "GSM5CEC#16843009"));
        assert!(!key_matches("GSM5CEC#1", "GSM5CEC#2"));
        assert!(!key_matches("GSM5CE", "GSM5CEC"));
    }
}
