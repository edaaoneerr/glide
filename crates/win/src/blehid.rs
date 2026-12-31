//! The PC as a Bluetooth LE mouse + keyboard for the Mac, only to wake it.
//!
//! A sleeping Mac answers neither the network (Wake-on-LAN is unreliable on
//! MacBooks) nor Glide's connection, but it does wake for a paired Bluetooth
//! mouse.  This publishes a standard "HID over GATT" service; the Mac pairs
//! with it once.  Normal input never goes this way: it is only a wake signal.

use glide_core::{info, warn};
use std::sync::Mutex;
use windows::core::{Error, GUID, HSTRING};
use windows::Devices::Bluetooth::BluetoothAdapter;
use windows::Devices::Bluetooth::BluetoothError;
use windows::Devices::Bluetooth::GenericAttributeProfile::*;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};

/// Bluetooth SIG 16-bit id on the base UUID.
fn sig(id: u16) -> GUID {
    GUID::from_u128(0x0000_0000_0000_1000_8000_0080_5F9B_34FB | ((id as u128) << 96))
}

/// Report 1 = keyboard (modifiers, reserved, 6 keys); report 2 = mouse
/// (3 buttons, x, y, wheel).
const REPORT_MAP: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08,
    0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65,
    0x81, 0x00, 0xC0, //
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01,
    0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81,
    0x25, 0x7F, 0x75, 0x08, 0x95, 0x03, 0x81, 0x06, 0xC0, 0xC0,
];

fn buf(b: &[u8]) -> windows::core::Result<IBuffer> {
    let w = DataWriter::new()?;
    w.WriteBytes(b)?;
    w.DetachBuffer()
}

