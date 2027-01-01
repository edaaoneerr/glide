//! Which external monitors of a Mac got a display engine.
//!
//! A base Apple chip has two engines for external monitors.  A monitor that
//! *could* run very fast (2560x1440 at 480 Hz) takes both when it connects
//! first, even when it then runs at 240 Hz, and the next monitor stays dark
//! although the Mac sees it.  Choosing a lower rate does not help: macOS goes by
//! what the monitor's EDID offers.  So macOS gets a copy of that EDID without
//! the modes that need two engines (`one_engine_edid`).  Nothing is written to
//! the monitor and the other computer is not involved.
//!
//! This module only decides; reading and applying is in the Mac program.

use std::time::Duration;

/// One `IOPortTransportStateDisplayPort` object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Port {
    pub name: String,
    pub active: bool,
    /// 2 = the monitor asks for a picture; 1 = asleep, off or on another input.
    pub hpd: i64,
    pub sinks: i64,
    pub lanes: i64,
}

/// One entry of `AppleDisplayConnectionManager`'s `ConnectionMapping`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mapping {
    pub product: String,
    /// As stored there: byte-swapped compared to the EDID.
    pub product_id: i64,
    /// Engines held; `None` when the key is absent (no engine).
    pub pipes: Option<usize>,
}

impl Mapping {
    /// The EDID model number (what CGDisplayModelNumber reports).
    pub fn model(&self) -> u32 {
        (self.product_id as u16).swap_bytes() as u32
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Starved {
    pub dark: Mapping,
    pub holder: Mapping,
}

/// A monitor that asks for a picture but got no engine, while another one
/// holds two.  Anything unexpected (missing keys, two dark monitors) is
/// `None`: then there is nothing we may safely do.
pub fn starved(ports: &[Port], maps: &[Mapping]) -> Option<Starved> {
    let waiting = ports.iter().filter(|p| p.active && p.hpd == 2 && p.sinks >= 1 && p.lanes == 0).count();
    let dark: Vec<_> = maps.iter().filter(|m| m.pipes.is_none()).collect();
    let holders: Vec<_> = maps.iter().filter(|m| m.pipes.map_or(false, |n| n >= 2)).collect();
    match (waiting, &dark[..], &holders[..]) {
        (1, [d], [h]) => Some(Starved { dark: (*d).clone(), holder: (*h).clone() }),
        _ => None,
    }
}

/// Pixels per second one engine surely drives: two 4K displays at 144 Hz is
/// what Apple states for a base chip.
const ONE_ENGINE: f64 = 3840.0 * 2160.0 * 145.0;

struct Timing {
    w: u32,
    h: u32,
    hz: f64,
    clock: f64,
    line: f64,
}

impl Timing {
    fn new(clock: f64, w: u32, hblank: u32, h: u32, vblank: u32) -> Option<Timing> {
        let (ht, vt) = ((w + hblank) as f64, (h + vblank) as f64);
        (clock > 0.0 && w > 0 && h > 0).then(|| Timing { w, h, hz: clock / ht / vt, clock, line: clock / ht })
    }

    /// 18-byte detailed timing (base block and CTA extension).
    fn dtd(d: &[u8]) -> Option<Timing> {
        let n = |lo: u8, hi: u8| lo as u32 | (hi as u32 & 15) << 8;
        let clock = u16::from_le_bytes([d[0], d[1]]) as f64 * 10_000.0;
        Timing::new(clock, n(d[2], d[4] >> 4), n(d[3], d[4]), n(d[5], d[7] >> 4), n(d[6], d[7]))
    }

    /// 20-byte DisplayID timing; `unit` is the clock's unit in Hz.
    fn display_id(d: &[u8], unit: f64) -> Option<Timing> {
        let n = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]) as u32 + 1;
        let clock = (u32::from_le_bytes([d[0], d[1], d[2], 0]) + 1) as f64 * unit;
        Timing::new(clock, n(4), n(6), n(12), n(14))
    }

    fn one_engine(&self) -> bool {
        self.w as f64 * self.h as f64 * self.hz <= ONE_ENGINE
    }
}

