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

/// Does configured id `want` match a key?  `want` may list alternatives
/// separated by '|': a monitor reports a different EDID product code on each
/// input (LG: GSM5CEC on the Windows input, GSM5CEB on the Mac input).
pub fn key_matches(want: &str, key: &str) -> bool {
    want.split('|').any(|w| !w.trim().is_empty() && key_matches_one(w, key))
}

fn key_matches_one(want: &str, key: &str) -> bool {
    let want = want.trim().to_ascii_uppercase();
    let key = key.to_ascii_uppercase();
    if want.contains('#') {
        want == key
    } else {
        key == want || key.starts_with(&(want.clone() + "#"))
    }
}

/// Split "GSM5CEB#634208" into ("GSM", 0x5CEB).
pub fn parse_key(key: &str) -> Option<(String, u16)> {
    let base = key.split('#').next()?;
    if base.len() != 7 {
        return None;
    }
    let (v, p) = base.split_at(3);
    if !v.chars().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    Some((v.to_string(), u16::from_str_radix(p, 16).ok()?))
}

/// Is `key` probably the same physical monitor as configured `want`, seen
/// through another input (same manufacturer, product code within ±3)?
pub fn near_match(want: &str, key: &str) -> bool {
    let Some((kv, kp)) = parse_key(key) else { return false };
    want.split('|').filter_map(|w| parse_key(w.trim())).any(|(v, p)| v == kv && p != kp && p.abs_diff(kp) <= 3)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn per_input_product_codes() {
        assert!(key_matches("GSM5CEC|GSM5CEB", "GSM5CEB#634208"));
        assert!(key_matches("AUS2723|AUS2722", "AUS2723"));
        assert!(!key_matches("GSM5CEC", "GSM5CEB#634208"));
        assert!(near_match("GSM5CEC", "GSM5CEB#634208"));
        assert!(near_match("AUS2723", "AUS2722#16843009"));
        assert!(!near_match("AUS2723", "GSM5CEB"));
        assert!(!near_match("AUS2723", "AUS2723"));
        assert!(!near_match("GSM5CEC", "APPA05C#1"));
    }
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