fn err(what: &str) -> impl Fn(Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

pub struct BleHid {
    provider: GattServiceProvider,
    keyboard: GattLocalCharacteristic,
    mouse: GattLocalCharacteristic,
    // Kept alive: Windows drops characteristics nobody references.
    _others: Vec<GattLocalCharacteristic>,
}

/// What this PC's Bluetooth can do, for the log.
pub fn adapter_report() -> Result<bool, String> {
    let a = BluetoothAdapter::GetDefaultAsync().and_then(|o| o.get()).map_err(err("no Bluetooth adapter"))?;
    let le = a.IsLowEnergySupported().unwrap_or(false);
    let per = a.IsPeripheralRoleSupported().unwrap_or(false);
    let on = a.GetRadioAsync().and_then(|o| o.get()).and_then(|r| r.State()).map(|s| s.0 == 1).unwrap_or(false);
    info!("bluetooth: low energy {le}, peripheral role {per}, radio on {on}");
    if !on {
        return Err("Bluetooth is off".into());
    }
    Ok(le && per)
}

fn characteristic(svc: &GattLocalService, id: u16, props: GattCharacteristicProperties, value: Option<&[u8]>, encrypted: bool) -> Result<GattLocalCharacteristic, String> {
    let what = format!("characteristic {id:04x}");
    (|| {
        let p = GattLocalCharacteristicParameters::new()?;
        p.SetCharacteristicProperties(props)?;
        let level = if encrypted { GattProtectionLevel::EncryptionRequired } else { GattProtectionLevel::Plain };
        p.SetReadProtectionLevel(level)?;
        p.SetWriteProtectionLevel(level)?;
        if let Some(v) = value {
            p.SetStaticValue(&buf(v)?)?;
        }
        let r = svc.CreateCharacteristicAsync(sig(id), &p)?.get()?;
        if r.Error()? != BluetoothError::Success {
            return Err(Error::new(windows::core::HRESULT(-1), format!("BluetoothError {}", r.Error()?.0)));
        }
        r.Characteristic()
    })()
    .map_err(|e: Error| format!("{what}: {e}"))
}

/// Answer reads with `value` (for characteristics whose value may change).
fn answer_reads(c: &GattLocalCharacteristic, value: &'static [u8]) -> Result<(), String> {
    c.ReadRequested(&TypedEventHandler::new(move |_, a: windows::core::Ref<GattReadRequestedEventArgs>| {
        let Some(a) = a.as_ref() else { return Ok(()) };
        let d = a.GetDeferral()?;
        if let Ok(r) = a.GetRequestAsync().and_then(|o| o.get()) {
            let _ = r.RespondWithValue(&buf(value)?);
        }
        d.Complete()
    }))
    .map(|_| ())
    .map_err(err("read handler"))
}

/// Accept writes (protocol mode, control point): logged, nothing to do.
fn accept_writes(c: &GattLocalCharacteristic, name: &'static str) -> Result<(), String> {
    c.WriteRequested(&TypedEventHandler::new(move |_, a: windows::core::Ref<GattWriteRequestedEventArgs>| {
        let Some(a) = a.as_ref() else { return Ok(()) };
        let d = a.GetDeferral()?;
        if let Ok(r) = a.GetRequestAsync().and_then(|o| o.get()) {
            if let Ok(v) = r.Value().and_then(|b| DataReader::FromBuffer(&b)) {
                info!("bluetooth: {name} = {:?}", v.ReadByte().ok());
            }
            if r.Option()? == GattWriteOption::WriteWithResponse {
                let _ = r.Respond();
            }
        }
        d.Complete()
    }))
    .map(|_| ())
    .map_err(err("write handler"))
}

fn report(svc: &GattLocalService, id: u8, idle: &'static [u8]) -> Result<GattLocalCharacteristic, String> {
    let c = characteristic(svc, 0x2A4D, GattCharacteristicProperties::Read | GattCharacteristicProperties::Notify, None, true)?;
    (|| {
        let p = GattLocalDescriptorParameters::new()?;
        p.SetReadProtectionLevel(GattProtectionLevel::EncryptionRequired)?;
        p.SetStaticValue(&buf(&[id, 1])?)?; // report id, 1 = input report
        let r = c.CreateDescriptorAsync(sig(0x2908), &p)?.get()?;
        if r.Error()? != BluetoothError::Success {
            return Err(Error::new(windows::core::HRESULT(-1), format!("BluetoothError {}", r.Error()?.0)));
        }
        Ok(())
    })()
    .map_err(err("report reference"))?;
    answer_reads(&c, idle)?;
    c.SubscribedClientsChanged(&TypedEventHandler::new(move |s: windows::core::Ref<GattLocalCharacteristic>, _| {
        let n = s.as_ref().and_then(|s| s.SubscribedClients().ok()).and_then(|v| v.Size().ok()).unwrap_or(0);
        info!("bluetooth: report {id} has {n} listener(s)");
        Ok(())
    }))
    .map_err(err("subscribe handler"))?;
    Ok(c)
}

impl BleHid {
    /// Publish the service and advertise it.  `discoverable`: visible in the
    /// Mac's Bluetooth settings (pairing); otherwise only paired Macs matter.
    pub fn start(discoverable: bool) -> Result<BleHid, String> {
        if !adapter_report()? {
            return Err("this PC's Bluetooth cannot act as a device (peripheral role)".into());
        }
        let r = GattServiceProvider::CreateAsync(sig(0x1812)).and_then(|o| o.get()).map_err(err("HID service"))?;
        let e = r.Error().map_err(err("HID service"))?;
        if e != BluetoothError::Success {
            return Err(format!("Windows refused the HID service: BluetoothError {}", e.0));
        }
        let provider = r.ServiceProvider().map_err(err("HID service"))?;
        let svc = provider.Service().map_err(err("HID service"))?;
        let read = GattCharacteristicProperties::Read;
        let wnr = GattCharacteristicProperties::WriteWithoutResponse;
        let mut others = Vec::new();
        // HID 1.11, no country, RemoteWake | NormallyConnectable.
        others.push(characteristic(&svc, 0x2A4A, read, Some(&[0x11, 0x01, 0x00, 0x03]), true)?);
        others.push(characteristic(&svc, 0x2A4B, read, Some(REPORT_MAP), true)?);
        let cp = characteristic(&svc, 0x2A4C, wnr, None, true)?;
        accept_writes(&cp, "control point (0 = suspend)")?;
        others.push(cp);
        let pm = characteristic(&svc, 0x2A4E, read | wnr, None, false)?;
        answer_reads(&pm, &[1])?; // report protocol
        accept_writes(&pm, "protocol mode")?;
        others.push(pm);
        let keyboard = report(&svc, 1, &[0; 8])?;
        let mouse = report(&svc, 2, &[0; 4])?;

        provider
            .AdvertisementStatusChanged(&TypedEventHandler::new(|_, a: windows::core::Ref<GattServiceProviderAdvertisementStatusChangedEventArgs>| {
                if let Some(a) = a.as_ref() {
                    info!("bluetooth: advertising status {} error {}", a.Status()?.0, a.Error()?.0);
                }
                Ok(())
            }))
            .map_err(err("advertising handler"))?;
        let h = BleHid { provider, keyboard, mouse, _others: others };
        h.advertise(discoverable)?;
        Ok(h)
    }

    pub fn advertise(&self, discoverable: bool) -> Result<(), String> {
        let p = GattServiceProviderAdvertisingParameters::new().map_err(err("advertising"))?;
        p.SetIsConnectable(true).map_err(err("advertising"))?;
        p.SetIsDiscoverable(discoverable).map_err(err("advertising"))?;
        self.provider.StartAdvertisingWithParameters(&p).map_err(err("advertising"))
    }

    /// Macs listening right now.
    pub fn listeners(&self) -> u32 {
        self.mouse.SubscribedClients().and_then(|v| v.Size()).unwrap_or(0)
    }

    /// Names/ids of the listeners, for the log.
    pub fn listener_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(v) = self.mouse.SubscribedClients() {
            for i in 0..v.Size().unwrap_or(0) {
                if let Ok(id) = v.GetAt(i).and_then(|c| c.Session()).and_then(|s| s.DeviceId()).and_then(|d| d.Id()) {
                    out.push(HSTRING::to_string(&id));
                }
            }
        }
        out
    }

    fn notify(&self, c: &GattLocalCharacteristic, b: &[u8]) -> Result<u32, String> {
        let r = c.NotifyValueAsync(&buf(b).map_err(err("notify"))?).and_then(|o| o.get()).map_err(err("notify"))?;
        let mut ok = 0;
        for i in 0..r.Size().unwrap_or(0) {
            match r.GetAt(i).and_then(|x| x.Status()) {
                Ok(GattCommunicationStatus::Success) => ok += 1,
                Ok(s) => warn!("bluetooth: notify status {}", s.0),
                Err(e) => warn!("bluetooth: notify {e}"),
            }
        }
        Ok(ok)
    }

    /// A tiny mouse move, there and back.
    pub fn nudge(&self) -> Result<u32, String> {
        let mut n = 0;
        for x in [4i8, -4] {
            n = self.notify(&self.mouse, &[0, x as u8, 0, 0])?;
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        Ok(n)
    }

    /// Left Shift pressed and released: types nothing.
    pub fn tap_shift(&self) -> Result<u32, String> {
        self.notify(&self.keyboard, &[0x02, 0, 0, 0, 0, 0, 0, 0])?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        self.notify(&self.keyboard, &[0; 8])
    }

    pub fn stop(&self) {
        let _ = self.provider.StopAdvertising();
    }
}

impl Drop for BleHid {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One instance for the whole app.
pub static HID: Mutex<Option<BleHid>> = Mutex::new(None);