fn sum(b: &[u8]) -> u8 {
    b.iter().fold(0, |a, x| a.wrapping_add(*x))
}

/// Make the last byte the checksum.
fn fix(b: &mut [u8]) {
    let last = b.len() - 1;
    b[last] = 0u8.wrapping_sub(sum(&b[..last]));
}

/// The EDID without the modes that need two engines, or `None` when there is
/// nothing to take out or the layout is not one we fully understand.
pub fn one_engine_edid(edid: &[u8]) -> Option<Vec<u8>> {
    if edid.len() < 256 || edid.len() % 128 != 0 || edid.chunks(128).any(|b| sum(b) != 0) {
        return None;
    }
    let mut e = edid.to_vec();
    let mut kept: Vec<Timing> = (54..126).step_by(18).filter_map(|o| Timing::dtd(&e[o..o + 18])).collect();
    let mut dropped: Vec<Timing> = Vec::new();
    for x in e.chunks_mut(128).skip(1) {
        match x[0] {
            0x02 if x[2] >= 4 => {
                let mut o = x[2] as usize;
                while o + 18 <= 127 {
                    let Some(t) = Timing::dtd(&x[o..o + 18]) else { break };
                    kept.push(t);
                    o += 18;
                }
            }
            0x70 => {
                // Section header 1..5, data blocks up to `end`, its checksum at `end`.
                let end = 5 + x[2] as usize;
                if end > 126 || sum(&x[1..=end]) != 0 {
                    return None;
                }
                let mut i = 5;
                while i + 3 <= end {
                    let (tag, n) = (x[i], x[i + 2] as usize);
                    if tag == 0 && n == 0 {
                        break; // filler
                    }
                    let next = i + 3 + n;
                    if next > end {
                        return None;
                    }
                    // Type I (DisplayID 1.x) and type VII (2.x) timings.
                    let unit = match tag {
                        0x03 => 10_000.0,
                        0x22 => 1_000.0,
                        _ => {
                            i = next;
                            continue;
                        }
                    };
                    if n % 20 != 0 {
                        return None;
                    }
                    let mut keep = Vec::new();
                    for d in x[i + 3..next].chunks(20) {
                        let t = Timing::display_id(d, unit)?;
                        if t.one_engine() {
                            keep.extend_from_slice(d);
                            kept.push(t);
                        } else {
                            dropped.push(t);
                        }
                    }
                    if keep.len() == n {
                        i = next;
                        continue;
                    }
                    // An empty block goes away with its header.
                    let to = if keep.is_empty() { i } else { i + 3 + keep.len() };
                    if !keep.is_empty() {
                        x[i + 2] = keep.len() as u8;
                        x[i + 3..to].copy_from_slice(&keep);
                    }
                    x.copy_within(next..end, to);
                    x[end - (next - to)..end].fill(0);
                    i = to;
                }
                fix(&mut x[1..=end]);
                fix(x);
            }
            _ => {}
        }
    }
    // The resolution itself must stay available.
    let top = dropped.iter().max_by_key(|t| t.w as u64 * t.h as u64)?;
    if !kept.iter().any(|t| (t.w, t.h) == (top.w, top.h)) {
        return None;
    }
    // "Anything up to ... Hz" must not promise the dropped modes again.
    let max = |f: fn(&Timing) -> f64| kept.iter().map(f).fold(0.0, f64::max);
    let (hz, khz, mhz10) = (max(|t| t.hz).round(), (max(|t| t.line) / 1e3).ceil(), (max(|t| t.clock) / 1e7).ceil());
    for o in (54..126).step_by(18) {
        let d = &mut e[o..o + 18];
        if d[..4] != [0, 0, 0, 0xfd] {
            continue;
        }
        if hz > 255.0 || khz > 510.0 || mhz10 > 255.0 {
            return None;
        }
        d[4] = if khz > 255.0 { 0x08 } else { 0 }; // the line rate has +255
        d[5] = d[5].min(60);
        d[6] = hz as u8;
        d[7] = 30;
        d[8] = (if khz > 255.0 { khz - 255.0 } else { khz }) as u8;
        d[9] = mhz10 as u8;
    }
    fix(&mut e[..128]);
    Some(e)
}

