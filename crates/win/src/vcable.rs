//! Microphone of a headset on the Mac, for Windows apps: the Mac sends it
//! here and it is played into VB-CABLE ("CABLE Input"); Windows apps pick
//! "CABLE Output" as their microphone.  Windows has no virtual microphone of
//! its own and a driver of ours would need a Microsoft signature, so the
//! free VB-CABLE driver is used (downloaded from vb-audio.com on request).
//!
//! The Mac captures its headset microphone only while a Windows app
//! records from "CABLE Output" (a Bluetooth headset switches to its low
//! quality call mode while its microphone is open).

use glide_core::{info, warn};
use windows::core::Interface;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

/// Both VB-CABLE endpoints keep this in their full name ("<name> (VB-Audio
/// Virtual Cable)") even after Glide renames them to the Mac's headset.
pub const CABLE_TAG: &str = "VB-Audio Virtual Cable";

pub fn is_cable(name: &str) -> bool {
    name.contains(CABLE_TAG) || name.contains("CABLE Input") || name.contains("CABLE Output")
}

/// Is an app (other than Glide) recording from "CABLE Output" right now?
/// Called from the audio thread about twice a second while the headset is
/// on the Mac.
pub fn app_recording() -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        recording().unwrap_or(false)
    }
}

unsafe fn recording() -> windows::core::Result<bool> {
    let me = std::process::id();
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let list = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
    for i in 0..list.GetCount()? {
        let Ok(dev) = list.Item(i) else { continue };
        let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
        let Ok(v) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
        if !is_cable(&v.to_string()) {
            continue;
        }
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let ses = mgr.GetSessionEnumerator()?;
        for j in 0..ses.GetCount()? {
            let Ok(c) = ses.GetSession(j) else { continue };
            if c.GetState().map(|s| s == AudioSessionStateActive).unwrap_or(false) {
                let pid = c.cast::<IAudioSessionControl2>().and_then(|c2| c2.GetProcessId()).unwrap_or(0);
                if pid != me {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Download the VB-CABLE driver pack from vb-audio.com and start its
/// installer (Windows asks for administrator rights; the installer has an
/// "Install Driver" button).  `done` gets an error text or None.
pub fn install(done: impl FnOnce(Option<String>) + Send + 'static) {
    std::thread::spawn(move || {
        let dir = std::env::temp_dir().join("glide-vbcable");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let zip = dir.join("vbcable.zip");
        let mut got = None;
        for n in [45, 44, 43] {
            let url = format!("https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack{n}.zip");
            match crate::update::http_get(&url, "application/zip") {
                Ok(b) if b.len() > 100_000 && b.starts_with(b"PK") => {
                    got = Some(b);
                    break;
                }
                Ok(_) => warn!("vbcable: {url}: not a zip"),
                Err(e) => warn!("vbcable: {url}: {e}"),
            }
        }
        let Some(bytes) = got else {
            open_page();
            return done(Some("indirilemedi: vb-audio.com sayfası açıldı, oradan kur".into()));
        };
        if let Err(e) = std::fs::write(&zip, bytes) {
            return done(Some(e.to_string()));
        }
        let ps = format!(
            "Expand-Archive -Force -LiteralPath '{z}' -DestinationPath '{d}'; Start-Process -FilePath (Join-Path '{d}' 'VBCABLE_Setup_x64.exe') -Verb RunAs",
            z = zip.display(),
            d = dir.display()
        );
        use std::os::windows::process::CommandExt;
        let r = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
            .creation_flags(0x0800_0000)
            .status();
        match r {
            Ok(s) if s.success() => {
                info!("vbcable: installer started");
                done(None)
            }
            _ => done(Some("kurulum başlatılamadı".into())),
        }
    });
}

fn open_page() {
    let _ = std::process::Command::new("cmd").args(["/C", "start", "", "https://vb-audio.com/Cable/"]).spawn();
}

/// Friendly names of Bluetooth audio endpoints (render or capture).  A
/// Bluetooth headset paired with both computers (AirPods) jumps to Windows
/// as soon as Glide opens it here: those are never opened automatically.
pub fn bluetooth_names(capture: bool) -> Vec<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        bt_names(capture).unwrap_or_default()
    }
}

unsafe fn bt_names(capture: bool) -> windows::core::Result<Vec<String>> {
    use windows::Win32::Foundation::PROPERTYKEY;
    // PKEY_Device_EnumeratorName {a45c254e-df1c-4efd-8020-67d146a850e0},24
    let enum_key = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 24 };
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let flow = if capture { eCapture } else { eRender };
    let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut out = Vec::new();
    for i in 0..list.GetCount()? {
        let Ok(dev) = list.Item(i) else { continue };
        let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
        let Ok(name) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
        let name = name.to_string();
        let en = props.GetValue(&enum_key).map(|v| v.to_string().to_uppercase()).unwrap_or_default();
        let lower = name.to_lowercase();
        if is_cable(&name) {
            continue; // renamed after the Mac's AirPods, but ours
        }
        if en.starts_with("BTH") || lower.contains("hands-free") || lower.contains("airpods") {
            out.push(name);
        }
    }
    Ok(out)
}

/// Is Windows' default output VB-CABLE (shown under the Mac headset's name):
/// the person chose to hear Windows on the Mac.
pub fn default_output_is_cable() -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        (|| -> windows::core::Result<bool> {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let props = dev.OpenPropertyStore(STGM_READ)?;
            Ok(is_cable(&props.GetValue(&PKEY_Device_FriendlyName)?.to_string()))
        })()
        .unwrap_or(false)
    }
}

