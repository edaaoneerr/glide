//! Microphone of a headset on the Mac, for Windows apps: the Mac sends it
//! here and it is played into VB-CABLE ("CABLE Input"); Windows apps pick
//! "CABLE Output" as their microphone.  Windows has no virtual microphone of
//! its own and a driver of ours would need a Microsoft signature, so the
//! free VB-CABLE driver is used (downloaded from vb-audio.com on request).
//!
//! The Mac captures its headset microphone only while a Windows app
//! records from "CABLE Output" (a Bluetooth headset switches to its low
//! quality call mode while its microphone is open).

use monkvm_core::{info, warn};
use windows::core::Interface;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

pub const PLAY_NAME: &str = "CABLE Input";
const REC_NAME: &str = "CABLE Output";

/// Is an app (other than monkvm) recording from "CABLE Output" right now?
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
        if !v.to_string().contains(REC_NAME) {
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
        let dir = std::env::temp_dir().join("monkvm-vbcable");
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
/// as soon as monkvm opens it here: those are never opened automatically.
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
        if en.starts_with("BTH") || lower.contains("hands-free") || lower.contains("airpods") {
            out.push(name);
        }
    }
    Ok(out)
}
