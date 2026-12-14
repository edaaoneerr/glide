//! Messages between the Windows host and the macOS agent.
//! Serialized with postcard (compact, ~5-15 bytes per input event) and sent
//! inside encrypted Noise frames.

use crate::layout::{Dir, OsDisplay};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HostMsg {
    Welcome { version: u32 },
    /// Displays (by key) the Mac cursor may use; everything else shows Windows.
    /// `park` = where to hide the Mac cursor while Windows has control.
    Visible { keys: Vec<String>, park: Option<(f64, f64)> },
    /// Mac takes control; cursor appears at (x, y) in Mac global coordinates.
    Enter { x: f64, y: f64 },
    /// Windows takes control back: release everything, hide cursor.
    Leave,
    /// Relative mouse motion, already scaled to Mac points.
    Move { dx: f32, dy: f32 },
    /// Absolute warp inside the Mac (physical arrangement differs from macOS').
    Warp { x: f64, y: f64 },
    /// 1 left, 2 right, 3 middle, 4 back, 5 forward
    Button { button: u8, down: bool },
    /// Wheel in notches (120 = one notch on Windows); y positive = away from user.
    Wheel { dx: i32, dy: i32 },
    /// HID usage (see keymap), physical position.  `repeat` = typematic repeat.
    Key { hid: u16, down: bool, repeat: bool },
    Clipboard { text: String },
    Ping { seq: u32 },
    Pong { seq: u32 },
    /// Request a diagnostics snapshot (agent replies with Diag).
    DiagRequest,
    /// Hotkeys, so they also work from a keyboard attached to the Mac
    /// (MacBook keyboard).  (label, MOD_* bits, HID usage); index = position.
    Hotkeys { list: Vec<(String, u8, u16)> },
    /// Status line for the Mac menu bar.
    Status { text: String },
    /// One chunk of a rich clipboard transfer (see clip.rs).
    ClipChunk { id: u32, last: bool, data: Vec<u8> },
    /// Audio routes; the key encrypts UDP audio for this connection.
    Audio { routes: crate::audio::Routes, key: Vec<u8>, port: u16, buffer_ms: u32, mic_device: String },
    /// Panel state (JSON, see hub::ui_state) while the Mac panel is open.
    UiState { json: String },
    /// Turn the displays off (`on` false) unless the Mac was used locally in
    /// the last `idle_secs`, or wake them.  (Added in protocol 2 builds
    /// >= 0.1.31; only sent when the feature is on.)
    Power { on: bool, idle_secs: u32 },
    /// The Mac's own mouse/keyboard now drive Windows (`on`): forward them
    /// (RMove ...) and keep them away from the Mac.  (>= 0.1.32)
    Remote { on: bool },
    /// Name of the Windows microphone sent to the Mac; the Mac's virtual
    /// microphone shows this name.  (>= 0.1.52)
    MicName { name: String },
    /// Where the headset is: "auto" (the Mac decides: a Bluetooth output on
    /// the Mac = headset on the Mac), "win" or "mac".  Only sent when not
    /// "auto".  (>= 0.1.62)
    Headset { mode: String },
    /// Keep the Mac from idle *system* sleep while connected (its displays
    /// still turn off together with Windows' when `[power]` is on), so the
    /// Windows mouse can always wake it.  (>= 0.1.71)
    KeepAwake { on: bool },
    /// Put the Mac to sleep now (panel button on Windows).  (>= 0.1.71)
    SleepNow,
    /// Install this Glide version on the Mac (same as its panel's update
    /// button), so both sides can be updated from Windows.  (>= 0.1.75)
    UpdateTo { version: String },
    /// Preferred main display (full EDID id with aliases, e.g. "GSM5CEC|GSM5CEB")
    /// and physical monitor layout `(id, x, y, w, h)` so the Mac sets the right
    /// primary display and aligns external displays to match the desk.
    Primary { id: String, layout: Vec<(String, f64, f64, f64, f64)> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentMsg {
    Hello { version: u32, name: String },
    Displays { displays: Vec<OsDisplay> },
    /// Cursor pushed past the edge of the visible area at (x, y) on `display`.
    Edge { display: String, x: f64, y: f64, dir: Dir },
    Clipboard { text: String },
    /// A hotkey pressed on a keyboard attached to the Mac (MacBook keyboard).
    Hotkey { index: u32 },
    Ping { seq: u32 },
    Pong { seq: u32 },
    Diag { text: String },
    /// The Mac cursor moved to another display (sent only on change).
    Cursor { display: String, x: f64, y: f64 },
    /// Accessibility permission missing: input cannot be injected.
    PermissionMissing { what: String },
    /// One chunk of a rich clipboard transfer (see clip.rs).
    ClipChunk { id: u32, last: bool, data: Vec<u8> },
    /// Mac audio state for the status line ("ok" false = problem to show).
    AudioState { ok: bool, text: String },
    /// Toggle a headset route from the Mac menu (true = output, false = mic).
    AudioToggle { output: bool },
    /// A command from the Mac panel (JSON, see hub::ui_command).
    UiCommand { json: String },
    /// The Mac's OWN mouse pushed past the edge at (x, y) on `display`
    /// (Windows has control, or not: either way it asks to cross).  (>= 0.1.32)
    LocalEdge { display: String, x: f64, y: f64, dir: Dir },
    /// Input from the Mac's own devices while HostMsg::Remote is on.
    /// Motion in Mac points (accelerated by macOS).
    RMove { dx: f32, dy: f32 },
    /// 1 left, 2 right, 3 middle, 4 back, 5 forward
    RButton { button: u8, down: bool },
    /// Windows wheel units (120 = one notch); y positive = scroll up.
    RWheel { dx: i32, dy: i32 },
    /// HID usage, physical position.
    RKey { hid: u16, down: bool },
    /// The Mac's current output device, and whether it is Bluetooth (a
    /// headset): Windows names its VB-CABLE output/microphone after it.
    MacAudio { output: String, bluetooth: bool },
}

pub fn encode<T: Serialize>(m: &T) -> Vec<u8> {
    postcard::to_stdvec(m).expect("serialize")
}

pub fn decode<'a, T: Deserialize<'a>>(b: &'a [u8]) -> Result<T, String> {
    postcard::from_bytes(b).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn small_and_roundtrip() {
        let m = HostMsg::Move { dx: 3.0, dy: -1.5 };
        let b = encode(&m);
        assert!(b.len() <= 9, "{}", b.len());
        assert_eq!(decode::<HostMsg>(&b).unwrap(), m);
        let k = HostMsg::Key { hid: 0x3A, down: true, repeat: false };
        assert!(encode(&k).len() <= 5);
        let e = AgentMsg::Edge { display: "GSM5CEC".into(), x: 0.0, y: 1.0, dir: Dir::Left };
        assert_eq!(decode::<AgentMsg>(&encode(&e)).unwrap(), e);
        let r = AgentMsg::RMove { dx: 2.5, dy: -1.0 };
        assert!(encode(&r).len() <= 10);
        assert_eq!(decode::<AgentMsg>(&encode(&r)).unwrap(), r);
        let p = HostMsg::Primary {
            id: "GSM5CEC|GSM5CEB".into(),
            layout: vec![("AUS2723|AUS2722".into(), 0.0, 0.0, 2560.0, 1440.0), ("GSM5CEC|GSM5CEB".into(), 2560.0, 0.0, 2560.0, 1440.0)],
        };
        assert_eq!(decode::<HostMsg>(&encode(&p)).unwrap(), p);
    }
}

/// Messages on the pairing channel (see net::pair_*).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PairMsg {
    /// Mac -> Windows: who is asking.
    Request { name: String },
    /// Windows -> Mac: accepted; the long-term key and the host's TCP port.
    Accepted { key: String, port: u16, host_name: String },
    Rejected,
}
