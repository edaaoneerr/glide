//! Rich clipboard (images) transferred in small chunks so a large picture
//! never stalls mouse/keyboard traffic on the same connection.

use serde::{Deserialize, Serialize};

/// Chunk size: small enough that one chunk on Wi-Fi takes ~1-2 ms.
pub const CHUNK: usize = 16 * 1024;
/// Largest clipboard payload accepted (after encoding).
pub const MAX_CLIP: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipData {
    pub text: Option<String>,
    /// PNG file bytes.
    pub png: Option<Vec<u8>>,
    /// BMP file bytes (with BITMAPFILEHEADER).
    pub bmp: Option<Vec<u8>>,
}

impl ClipData {
    pub fn has_image(&self) -> bool {
        self.png.is_some() || self.bmp.is_some()
    }
    pub fn size(&self) -> usize {
        self.text.as_ref().map_or(0, |t| t.len())
            + self.png.as_ref().map_or(0, |v| v.len())
            + self.bmp.as_ref().map_or(0, |v| v.len())
    }
}

/// Encode and split into (last, bytes) chunks.
pub fn split(d: &ClipData) -> Option<Vec<(bool, Vec<u8>)>> {
    let bytes = postcard::to_allocvec(d).ok()?;
    if bytes.len() > MAX_CLIP {
        return None;
    }
    let n = bytes.len().div_ceil(CHUNK).max(1);
    Some(
        bytes
            .chunks(CHUNK)
            .enumerate()
            .map(|(i, c)| (i + 1 == n, c.to_vec()))
            .collect(),
    )
}

/// Reassembles chunks; a new transfer id discards an unfinished one.
#[derive(Default)]
pub struct Assembler {
    id: u32,
    buf: Vec<u8>,
}

impl Assembler {
    pub fn push(&mut self, id: u32, last: bool, data: &[u8]) -> Option<ClipData> {
        if id != self.id {
            self.id = id;
            self.buf.clear();
        }
        if self.buf.len() + data.len() > MAX_CLIP {
            self.buf = Vec::new();
            return None;
        }
        self.buf.extend_from_slice(data);
        if !last {
            return None;
        }
        let out = postcard::from_bytes(&self.buf).ok();
        self.buf = Vec::new();
        out
    }
}

/// Build a BMP file from a packed DIB (BITMAPINFOHEADER/V4/V5 + optional
/// masks/colour table + pixels), as found in CF_DIB / CF_DIBV5.
pub fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let hsize = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?) as usize;
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?) as usize;
    let mut off = hsize;
    if hsize == 40 && (compression == 3 || compression == 6) {
        off += if compression == 6 { 16 } else { 12 };
    }
    let colours = if clr_used > 0 { clr_used } else if bpp <= 8 { 1 << bpp } else { 0 };
    off += colours * 4;
    if off > dib.len() {
        return None;
    }
    let total = 14 + dib.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&((14 + off) as u32).to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

/// Strip the BITMAPFILEHEADER; returns (packed DIB, header size).
pub fn bmp_to_dib(bmp: &[u8]) -> Option<(&[u8], u32)> {
    if bmp.len() < 54 || &bmp[0..2] != b"BM" {
        return None;
    }
    let dib = &bmp[14..];
    let hsize = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    Some((dib, hsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_chunks() {
        let d = ClipData { text: Some("ğüşİ".into()), png: Some(vec![7u8; 100_000]), bmp: None };
        let parts = split(&d).unwrap();
        assert!(parts.len() > 1);
        let mut a = Assembler::default();
        let mut got = None;
        for (last, c) in &parts {
            got = a.push(5, *last, c);
        }
        assert_eq!(got, Some(d));
    }

    #[test]
    fn new_id_discards_partial() {
        let d = ClipData { text: Some("x".into()), ..Default::default() };
        let parts = split(&d).unwrap();
        let mut a = Assembler::default();
        assert!(a.push(1, false, &[1, 2, 3]).is_none());
        assert_eq!(a.push(2, true, &parts[0].1), Some(d));
    }

    #[test]
    fn dib_bmp() {
        // 1x1 32bpp BITMAPINFOHEADER, BI_RGB
        let mut dib = vec![0u8; 44];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 32;
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        let (d2, h) = bmp_to_dib(&bmp).unwrap();
        assert_eq!(h, 40);
        assert_eq!(d2, &dib[..]);
    }
}
