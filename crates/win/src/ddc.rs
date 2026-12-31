//! Monitor input switching on Windows.
//!
//! * `ddc`     – standard DDC/CI through dxva2 (SetVCPFeature).  ASUS: VCP 0x60.
//! * `nvapi`   – raw DDC/CI frame written over the NVIDIA GPU's I2C bus with a
//!               configurable source address.  This is what winddc's
//!               `input-alt` does and what the LG needs (VCP 0xF4, source 0x50).
//! * `command` – run an external tool; `{winddc_index}` is resolved from EDID
//!               at call time, so display renumbering does not break it.
//!
//! Monitors are always found by EDID id, never by a fixed index.

use crate::displays::WinDisplay;
use glide_core::config::{ReadCfg, SwitchCfg};
use glide_core::{info, warn};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Devices::Display::*;

/// Serialize DDC/CI and NVAPI I2C transactions so concurrent wake/reconcile
/// threads never collide on the GPU I2C bus.
static DDC_IO: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------- dxva2 ----

fn with_physical<T>(d: &WinDisplay, f: impl FnOnce(isize) -> Option<T>) -> Option<T> {
    unsafe {
        let h = d.hmonitor as _;
        let mut n = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n) == 0 || n == 0 {
            return None;
        }
        let mut v: Vec<PHYSICAL_MONITOR> = vec![std::mem::zeroed(); n as usize];
        if GetPhysicalMonitorsFromHMONITOR(h, n, v.as_mut_ptr()) == 0 {
            return None;
        }
        // One physical monitor per HMONITOR in every normal (non-clone) setup.
        let r = f(v[0].hPhysicalMonitor as isize);
        for p in &v {
            DestroyPhysicalMonitor(p.hPhysicalMonitor);
        }
        r
    }
}

