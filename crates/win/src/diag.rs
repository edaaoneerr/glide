//! Diagnostics report: everything needed to debug a setup, written locally.

use crate::ddc;
use crate::displays;
use crate::shared::Shared;
use monkvm_core::layout::Computer;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn process_usage() -> (f64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::Win32::System::Threading::*;
    unsafe {
        let p = GetCurrentProcess();
        let mut c: FILETIME = std::mem::zeroed();
        let mut e: FILETIME = std::mem::zeroed();
        let mut k: FILETIME = std::mem::zeroed();
        let mut u: FILETIME = std::mem::zeroed();
        GetProcessTimes(p, &mut c, &mut e, &mut k, &mut u);
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
        let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        K32GetProcessMemoryInfo(p, &mut m, m.cb);
        (t(k) + t(u), m.WorkingSetSize as u64)
    }
}

/// Standalone part (works without the app running): displays + DDC.
pub fn hardware_report(cfg: &monkvm_core::config::Config) -> String {
    let mut s = String::new();
    let ds = displays::enumerate();
    let _ = writeln!(s, "== Windows displays ({}) ==", ds.len());
    for d in &ds {
        let _ = writeln!(
            s,
            "{:<12} {:<14} {:<24} rect {:?} winddc --display {}",
            d.os.key, d.gdi_name, d.os.name, d.os.rect, d.winddc_index
        );
    }
    let _ = writeln!(s, "\n== Configured monitors ==");
    for m in &cfg.monitors {
        let found = ds.iter().find(|d| monkvm_core::edid::key_matches(&m.id, &d.os.key));
        let _ = writeln!(
            s,
            "{} ({}) phys [{},{} {}x{}] -> {}",
            m.name,
            m.id,
            m.x,
            m.y,
            m.w,
            m.h,
            found.map(|d| format!("{} winddc#{}", d.gdi_name, d.winddc_index)).unwrap_or("NOT FOUND on Windows".into())
        );
        if let Some(d) = found {
            match ddc::ddc_get(d, 0x60) {
                Some(v) => {
                    let _ = writeln!(s, "   DDC VCP 0x60 (input) = {v}");
                }
                None => {
                    let _ = writeln!(s, "   DDC VCP 0x60 read: no answer");
                }
            }
            match ddc::ddc_get(d, 0x10) {
                Some(v) => {
                    let _ = writeln!(s, "   DDC VCP 0x10 (brightness) = {v}");
                }
                None => {
                    let _ = writeln!(s, "   DDC VCP 0x10 read: no answer");
                }
            }
            if let Some(r) = &m.read {
                let _ = writeln!(s, "   configured read -> {:?}", ddc::read_source(d, r));
            }
            if m.switches.iter().any(|x| x.method == "nvapi") {
                let v = ddc::nvapi_get(d, 0xF4, 0x50);
                let _ = writeln!(s, "   NVAPI read 0xF4 @0x50 = {v:?} (best effort; many monitors don't answer)");
            }
        }
    }
    let (b, errs) = cfg.bindings();
    let _ = writeln!(s, "\n== Hotkeys ({} ok) ==", b.len());
    for e in errs {
        let _ = writeln!(s, "ERROR {e}");
    }
    s
}

pub fn write_report(sh: &Arc<Shared>) -> PathBuf {
    let cfg = sh.cfg.read().unwrap().clone();
    let mut s = format!("monkvm {} diagnostics\nconfig: {}\n\n", monkvm_core::VERSION, sh.cfg_path.display());
    {
        let w = sh.world.lock().unwrap();
        let _ = writeln!(s, "control: {:?}  mac connected: {}  peer: {:?}", sh.control(), w.mac_connected, sh.peer.lock().unwrap());
        for (i, m) in w.monitors.iter().enumerate() {
            let _ = writeln!(
                s,
                "monitor {} source {:?} visible-win {} visible-mac {}",
                m.name,
                w.sources[i],
                w.mon_visible_on(Computer::Win, i),
                w.mon_visible_on(Computer::Mac, i)
            );
        }
        let _ = writeln!(s, "mac displays: {:?}", w.displays[1]);
        let _ = writeln!(s, "win clip: {:?}  edge watching needed: {}", w.clip_rect(Computer::Win), w.has_exits(Computer::Win));
    }
    let st = &sh.stats;
    let (cpu, ws) = process_usage();
    let up = sh.started.elapsed().as_secs_f64();
    let _ = writeln!(
        s,
        "uptime {:.0}s  cpu {:.3}s ({:.4}% of one core)  working set {:.1} MB\nraw events {}  moves sent {}  keys sent {}  edge switches {}  rtt {} us\nlast error: {:?}\n",
        up,
        cpu,
        cpu / up * 100.0,
        ws as f64 / 1048576.0,
        st.raw_events.load(Ordering::Relaxed),
        st.moves_sent.load(Ordering::Relaxed),
        st.keys_sent.load(Ordering::Relaxed),
        st.edge_switches.load(Ordering::Relaxed),
        st.last_rtt_us.load(Ordering::Relaxed),
        sh.last_error.lock().unwrap()
    );
    s += &hardware_report(&cfg);
    let p = sh.dir.join("diag.txt");
    let _ = std::fs::write(&p, &s);
    p
}