/// PKEY_Device_DeviceDesc: the endpoint's own name ("CABLE Output"), the
/// part Windows' Sound settings let you rename.
fn desc_key() -> windows::Win32::Foundation::PROPERTYKEY {
    windows::Win32::Foundation::PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 2 }
}

/// PKEY_AudioEndpoint_FormFactor {1da5d803-d492-4edd-8c23-e0c0ffee7f0e}, 0.
fn form_factor_key() -> windows::Win32::Foundation::PROPERTYKEY {
    windows::Win32::Foundation::PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
        pid: 0,
    }
}

/// The cable's topology pin of a render endpoint: 1 = "CABLE Input"
/// (stereo, FormFactor=1/Speakers, .../Physical_External/1), 2 = "CABLE In
/// 16ch" (FormFactor=2/LineLevel, .../Physical_External/2).  Both share the
/// same kernel wave pin and only one can be open at a time (the other gets
/// 0x8889000A AUDCLNT_E_DEVICE_IN_USE), so Glide must use pin 1 only.
unsafe fn cable_pin(props: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore) -> u32 {
    if let Ok(full) = props.GetValue(&PKEY_Device_FriendlyName) {
        if full.to_string().to_ascii_lowercase().contains("16ch") {
            return 2;
        }
    }
    if let Ok(ff) = props.GetValue(&form_factor_key()) {
        if ff.to_string().trim() == "2" {
            return 2;
        }
    }
    let Ok(n) = props.GetCount() else { return 1 };
    for i in 0..n {
        let mut key = windows::Win32::Foundation::PROPERTYKEY::default();
        if props.GetAt(i, &mut key).is_err() {
            continue;
        }
        let Ok(v) = props.GetValue(&key) else { continue };
        let s = v.to_string().to_ascii_lowercase();
        if let Some(p) = s.find("physical_external/") {
            let tail: String = s[p + 18..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(x) = tail.parse::<u32>() {
                if x > 0 {
                    return x;
                }
            }
        }
        if let Some(p) = s.find("_topo/") {
            let tail: String = s[p + 6..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if let Ok(x) = u32::from_str_radix(&tail, 16) {
                return (x & 0xffff).max(1);
            }
        }
    }
    1
}

/// True if at least one active VB-CABLE render endpoint exists on Windows
/// (checked without opening a WASAPI stream).
pub fn cable_render_present() -> bool {
    main_cable_index().is_some()
}

/// Position of the cable's main playback endpoint ("CABLE Input", pin 1)
/// among the active playback endpoints, in WASAPI's (and cpal's) order.
pub fn main_cable_index() -> Option<usize> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let list = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).ok()?;
        let mut first = None;
        for i in 0..list.GetCount().ok()? {
            let Ok(dev) = list.Item(i) else { continue };
            let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
            let Ok(full) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
            if !is_cable(&full.to_string()) {
                continue;
            }
            if cable_pin(&props) == 1 {
                return Some(i as usize);
            }
            first.get_or_insert(i as usize);
        }
        first
    }
}