pub fn ddc_set(d: &WinDisplay, vcp: u8, value: u16) -> Result<(), String> {
    with_physical(d, |h| unsafe {
        // DDC/CI is flaky by nature: retry a couple of times.
        for _ in 0..3 {
            if SetVCPFeature(h as _, vcp, value as u32) != 0 {
                return Some(());
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        None
    })
    .ok_or_else(|| format!("SetVCPFeature({:#x},{}) failed on {}", vcp, value, d.os.key))
}

pub fn ddc_get(d: &WinDisplay, vcp: u8) -> Option<u16> {
    with_physical(d, |h| unsafe {
        let mut t = 0;
        let mut cur = 0u32;
        let mut max = 0u32;
        for _ in 0..2 {
            if GetVCPFeatureAndVCPFeatureReply(h as _, vcp, &mut t, &mut cur, &mut max) != 0 {
                return Some(cur as u16);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    })
}

/// DDC/CI capabilities string (slow: 0.5-2 s; only on request).
pub fn capabilities(d: &WinDisplay) -> Option<String> {
    with_physical(d, |h| unsafe {
        for _ in 0..2 {
            let mut n = 0u32;
            if GetCapabilitiesStringLength(h as _, &mut n) != 0 && n > 0 {
                let mut buf = vec![0u8; n as usize + 1];
                if CapabilitiesRequestAndCapabilitiesReply(h as _, buf.as_mut_ptr(), n) != 0 {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    return Some(String::from_utf8_lossy(&buf[..end]).into_owned());
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    })
}

/// What a probe found on a monitor: current input and the inputs it lists.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub current: Option<u16>,
    pub inputs: Vec<u16>,
}

/// Probe results by EDID key (filled on first start and from the panel).
static PROBES: std::sync::Mutex<Vec<(String, Probe)>> = std::sync::Mutex::new(Vec::new());

pub fn probe(d: &WinDisplay) -> Probe {
    let _g = DDC_IO.lock().unwrap();
    let p = Probe {
        current: ddc_get(d, 0x60),
        inputs: capabilities(d).map(|c| glide_core::config::parse_input_caps(&c)).unwrap_or_default(),
    };
    info!("probe {}: input {:?}, inputs {:?}", d.os.key, p.current, p.inputs);
    let mut all = PROBES.lock().unwrap();
    all.retain(|(k, _)| k != &d.os.key);
    all.push((d.os.key.clone(), p.clone()));
    p
}

pub fn probed(key: &str) -> Option<Probe> {
    PROBES.lock().unwrap().iter().find(|(k, _)| k == key).map(|(_, p)| p.clone())
}

// ---------------------------------------------------------------- NVAPI ----

#[repr(C)]
struct NvI2cInfoV3 {
    version: u32,
    display_mask: u32,
    is_ddc_port: u8,
    i2c_dev_address: u8,
    reg_address: *mut u8,
    reg_addr_size: u32,
    data: *mut u8,
    cb_size: u32,
    i2c_speed: u32,
    i2c_speed_khz: u32,
    port_id: u8,
    is_port_id_set: u32,
}

const NVAPI_I2C_SPEED_DEPRECATED: u32 = 0xFFFF;
const NVAPI_I2C_SPEED_33KHZ: u32 = 3;

type QueryInterface = unsafe extern "C" fn(u32) -> *mut c_void;
type FnInit = unsafe extern "C" fn() -> i32;
type FnDispHandle = unsafe extern "C" fn(*const u8, *mut *mut c_void) -> i32;
type FnGpusFromDisp = unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut u32) -> i32;
type FnOutputId = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type FnI2c = unsafe extern "C" fn(*mut c_void, *mut NvI2cInfoV3) -> i32;
type FnIdByName = unsafe extern "C" fn(*const u8, *mut u32) -> i32;
type FnGpuOutFromId = unsafe extern "C" fn(u32, *mut *mut c_void, *mut u32) -> i32;

struct Nv {
    disp_handle: FnDispHandle,
    gpus_from_disp: FnGpusFromDisp,
    output_id: FnOutputId,
    i2c_write: FnI2c,
    i2c_read: FnI2c,
    id_by_name: Option<FnIdByName>,
    gpu_out_from_id: Option<FnGpuOutFromId>,
}
unsafe impl Send for Nv {}
unsafe impl Sync for Nv {}

static NV: OnceLock<Option<Nv>> = OnceLock::new();

fn nv() -> Option<&'static Nv> {
    NV.get_or_init(|| unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
        let lib = LoadLibraryA(b"nvapi64.dll\0".as_ptr());
        if lib.is_null() {
            warn!("nvapi64.dll not found (no NVIDIA driver?)");
            return None;
        }
        let qi = GetProcAddress(lib, b"nvapi_QueryInterface\0".as_ptr())?;
        let qi: QueryInterface = std::mem::transmute(qi);
        let get = |id: u32| -> Option<*mut c_void> {
            let p = qi(id);
            (!p.is_null()).then_some(p)
        };
        // IDs from NVIDIA's public nvapi_interface.h
        let init: FnInit = std::mem::transmute(get(0x0150_E828)?);
        if init() != 0 {
            warn!("NvAPI_Initialize failed");
            return None;
        }
        Some(Nv {
            disp_handle: std::mem::transmute(get(0x35C2_9134)?),
            gpus_from_disp: std::mem::transmute(get(0x34EF_9506)?),
            output_id: std::mem::transmute(get(0xD995_937E)?),
            i2c_write: std::mem::transmute(get(0xE812_EB07)?),
            i2c_read: std::mem::transmute(get(0x2FDE_12C5)?),
            // NvAPI_DISP_GetDisplayIdByDisplayName / NvAPI_SYS_GetGpuAndOutputIdFromDisplayId
            id_by_name: get(0xAE45_7190).map(|p| std::mem::transmute(p)),
            gpu_out_from_id: get(0x112B_A1A5).map(|p| std::mem::transmute(p)),
        })
    })
    .as_ref()
}

unsafe fn nv_target(nv: &Nv, d: &WinDisplay) -> Result<(*mut c_void, u32), String> {
    let mut name = d.gdi_name.clone().into_bytes();
    name.push(0);
    let mut disp = std::ptr::null_mut();
    let s = (nv.disp_handle)(name.as_ptr(), &mut disp);
    if s != 0 {
        return Err(format!("NvAPI_GetAssociatedNvidiaDisplayHandle({}) = {s}", d.gdi_name));
    }
    let mut gpus = [std::ptr::null_mut::<c_void>(); 64];
    let mut n = 0u32;
    let s = (nv.gpus_from_disp)(disp, gpus.as_mut_ptr(), &mut n);
    if s != 0 || n == 0 {
        return Err(format!("NvAPI_GetPhysicalGPUsFromDisplay = {s}"));
    }
    let mut out = 0u32;
    let s = (nv.output_id)(disp, &mut out);
    if s == 0 {
        return Ok((gpus[0], out));
    }
    // Some driver/topology states refuse the old call; the display-id route
    // gives the same GPU + output mask.
    if let (Some(by_name), Some(from_id)) = (nv.id_by_name, nv.gpu_out_from_id) {
        let mut id = 0u32;
        let s2 = by_name(name.as_ptr(), &mut id);
        if s2 == 0 {
            let mut gpu = std::ptr::null_mut();
            let mut o = 0u32;
            let s3 = from_id(id, &mut gpu, &mut o);
            if s3 == 0 && !gpu.is_null() && o != 0 {
                return Ok((gpu, o));
            }
            return Err(format!("NvAPI_GetAssociatedDisplayOutputId = {s}, GetGpuAndOutputIdFromDisplayId = {s3}"));
        }
        return Err(format!("NvAPI_GetAssociatedDisplayOutputId = {s}, GetDisplayIdByDisplayName = {s2}"));
    }
    Err(format!("NvAPI_GetAssociatedDisplayOutputId = {s}"))
}

fn i2c_info(mask: u32, reg: *mut u8, data: *mut u8, len: u32) -> NvI2cInfoV3 {
    NvI2cInfoV3 {
        version: std::mem::size_of::<NvI2cInfoV3>() as u32 | (3 << 16),
        display_mask: mask,
        is_ddc_port: 1,
        i2c_dev_address: 0x6E,
        reg_address: reg,
        reg_addr_size: 1,
        data,
        cb_size: len,
        i2c_speed: NVAPI_I2C_SPEED_DEPRECATED,
        i2c_speed_khz: NVAPI_I2C_SPEED_33KHZ,
        port_id: 0,
        is_port_id_set: 0,
    }
}

/// Byte-for-byte the frame winddc sends for `set input-alt`.
pub fn nvapi_set(d: &WinDisplay, vcp: u8, value: u16, source_addr: u8) -> Result<(), String> {
    let nv = nv().ok_or("NVAPI unavailable")?;
    unsafe {
        let (gpu, mask) = nv_target(nv, d)?;
        let mut reg = source_addr;
        let hi = (value >> 8) as u8;
        let lo = value as u8;
        let mut p = [0x84u8, 0x03, vcp, hi, lo, 0];
        p[5] = 0x6E ^ reg ^ p[0] ^ p[1] ^ p[2] ^ p[3] ^ p[4];
        let mut info = i2c_info(mask, &mut reg, p.as_mut_ptr(), p.len() as u32);
        let mut last = 0;
        for _ in 0..3 {
            last = (nv.i2c_write)(gpu, &mut info);
            if last == 0 {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        Err(format!("NvAPI_I2CWrite = {last}"))
    }
}

/// DDC/CI "Get VCP Feature" over NVAPI I2C.  Best effort: some monitors do
/// not answer reads on the alternate source address.
pub fn nvapi_get(d: &WinDisplay, vcp: u8, source_addr: u8) -> Option<u16> {
    let nv = nv()?;
    unsafe {
        let (gpu, mask) = nv_target(nv, d).ok()?;
        let mut reg = source_addr;
        let mut p = [0x82u8, 0x01, vcp, 0];
        p[3] = 0x6E ^ reg ^ p[0] ^ p[1] ^ p[2];
        let mut info = i2c_info(mask, &mut reg, p.as_mut_ptr(), p.len() as u32);
        if (nv.i2c_write)(gpu, &mut info) != 0 {
            return None;
        }
        std::thread::sleep(Duration::from_millis(45));
        let mut r = [0u8; 12];
        let mut info = i2c_info(mask, std::ptr::null_mut(), r.as_mut_ptr(), r.len() as u32);
        info.reg_addr_size = 0;
        if (nv.i2c_read)(gpu, &mut info) != 0 {
            return None;
        }
        // Reply: [src][0x88][0x02][result][vcp][type][mh][ml][ch][cl][chk]
        // Some drivers strip the first byte; search for the 0x02 opcode.
        let i = (0..4).find(|&i| r[i] & 0x80 != 0 && r[i + 1] == 0x02 && r[i + 3] == vcp)?;
        if r[i + 2] != 0 {
            return None;
        }
        Some(((r[i + 7] as u16) << 8) | r[i + 8] as u16)
    }
}

// -------------------------------------------------------------- command ----

pub fn run_command(cmdline: &str, d: &WinDisplay) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let line = cmdline.replace("{winddc_index}", &d.winddc_index.to_string());
    let (exe, args) = split_cmdline(&line);
    let mut child = std::process::Command::new(&exe)
        .args(&args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| format!("{exe}: {e}"))?;
    let start = std::time::Instant::now();
    loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            return if st.success() { Ok(()) } else { Err(format!("'{line}' exited with {st}")) };
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            return Err(format!("'{line}' timed out"));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn split_cmdline(s: &str) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut q = false;
    for c in s.chars() {
        match c {
            '"' => q = !q,
            ' ' if !q => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    let exe = if parts.is_empty() { String::new() } else { parts.remove(0) };
    (exe, parts)
}

// ------------------------------------------------------------- dispatch ----

/// Try each configured method in order until one succeeds.
pub fn switch(d: &WinDisplay, methods: &[&SwitchCfg]) -> Result<String, String> {
    let _g = DDC_IO.lock().unwrap();
    let mut errs = Vec::new();
    for m in methods {
        let r = match m.method.as_str() {
            "ddc" => ddc_set(d, m.vcp, m.value),
            "nvapi" => nvapi_set(d, m.vcp, m.value, m.source_addr),
            // Never start programs from the lock screen (it runs as SYSTEM).
            "command" if crate::lockscreen::is_helper() => Err("not on the lock screen".into()),
            "command" => run_command(&m.command, d),
            o => Err(format!("unknown method '{o}'")),
        };
        match r {
            Ok(()) => {
                info!("switched {} via {} (vcp {:#x} = {})", d.os.key, m.method, m.vcp, m.value);
                return Ok(m.method.clone());
            }
            Err(e) => {
                warn!("switch {} via {} failed: {e}", d.os.key, m.method);
                errs.push(e);
            }
        }
    }
    Err(errs.join("; "))
}

pub fn read_source(d: &WinDisplay, r: &ReadCfg) -> Option<glide_core::layout::Computer> {
    use glide_core::layout::Computer;
    let _g = DDC_IO.lock().unwrap();
    let v = match r.method.as_str() {
        "ddc" => ddc_get(d, r.vcp)?,
        "nvapi" => nvapi_get(d, r.vcp, r.source_addr)?,
        _ => return None,
    };
    let m = |list: &[u16]| list.iter().any(|&x| x == v || (x & 0xFF) == (v & 0xFF));
    if m(&r.win) {
        Some(Computer::Win)
    } else if m(&r.mac) {
        Some(Computer::Mac)
    } else {
        info!("{}: input value {v} matches neither computer", d.os.key);
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cmdline() {
        let (e, a) = super::split_cmdline(r#""C:\Program Files\x.exe" --display 2 set input-alt 144"#);
        assert_eq!(e, r"C:\Program Files\x.exe");
        assert_eq!(a, vec!["--display", "2", "set", "input-alt", "144"]);
    }
    #[test]
    fn struct_layout_matches_nvapi_h() {
        // sizeof(NV_I2C_INFO_V3) on x64 = 64
        assert_eq!(std::mem::size_of::<super::NvI2cInfoV3>(), 64);
    }
}
