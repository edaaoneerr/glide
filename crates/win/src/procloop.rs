//! What Windows plays, captured for the Mac: process loopback of every
//! process except Glide itself (Windows 10 2004 / build 19041 and later).
//!
//! Unlike an endpoint loopback this does not depend on which output device
//! is chosen, and it leaves out Glide's own playback (the Mac's microphone
//! going into VB-CABLE), so the Mac never hears its own microphone back.

use glide_core::audio::{FRAMES, RATE};
use glide_core::warn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{implement, Interface, Ref};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

#[implement(IActivateAudioInterfaceCompletionHandler, windows::Win32::System::Com::IAgileObject)]
struct Done(HANDLE);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _op: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        unsafe { SetEvent(self.0) }
    }
}

impl windows::Win32::System::Com::IAgileObject_Impl for Done_Impl {}

/// Capture until `stop`; every FRAMES stereo 48 kHz 16-bit frames go to `send`.
pub fn run(stop: Arc<AtomicBool>, mut send: impl FnMut(&[i16])) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let client = activate().map_err(|e| format!("process loopback: {e}"))?;
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                200_000, // 20 ms
                0,
                &wfx,
                None,
            )
            .map_err(|e| format!("Initialize: {e}"))?;
        let ev = CreateEventW(None, false, false, None).map_err(|e| e.to_string())?;
        let r = (|| -> Result<(), String> {
            client.SetEventHandle(ev).map_err(|e| format!("SetEventHandle: {e}"))?;
            let cap: IAudioCaptureClient = client.GetService().map_err(|e| format!("GetService: {e}"))?;
            client.Start().map_err(|e| format!("Start: {e}"))?;
            let mut acc: Vec<i16> = Vec::with_capacity(FRAMES * 8);
            while !stop.load(Ordering::Relaxed) {
                if WaitForSingleObject(ev, 10) != WAIT_OBJECT_0 {
                    // 10 ms idle tick while Windows is silent (used to pace
                    // Glide's own sound-test chime / monitor over K_WIN_OUT).
                    send(&[]);
                    continue;
                }
                loop {
                    let n = cap.GetNextPacketSize().map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    let mut data = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).map_err(|e| e.to_string())?;
                    let len = frames as usize * 2;
                    if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                        acc.extend(std::iter::repeat(0i16).take(len));
                    } else {
                        acc.extend_from_slice(std::slice::from_raw_parts(data as *const i16, len));
                    }
                    let _ = cap.ReleaseBuffer(frames);
                    while acc.len() >= FRAMES * 2 {
                        send(&acc[..FRAMES * 2]);
                        acc.drain(..FRAMES * 2);
                    }
                }
            }
            let _ = client.Stop();
            Ok(())
        })();
        let _ = CloseHandle(ev);
        r
    }
}

unsafe fn activate() -> windows::core::Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let mut pv = PROPVARIANT::default();
    {
        let inner = &mut pv.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
        inner.Anonymous.blob.pBlobData = &mut params as *mut _ as *mut u8;
    }
    let ev = CreateEventW(None, true, false, None)?;
    let handler: IActivateAudioInterfaceCompletionHandler = Done(ev).into();
    let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&pv), &handler);
    // The blob points at `params` on our stack: don't let PROPVARIANT's
    // Drop free it.
    std::mem::forget(pv);
    let op = match op {
        Ok(o) => o,
        Err(e) => {
            let _ = CloseHandle(ev);
            return Err(e);
        }
    };
    let waited = WaitForSingleObject(ev, 5000);
    let _ = CloseHandle(ev);
    if waited != WAIT_OBJECT_0 {
        warn!("process loopback: activation timed out");
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
    }
    let mut hr = windows::core::HRESULT(0);
    let mut unk = None;
    op.GetActivateResult(&mut hr, &mut unk)?;
    hr.ok()?;
    unk.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?.cast()
}