/// The cable's extra playback pin keeps (gets back) this name.
pub const EXTRA_PIN_NAME: &str = "CABLE In 16ch";

/// Current own names of the VB-CABLE endpoints: (main playback, capture,
/// extra playback pins).
pub fn cable_names() -> Option<(String, String, Vec<String>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let (mut play, mut rec, mut extra) = (None, None, Vec::new());
        for (flow, capture) in [(eRender, false), (eCapture, true)] {
            let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).ok()?;
            for i in 0..list.GetCount().ok()? {
                let Ok(dev) = list.Item(i) else { continue };
                let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
                let Ok(full) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
                if !is_cable(&full.to_string()) {
                    continue;
                }
                let d = props.GetValue(&desc_key()).map(|v| v.to_string()).unwrap_or_default();
                if capture {
                    rec = Some(d);
                } else if cable_pin(&props) == 1 {
                    play = Some(d);
                } else {
                    extra.push(d);
                }
            }
        }
        Some((play?, rec?, extra))
    }
}

/// Run elevated (`glide.exe --rename-audio <name> <result file>`): give both
/// VB-CABLE endpoints the Mac headset's name, so Windows lists "Eda's
/// AirPods Pro" as an output and as a microphone.
pub fn rename_elevated(name: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let mut done = 0;
        let mut errs = Vec::new();
        for (flow, kind) in [(eRender, "Render"), (eCapture, "Capture")] {
            let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).map_err(|e| e.to_string())?;
            for i in 0..list.GetCount().map_err(|e| e.to_string())? {
                let Ok(dev) = list.Item(i) else { continue };
                let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
                let Ok(full) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
                if !is_cable(&full.to_string()) {
                    continue;
                }
                // Only "CABLE Input" (and the microphone) take the headset's
                // name; the 16-channel pin keeps its own, so Windows lists
                // the headset once.
                let name = if kind == "Render" && cable_pin(&props) != 1 { EXTRA_PIN_NAME } else { name };
                let api = (|| -> windows::core::Result<()> {
                    let w = dev.OpenPropertyStore(STGM_READWRITE)?;
                    w.SetValue(&desc_key(), &lpwstr(name))?;
                    w.Commit()
                })();
                match api {
                    Ok(()) => done += 1,
                    Err(e) => {
                        // Fallback: the endpoint's registry entry.
                        let id = dev.GetId().map(|p| p.to_string().unwrap_or_default()).unwrap_or_default();
                        let guid = id.rsplit('.').next().unwrap_or("").to_string();
                        let key = format!("HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\{kind}\\{guid}\\Properties");
                        let ok = std::process::Command::new("reg")
                            .args(["add", &key, "/v", "{a45c254e-df1c-4efd-8020-67d146a850e0},2", "/t", "REG_SZ", "/d", name, "/f"])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        if ok {
                            done += 1;
                        } else {
                            errs.push(format!("{kind}: {e}; registry too"));
                        }
                    }
                }
            }
        }
        if done == 0 && errs.is_empty() {
            return Err("VB-CABLE not found".into());
        }
        if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) }
    }
}

/// A VT_LPWSTR PROPVARIANT (what PKEY_Device_DeviceDesc holds); freed by
/// PROPVARIANT's Drop (PropVariantClear -> CoTaskMemFree).
unsafe fn lpwstr(s: &str) -> windows::Win32::System::Com::StructuredStorage::PROPVARIANT {
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
    let mut pv = PROPVARIANT::default();
    if p.is_null() {
        return pv;
    }
    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
    let inner = &mut pv.Anonymous.Anonymous;
    inner.vt = windows::Win32::System::Variant::VT_LPWSTR;
    inner.Anonymous.pwszVal = windows::core::PWSTR(p);
    pv
}

