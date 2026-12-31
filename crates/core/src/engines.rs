//! Which external monitors of a Mac got a display engine.
//!
//! A base Apple chip has two engines for external monitors.  A monitor that
//! *could* run very fast (2560x1440 at 480 Hz) takes both when it connects
//! first, even when it then runs at 240 Hz, and the next monitor stays dark
//! although the Mac sees it.  The I/O registry shows that state; this module
//! only decides, the reading is in the Mac program.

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
}