/// Decides when a monitor must be limited to one engine.  Only models that
/// once left another monitor dark are touched (`known`, kept by the caller).
#[derive(Default)]
pub struct Keeper {
    starved_for: u32,
    holds_for: u32,
    tried: Vec<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Nothing,
    /// This model left another monitor dark: remember it.
    Learn(Mapping),
    /// It holds two engines: limit it now.
    Limit(Mapping),
}

impl Keeper {
    /// Ticks (about a second each) a state must last before we act on it.
    const SETTLED: u32 = 2;
    const PAUSE: Duration = Duration::from_secs(10);
    /// At most this many attempts in `WINDOW`, whether they helped or not: a
    /// monitor that keeps losing the limit must not blink forever.
    const TRIES: usize = 4;
    const WINDOW: Duration = Duration::from_secs(600);

    /// `now`: any steady clock.  `lit`: the Mac's displays are awake.
    pub fn step(&mut self, now: Duration, lit: bool, ports: &[Port], maps: &[Mapping], known: &[u32]) -> Step {
        if !lit {
            (self.starved_for, self.holds_for) = (0, 0);
            return Step::Nothing;
        }
        match starved(ports, maps).filter(|s| !known.contains(&s.holder.model())) {
            Some(s) => {
                self.starved_for += 1;
                if self.starved_for >= Self::SETTLED {
                    self.starved_for = 0;
                    return Step::Learn(s.holder);
                }
            }
            None => self.starved_for = 0,
        }
        let Some(m) = maps.iter().find(|m| m.pipes.is_some_and(|n| n >= 2) && known.contains(&m.model())) else {
            self.holds_for = 0;
            return Step::Nothing;
        };
        self.holds_for += 1;
        self.tried.retain(|t| now.saturating_sub(*t) < Self::WINDOW);
        let recent = self.tried.last().is_some_and(|t| now.saturating_sub(*t) < Self::PAUSE);
        if self.holds_for < Self::SETTLED || recent || self.tried.len() >= Self::TRIES {
            return Step::Nothing;
        }
        self.tried.push(now);
        Step::Limit(m.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(hpd: i64, sinks: i64, lanes: i64) -> Port {
        Port { name: String::new(), active: true, hpd, sinks, lanes }
    }
    fn map(product_id: i64, pipes: Option<usize>) -> Mapping {
        Mapping { product: String::new(), product_id, pipes }
    }

    // Values read on a MacBook Pro M5 with an LG 27GX790B and an ASUS VG27AQ.
    const ASUS: i64 = 8743;
    const LG: i64 = 60764;

    #[test]
    fn model_is_byte_swapped() {
        assert_eq!(map(LG, None).model(), 23789);
        assert_eq!(map(ASUS, None).model(), 10018);
    }

    #[test]
    fn dark_monitor_is_found() {
        let s = starved(&[port(2, 1, 0), port(2, 1, 4)], &[map(ASUS, None), map(LG, Some(2))]).unwrap();
        assert_eq!((s.dark.model(), s.holder.model()), (10018, 23789));
    }

    #[test]
    fn nothing_to_do() {
        // both lit
        assert!(starved(&[port(2, 1, 4), port(2, 1, 4)], &[map(ASUS, Some(1)), map(LG, Some(1))]).is_none());
        // the dark one is asleep, off or shows the other computer
        assert!(starved(&[port(1, 1, 0), port(2, 1, 4)], &[map(ASUS, None), map(LG, Some(2))]).is_none());
        // nobody holds two engines: turning a monitor off would not help
        assert!(starved(&[port(2, 1, 0), port(2, 1, 4)], &[map(ASUS, None), map(LG, Some(1))]).is_none());
        // keys missing (another macOS)
        assert!(starved(&[], &[]).is_none());
    }

    // The LG 27GX790B's own EDID over USB-C: 540, 480 and 240 Hz.
    const LG_EDID: &str = "00ffffffffffff001e6ded5c0100000006240104c53b2178f9c8d5b04f3db7260a5054210900d1c06140010181c00101010101010101565e00a0a0a02950302035004b4a2100001a000000fd0e30ffffffff010a202020202020000000fc004c4720554c545241474541522b000000ff003030303030303030303030300a023502033573230f5707834f0000423f61e2006ae20f02e305c000e6060501735801741a0000030330f000a0730158011c020000000000efe700a0a0a04c50302035004b4a2100001a6fc200a0a0a05550302035004b4a2100001a000000000000000000000000000000000000000000000000000000000000000000000000000079701279030001000cee16e40c000aa00590784ebb0f000aa4140e0e0701230000000301509eda0384ff099f0007801f009f0516018300070051af0304ff099f0007801f009f059801c4000700fc9c0104ff099f0007801f009f05b2005100070001ed00047f079f0007801f00370486003b000700000000000000000000000090";

    fn bytes(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn fast_modes_go_and_240_stays() {
        let a = bytes(LG_EDID);
        let b = one_engine_edid(&a).unwrap();
        assert_eq!(b.len(), 384);
        assert!(b.chunks(128).all(|c| sum(c) == 0));
        // identity, CTA block untouched
        assert_eq!(a[..54], b[..54]);
        assert_eq!(a[128..256], b[128..256]);
        // range limits: 48-240 Hz
        let fd = (54..126).step_by(18).find(|&o| b[o + 3] == 0xfd).unwrap();
        assert_eq!(b[fd + 4..fd + 7], [0x08, 48, 240]);
        // the DisplayID timings: the first two are gone, the other two kept
        let at = b[256..].windows(3).position(|w| w == [0x03, 0x01, 40]).unwrap() + 256;
        let old = a[256..].windows(3).position(|w| w == [0x03, 0x01, 80]).unwrap() + 256;
        assert_eq!(at, old);
        assert_eq!(b[at + 3..at + 43], a[old + 43..old + 83]);
        assert!(b[at + 43..at + 83].iter().all(|x| *x == 0));
        // nothing left to do
        assert!(one_engine_edid(&b).is_none());
    }

    #[test]
    fn unknown_edid_is_left_alone() {
        assert!(one_engine_edid(&[]).is_none());
        assert!(one_engine_edid(&[0; 128]).is_none());
        let mut a = bytes(LG_EDID);
        a[300] ^= 1; // bad checksum
        assert!(one_engine_edid(&a).is_none());
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn learns_then_limits() {
        let ports = [port(2, 1, 0), port(2, 1, 2)];
        let maps = [map(ASUS, None), map(LG, Some(2))];
        let mut k = Keeper::default();
        assert_eq!(k.step(secs(0), false, &ports, &maps, &[]), Step::Nothing);
        assert_eq!(k.step(secs(1), true, &ports, &maps, &[]), Step::Nothing);
        assert_eq!(k.step(secs(2), true, &ports, &maps, &[]), Step::Learn(map(LG, Some(2))));
        let known = [23789];
        assert_eq!(k.step(secs(3), true, &ports, &maps, &known), Step::Nothing);
        assert_eq!(k.step(secs(4), true, &ports, &maps, &known), Step::Limit(map(LG, Some(2))));
        // it helped: nothing more
        let ok = [map(ASUS, Some(1)), map(LG, Some(1))];
        assert_eq!(k.step(secs(5), true, &ports, &ok, &known), Step::Nothing);
    }

    #[test]
    fn known_monitor_is_limited_before_the_other_one_comes() {
        let maps = [map(LG, Some(2))];
        let mut k = Keeper::default();
        k.step(secs(1), true, &[], &maps, &[23789]);
        assert!(matches!(k.step(secs(2), true, &[], &maps, &[23789]), Step::Limit(_)));
        // a monitor that never left another one dark keeps its fast modes
        let mut k = Keeper::default();
        assert!((1..100).all(|t| k.step(secs(t), true, &[], &maps, &[]) == Step::Nothing));
    }

    #[test]
    fn never_loops() {
        let maps = [map(LG, Some(2))];
        let mut k = Keeper::default();
        let n = (0..590).filter(|&t| matches!(k.step(secs(t), true, &[], &maps, &[23789]), Step::Limit(_))).count();
        assert_eq!(n, 4);
    }
}