/// Ask Windows (one administrator prompt) to rename the cable endpoints.
pub fn request_rename(name: &str, result: &std::path::Path) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let Ok(exe) = std::env::current_exe() else { return false };
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    // Names never contain double quotes (Bluetooth names can, rarely: drop them).
    let args = format!("--rename-audio \"{}\" \"{}\"", name.replace('"', ""), result.display());
    let (verb, file, params) = (w("runas"), w(&exe.to_string_lossy()), w(&args));
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 0) };
    r as isize > 32
}

// ------------------------------------------------ system default device --
#[allow(non_snake_case)]
mod policy {
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;

/// IPolicyConfig (undocumented, stable since Windows 7; what the Sound
/// control panel itself uses): the only way to change Windows' default
/// playback/recording device.  Only SetDefaultEndpoint is called; the other
/// methods are listed for the vtable order.
#[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
pub unsafe trait IPolicyConfig: windows::core::IUnknown {
    fn GetMixFormat(&self, id: windows::core::PCWSTR, fmt: *mut *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn GetDeviceFormat(&self, id: windows::core::PCWSTR, def: i32, fmt: *mut *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn ResetDeviceFormat(&self, id: windows::core::PCWSTR) -> windows::core::HRESULT;
    fn SetDeviceFormat(&self, id: windows::core::PCWSTR, a: *mut std::ffi::c_void, b: *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn GetProcessingPeriod(&self, id: windows::core::PCWSTR, def: i32, a: *mut i64, b: *mut i64) -> windows::core::HRESULT;
    fn SetProcessingPeriod(&self, id: windows::core::PCWSTR, a: *mut i64) -> windows::core::HRESULT;
    fn GetShareMode(&self, id: windows::core::PCWSTR, mode: *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn SetShareMode(&self, id: windows::core::PCWSTR, mode: *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn GetPropertyValue(&self, id: windows::core::PCWSTR, key: *const std::ffi::c_void, pv: *mut std::ffi::c_void) -> windows::core::HRESULT;
    fn SetPropertyValue(&self, id: windows::core::PCWSTR, key: *const std::ffi::c_void, pv: *const std::ffi::c_void) -> windows::core::HRESULT;
    fn SetDefaultEndpoint(&self, id: windows::core::PCWSTR, role: ERole) -> windows::core::HRESULT;
    fn SetEndpointVisibility(&self, id: windows::core::PCWSTR, visible: i32) -> windows::core::HRESULT;
}


const CLSID_POLICY_CONFIG: windows::core::GUID = windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Make the device with this friendly name ("Kulaklıklar (KEFINE )", as
/// the Glide panel lists it) Windows' default for every app and for calls
/// (all three roles), like choosing it in Windows' Sound settings.
pub fn set_default_device(name: &str, capture: bool) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let list = en.EnumAudioEndpoints(if capture { eCapture } else { eRender }, DEVICE_STATE_ACTIVE).map_err(|e| e.to_string())?;
        let mut id = None;
        for i in 0..list.GetCount().map_err(|e| e.to_string())? {
            let Ok(dev) = list.Item(i) else { continue };
            let Ok(props) = dev.OpenPropertyStore(STGM_READ) else { continue };
            let Ok(full) = props.GetValue(&PKEY_Device_FriendlyName) else { continue };
            if full.to_string() == name {
                id = dev.GetId().ok();
                break;
            }
        }
        let id = id.ok_or_else(|| format!("{name:?} not found"))?;
        let pc: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let pid = windows::core::PCWSTR(id.0);
        let mut r = Ok(());
        for role in [eConsole, eMultimedia, eCommunications] {
            if let Err(e) = pc.SetDefaultEndpoint(pid, role).ok() {
                r = Err(e.to_string());
            }
        }
        CoTaskMemFree(Some(id.0 as _));
        r
    }
}
}
pub use policy::set_default_device;
