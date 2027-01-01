//! Configuration (TOML).  One file per computer:
//!   Windows: %APPDATA%\glide\config.toml
//!   macOS:   ~/Library/Application Support/glide/config.toml
//!
//! The Windows host owns the monitor layout and hotkeys.  The Mac agent only
//! needs `[network]` and its local `[mac]` options.  Hotkeys configured on the
//! host also work on the Mac: while the Mac is controlled, every key still
//! passes through the Windows host first.

use crate::hotkey::Hotkey;
use crate::layout::{Computer, ControlSpec, Monitor, Rect, SourceOp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub network: Network,
    pub input: Input,
    pub mac: MacOpts,
    #[serde(rename = "monitor")]
    pub monitors: Vec<MonitorCfg>,
    #[serde(rename = "hotkey")]
    pub hotkeys: Vec<HotkeyCfg>,
    pub detect: Detect,
    pub layout_editor: Editor,
    pub audio: AudioCfg,
    pub windows: WindowsOpts,
    pub power: PowerCfg,
}

/// Turning the monitors off together.  A monitor connected to both
/// computers only sleeps when neither sends a picture, so when one computer
/// turns its displays off the other one is told to do the same.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PowerCfg {
    /// "off" (each computer on its own), "windows" (follow the display
    /// timeout set in Windows) or "custom" (`minutes` without input on
    /// either computer).
    pub mode: String,
    pub minutes: u32,
}

impl Default for PowerCfg {
    fn default() -> Self {
        PowerCfg { mode: "off".into(), minutes: 5 }
    }
}

/// Windows desktop behaviour when a monitor shows the Mac.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsOpts {
    /// The main display follows the monitors Windows can see: the configured
    /// primary (`mac.primary` ids) when visible, otherwise the remaining one.
    pub primary_follows: bool,
    /// Move windows off monitors that show the Mac, and back when they return.
    pub move_windows: bool,
}

impl Default for WindowsOpts {
    fn default() -> Self {
        WindowsOpts { primary_follows: true, move_windows: true }
    }
}

/// Headset sharing.  The headset is attached to Windows; Mac sound can be
/// played in it and its microphone can feed a virtual microphone on the Mac.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioCfg {
    /// What the headset plays: "win" (only Windows), "mac" (Windows + Mac,
    /// the default) or "maconly" (only Mac: Windows app sounds are muted).
    pub output: String,
    /// Where the headset microphone goes: "win" or "mac".
    pub mic: String,
    /// Windows playback/capture device (name substring); empty = default device.
    pub win_output_device: String,
    pub win_input_device: String,
    /// Mac virtual microphone device (name substring), e.g. "BlackHole".
    pub mac_mic_device: String,
    /// Jitter buffer target (ms).  Lower = less delay, more risk of crackles.
    pub buffer_ms: u32,
    pub port: u16,
    /// Where the headset is: "auto" (a Bluetooth headset on the Mac counts
    /// as "mac"), "win" (headset on the PC) or "mac" (headset on the Mac:
    /// Mac sound stays on the Mac, Windows sound is played there too).
    pub headset: String,
}

impl Default for AudioCfg {
    fn default() -> Self {
        AudioCfg {
            output: "mac".into(),
            mic: "win".into(),
            win_output_device: String::new(),
            win_input_device: String::new(),
            mac_mic_device: "BlackHole".into(),
            buffer_ms: 30,
            port: crate::audio::DEFAULT_PORT,
            headset: "auto".into(),
        }
    }
}

impl AudioCfg {
    pub fn routes(&self) -> crate::audio::Routes {
        crate::audio::Routes { out_to_mac: self.output == "mac" || self.output == "maconly", mic_to_mac: self.mic == "mac" }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Network {
    /// Host (Windows): address to listen on.
    pub listen: String,
    /// Agent (Mac): address of the Windows host.
    pub host: String,
    /// Shared 32-byte secret, base64.  Generated on first start of the host;
    /// copy it to the Mac config.  Only peers that know it can connect.
    pub key: String,
    /// Heartbeat interval (ms).  Control returns to Windows after 4 missed beats.
    pub heartbeat_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    /// Mouse counts -> Mac pixels.  0 = derive from the Windows pointer speed
    /// setting (same feel as on Windows with "Enhance pointer precision" off).
    pub mac_pointer_speed: f64,
    /// Lines scrolled on the Mac per wheel notch.
    pub mac_scroll_lines: f64,
    pub mac_invert_scroll: bool,
    /// Counts the mouse must push against an edge before switching (0 = instant).
    pub edge_threshold: i32,
    /// Do not leave Windows by the screen edge while a fullscreen app (game)
    /// is in the foreground.  Hotkeys still work.
    pub block_edge_when_fullscreen: bool,
    /// Max rate of mouse-move packets to the Mac (Hz).  Deltas in between are
    /// summed, nothing is lost.
    pub max_move_rate_hz: u32,
    /// The Mac's own mouse/trackpad and keyboard may cross to Windows at a
    /// screen edge (they then drive Windows until a Windows device is used
    /// or the cursor goes back).
    pub mac_input_to_windows: bool,
    /// Mac points -> Windows pixels for that direction.
    pub mac_input_speed: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MacOpts {
    /// Swap the two ISO keys (§/< and `) if they come out swapped on the Mac.
    pub swap_iso_keys: bool,
    /// Keyboard type stamped on injected key events (40 ANSI, 41 ISO, 42 JIS).
    pub keyboard_type: i64,
    /// Remap keys on the Mac side, e.g. { LCtrl = "LGui", LGui = "LCtrl" }.
    pub remap: BTreeMap<String, String>,
    /// Keep the Mac's own trackpad/mouse out of displays that show Windows.
    pub confine_local_cursor: bool,
    /// EDID id of the display that must be the Mac's main display (menu bar,
    /// Dock) whenever it is connected.  macOS often moves "main" to another
    /// display when a monitor disappears during an input switch and does not
    /// move it back.  Empty = leave macOS alone.
    pub primary: String,
    /// When only some monitors show the Mac, make one of them the main
    /// display (the configured primary if it is among them).
    pub primary_follows: bool,
    /// Move windows off displays that show Windows, and back later.
    pub move_windows: bool,
    /// A fast monitor (about 4K 240 Hz or 1440p 480 Hz and up) can take both
    /// display engines of a Mac and leave the next monitor dark.  Once that
    /// happened, hide its fastest modes from macOS so that both work.
    pub share_engines: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Detect {
    /// Re-read monitor inputs over DDC when displays change (event driven).
    pub on_display_change: bool,
    /// Additionally poll monitor inputs every N seconds (0 = never).  DDC reads
    /// use the GPU's I2C bus; polling is off by default to keep games smooth.
    pub poll_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Editor {
    /// Local-only port of the layout editor (http://127.0.0.1:<port>/).
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MonitorCfg {
    pub name: String,
    /// EDID id ("GSM5CEC"), optionally "#serial".  "BUILTIN" = MacBook panel.
    /// Several ids separated by '|': monitors report a different product
    /// code on each input.  Unknown variants are learned automatically.
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// "mac" for a panel that always shows the Mac (MacBook built-in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<String>,
    /// How to switch this monitor's input, tried in order until one works.
    #[serde(default, rename = "switch")]
    pub switches: Vec<SwitchCfg>,
    /// How to read the current input (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<ReadCfg>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SwitchCfg {
    /// "win" or "mac": the computer this switch shows.
    pub to: String,
    /// "nvapi" (NVIDIA I2C, needed for the LG alt code), "ddc" (standard
    /// DDC/CI via Windows dxva2), or "command" (run an external program).
    pub method: String,
    #[serde(default)]
    pub vcp: u8,
    #[serde(default)]
    pub value: u16,
    /// DDC source address for nvapi (0x50 = LG alternate protocol, 0x51 = standard).
    #[serde(default = "default_src")]
    pub source_addr: u8,
    /// For method = "command".  `{winddc_index}` is replaced with the monitor's
    /// current winddc --display number (found by EDID, never hard coded).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
}

fn default_src() -> u8 {
    0x51
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReadCfg {
    /// "ddc" or "nvapi"
    pub method: String,
    pub vcp: u8,
    #[serde(default = "default_src")]
    pub source_addr: u8,
    /// Value read -> computer.  Values are compared on the low byte too,
    /// because some monitors report 0x0F for 0x1F etc.
    pub win: Vec<u16>,
    pub mac: Vec<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HotkeyCfg {
    /// "Ctrl+Alt+F1", "XButton2", "Ctrl+XButton1", "F13" ...
    pub keys: String,
    /// monitor name -> "win" | "mac" | "toggle" | "keep"
    #[serde(default)]
    pub sources: BTreeMap<String, String>,
    /// "win" | "mac" | "dynamic" | "keep"
    #[serde(default = "default_control")]
    pub control: String,
    /// Headset output: "win" | "mac" | "toggle" (empty = unchanged).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audio_output: String,
    /// Headset microphone: "win" | "mac" | "toggle" (empty = unchanged).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audio_mic: String,
}

fn default_control() -> String {
    "dynamic".into()
}

impl Default for Network {
    fn default() -> Self {
        Network {
            listen: format!("0.0.0.0:{}", crate::DEFAULT_PORT),
            // Found on the network by pairing (or set in the panel / --set-host).
            host: String::new(),
            key: String::new(),
            heartbeat_ms: 500,
        }
    }
}

impl Default for Input {
    fn default() -> Self {
        Input {
            mac_pointer_speed: 0.0,
            mac_scroll_lines: 3.0,
            mac_invert_scroll: false,
            edge_threshold: 0,
            block_edge_when_fullscreen: false,
            max_move_rate_hz: 1000,
            mac_input_to_windows: true,
            mac_input_speed: 1.0,
        }
    }
}

impl Default for MacOpts {
    fn default() -> Self {
        // `primary` empty: learned once from the display that is main while
        // every monitor is visible (see `learn_primary`).
        MacOpts { swap_iso_keys: false, keyboard_type: 41, remap: BTreeMap::new(), confine_local_cursor: true, primary: String::new(), primary_follows: true, move_windows: true, share_engines: true }
    }
}

impl Default for Detect {
    fn default() -> Self {
        Detect { on_display_change: true, poll_secs: 0 }
    }
}

impl Default for Editor {
    fn default() -> Self {
        Editor { port: 24811 }
    }
}

fn sw(to: &str, method: &str, vcp: u8, value: u16, src: u8, command: &str) -> SwitchCfg {
    SwitchCfg { to: to.into(), method: method.into(), vcp, value, source_addr: src, command: command.into() }
}

fn hk2(keys: &str, a: (&str, &str), b: (&str, &str), control: &str) -> HotkeyCfg {
    let mut sources = BTreeMap::new();
    for (name, op) in [a, b] {
        if !name.is_empty() && op != "keep" {
            sources.insert(name.to_string(), op.to_string());
        }
    }
    HotkeyCfg { keys: keys.into(), sources, control: control.into(), audio_output: String::new(), audio_mic: String::new() }
}

/// Default hotkeys for a list of monitor names, ordered left to right.
///
/// * Ctrl+Alt+F1 / F2: every monitor (and keyboard/mouse) to Windows / Mac.
/// * Two monitors: F3 = right on Mac, left on Windows; F4 = the opposite;
///   F5 / F6 toggle the right / left monitor; F7 toggles both.
/// * Other counts: F5, F6, ... toggle each monitor (left to right).
/// * Ctrl+Alt+F11 / F12: only keyboard/mouse to Windows / Mac.
pub fn default_hotkeys(names: &[String]) -> Vec<HotkeyCfg> {
    let all = |op: &str| {
        let mut m = BTreeMap::new();
        for n in names {
            m.insert(n.clone(), op.to_string());
        }
        m
    };
    let mk = |keys: &str, sources: BTreeMap<String, String>, control: &str| HotkeyCfg {
        keys: keys.into(),
        sources,
        control: control.into(),
        audio_output: String::new(),
        audio_mic: String::new(),
    };
    let mut v = Vec::new();
    if !names.is_empty() {
        v.push(mk("Ctrl+Alt+F1", all("win"), "win"));
        v.push(mk("Ctrl+Alt+F2", all("mac"), "mac"));
    }
    if names.len() == 2 {
        let (l, r) = (names[0].as_str(), names[1].as_str());
        v.push(hk2("Ctrl+Alt+F3", (r, "mac"), (l, "win"), "dynamic"));
        v.push(hk2("Ctrl+Alt+F4", (r, "win"), (l, "mac"), "dynamic"));
        v.push(hk2("Ctrl+Alt+F5", (r, "toggle"), ("", "keep"), "dynamic"));
        v.push(hk2("Ctrl+Alt+F6", (l, "toggle"), ("", "keep"), "dynamic"));
        v.push(hk2("Ctrl+Alt+F7", (r, "toggle"), (l, "toggle"), "dynamic"));
    } else {
        for (i, n) in names.iter().take(6).enumerate() {
            v.push(hk2(&format!("Ctrl+Alt+F{}", 5 + i), (n, "toggle"), ("", "keep"), "dynamic"));
        }
    }
    v.push(mk("Ctrl+Alt+F11", BTreeMap::new(), "win"));
    v.push(mk("Ctrl+Alt+F12", BTreeMap::new(), "mac"));
    v
}

impl Default for Config {
    /// A blank configuration.  The Windows host replaces it on first start
    /// with one built from the monitors it detects (`Config::from_detected`).
    fn default() -> Self {
        Config {
            network: Network::default(),
            input: Input::default(),
            mac: MacOpts::default(),
            detect: Detect::default(),
            layout_editor: Editor::default(),
            audio: AudioCfg::default(),
            windows: WindowsOpts::default(),
            power: PowerCfg::default(),
            monitors: Vec::new(),
            hotkeys: default_hotkeys(&[]),
        }
    }
}

/// A monitor as Windows sees it on first start.
#[derive(Clone, Debug, Default)]
pub struct DetectedMonitor {
    /// EDID key, e.g. "GSM5CEC" (or "BUILTIN" for a laptop panel).
    pub key: String,
    /// Friendly name from the OS (may be empty).
    pub friendly: String,
    /// Desktop rectangle in physical pixels.
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub builtin: bool,
    /// Windows' main display.
    pub primary: bool,
    /// Current value of VCP 0x60 (input source) read over DDC/CI.
    pub input: Option<u16>,
    /// Input values the monitor lists in its DDC/CI capabilities string.
    pub inputs: Vec<u16>,
}

/// Short brand name for an EDID manufacturer (PNP) id.
pub fn vendor_name(pnp: &str) -> Option<&'static str> {
    Some(match pnp {
        "GSM" | "LGD" => "LG",
        "AUS" | "ACI" => "ASUS",
        "DEL" | "DELL" => "Dell",
        "SAM" | "SEC" => "Samsung",
        "BNQ" => "BenQ",
        "HWP" | "HPN" => "HP",
        "LEN" => "Lenovo",
        "AOC" => "AOC",
        "MSI" | "MEI" => "MSI",
        "GBT" => "Gigabyte",
        "ACR" => "Acer",
        "PHL" => "Philips",
        "VSC" => "ViewSonic",
        "APP" => "Apple",
        "SNY" => "Sony",
        "AOU" => "AOC",
        "IVM" => "iiyama",
        "EIZ" | "ENC" => "EIZO",
        "HKC" => "HKC",
        "XMI" => "Xiaomi",
        "HUW" => "Huawei",
        "MSF" => "Microsoft",
        "NEC" => "NEC",
        "PNR" => "Pioneer",
        "KOA" => "KOORUI",
        "ITE" => "Innocn",
        "GIG" => "Gigabyte",
        "AUO" => "AUO",
        "BOE" => "BOE",
        "CMN" => "Innolux",
        "SHP" => "Sharp",
        "TOS" => "Toshiba",
        "KTC" => "KTC",
        "RZR" => "Razer",
        "SPT" => "Sceptre",
        "CRG" => "Corsair",
        _ => return None,
    })
}

/// Human name of a standard MCCS input value (VCP 0x60).
pub fn input_name(v: u16) -> String {
    match v & 0xFF {
        0x01 => "VGA 1".into(),
        0x02 => "VGA 2".into(),
        0x03 => "DVI 1".into(),
        0x04 => "DVI 2".into(),
        0x0F => "DisplayPort 1".into(),
        0x10 => "DisplayPort 2".into(),
        0x11 => "HDMI 1".into(),
        0x12 => "HDMI 2".into(),
        0x13 => "HDMI 3".into(),
        0x1B => "USB-C".into(),
        _ => format!("0x{v:02X}"),
    }
}

/// LG monitors switch reliably only through LG's alternate DDC protocol
/// (VCP 0xF4 from source address 0x50, written over the NVIDIA I2C bus).
/// Map a standard input value to LG's code, where known.
pub fn lg_alt_input(std_value: u16) -> Option<u16> {
    match std_value & 0xFF {
        0x0F => Some(0xD0), // DisplayPort
        0x10 => Some(0xD1), // DisplayPort 2 / USB-C
        0x11 => Some(0x90), // HDMI 1
        0x12 => Some(0x91), // HDMI 2
        _ => None,
    }
}

/// Reverse of `lg_alt_input`: map LG's alternate VCP 0xF4 code back to the
/// standard MCCS VCP 0x60 input value for DDC/CI read-back.
pub fn lg_std_from_alt(alt_value: u16) -> Option<u16> {
    match alt_value & 0xFF {
        0xD0 => Some(0x0F), // DisplayPort 1
        0xD1 => Some(0x10), // DisplayPort 2 / USB-C
        0x90 => Some(0x11), // HDMI 1
        0x91 => Some(0x12), // HDMI 2
        _ => None,
    }
}

/// Input values listed for VCP 0x60 in a DDC/CI capabilities string, e.g.
/// `(prot(monitor)vcp(02 10 60(0F 11 12) 62)mccs_ver(2.2))` -> [0x0F, 0x11, 0x12].
pub fn parse_input_caps(caps: &str) -> Vec<u16> {
    let up = caps.to_ascii_uppercase();
    let Some(start) = up.find("VCP(") else { return Vec::new() };
    let b = up.as_bytes();
    let mut i = start + 4;
    let mut depth = 1;
    let mut token = String::new();
    while i < b.len() && depth > 0 {
        let c = b[i] as char;
        match c {
            '(' => {
                if depth == 1 && token == "60" {
                    let end = up[i + 1..].find(')').map(|e| i + 1 + e).unwrap_or(up.len());
                    return up[i + 1..end].split_whitespace().filter_map(|t| u16::from_str_radix(t, 16).ok()).collect();
                }
                depth += 1;
                token.clear();
            }
            ')' => {
                depth -= 1;
                token.clear();
            }
            c if c.is_ascii_whitespace() => token.clear(),
            c => token.push(c),
        }
        i += 1;
    }
    Vec::new()
}

/// Switch methods for showing `to` on a monitor through input `value`.
pub fn input_switches(id: &str, to: &str, value: u16) -> Vec<SwitchCfg> {
    let mut v = Vec::new();
    let lg = id.split('|').any(|k| k.trim().to_ascii_uppercase().starts_with("GSM"));
    if lg {
        if let Some(alt) = lg_alt_input(value) {
            v.push(sw(to, "nvapi", 0xF4, alt, 0x50, ""));
        }
    }
    v.push(sw(to, "ddc", 0x60, value, 0x51, ""));
    v
}

impl Config {
    /// First-start configuration from the monitors Windows detects.
    pub fn from_detected(found: &[DetectedMonitor]) -> Config {
        let mut c = Config::default();
        let mut ds: Vec<&DetectedMonitor> = found.iter().collect();
        ds.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        let minx = ds.iter().map(|d| d.x).fold(f64::INFINITY, f64::min);
        let miny = ds.iter().map(|d| d.y).fold(f64::INFINITY, f64::min);
        // names: brand, numbered when two share one
        let base: Vec<String> = ds
            .iter()
            .map(|d| {
                if d.builtin {
                    return "Laptop".to_string();
                }
                let pnp = crate::edid::parse_key(&d.key).map(|(v, _)| v).unwrap_or_default();
                vendor_name(&pnp).map(str::to_string).or_else(|| (!d.friendly.trim().is_empty()).then(|| d.friendly.trim().to_string())).unwrap_or_else(|| "Monitor".into())
            })
            .collect();
        let names: Vec<String> = base
            .iter()
            .enumerate()
            .map(|(i, n)| {
                if base.iter().filter(|m| *m == n).count() > 1 {
                    format!("{n} {}", base[..=i].iter().filter(|m| *m == n).count())
                } else {
                    n.clone()
                }
            })
            .collect();
        for (d, name) in ds.iter().zip(&names) {
            let mut m = MonitorCfg {
                name: name.clone(),
                id: d.key.split('#').next().unwrap_or(&d.key).to_string(),
                x: d.x - minx,
                y: d.y - miny,
                w: d.w,
                h: d.h,
                fixed: None,
                switches: Vec::new(),
                read: None,
            };
            if d.builtin {
                m.id = "BUILTIN".into();
                m.fixed = Some("win".into());
            } else if let Some(cur) = d.input {
                // Windows is showing right now, so the current input is Windows'.
                m.switches.extend(input_switches(&m.id, "win", cur));
                let mut read = ReadCfg { method: "ddc".into(), vcp: 0x60, source_addr: 0x51, win: vec![cur], mac: vec![] };
                // Two inputs: the other one is very likely the Mac's.
                let others: Vec<u16> = d.inputs.iter().copied().filter(|&v| (v & 0xFF) != (cur & 0xFF)).collect();
                if d.inputs.len() == 2 && others.len() == 1 {
                    m.switches.extend(input_switches(&m.id, "mac", others[0]));
                    read.mac = vec![others[0]];
                }
                m.read = Some(read);
            }
            if d.primary && !d.builtin {
                c.mac.primary = m.id.clone();
            }
            c.monitors.push(m);
        }
        let switchable: Vec<String> = c.monitors.iter().filter(|m| m.fixed.is_none()).map(|m| m.name.clone()).collect();
        c.hotkeys = default_hotkeys(&switchable);
        c
    }

    /// The author's verified two-monitor setup (ASUS VG27AQ left, LG
    /// 27GX790B right; RTX 5080 PC + MacBook Pro).  Kept as a worked example
    /// and as the fixture for the hotkey/routing tests.  Not used at runtime.
    pub fn reference_setup() -> Config {
        let winddc = r"C:\ControlMyMonitor\winddc.exe";
        let mut c = Config::default();
        c.mac.primary = "GSM5CEC|GSM5CEB".into();
        c.monitors = vec![
            MonitorCfg {
                name: "ASUS".into(),
                id: "AUS2723|AUS2722".into(),
                x: 0.0,
                y: 0.0,
                w: 2560.0,
                h: 1440.0,
                fixed: None,
                switches: vec![
                    sw("win", "ddc", 0x60, 18, 0x51, ""),
                    sw("win", "command", 0, 0, 0x51, &format!("{winddc} --display {{winddc_index}} set input 18")),
                    sw("mac", "ddc", 0x60, 15, 0x51, ""),
                    sw("mac", "command", 0, 0, 0x51, &format!("{winddc} --display {{winddc_index}} set input 15")),
                ],
                read: Some(ReadCfg { method: "ddc".into(), vcp: 0x60, source_addr: 0x51, win: vec![18], mac: vec![15] }),
            },
            MonitorCfg {
                name: "LG".into(),
                id: "GSM5CEC|GSM5CEB".into(),
                x: 2560.0,
                y: 0.0,
                w: 2560.0,
                h: 1440.0,
                fixed: None,
                switches: vec![
                    sw("win", "nvapi", 0xF4, 208, 0x50, ""),
                    sw("win", "command", 0, 0, 0x50, &format!("{winddc} --display {{winddc_index}} set input-alt 208")),
                    sw("mac", "nvapi", 0xF4, 144, 0x50, ""),
                    sw("mac", "command", 0, 0, 0x50, &format!("{winddc} --display {{winddc_index}} set input-alt 144")),
                ],
                read: None,
            },
        ];
        c.hotkeys = default_hotkeys(&["ASUS".into(), "LG".into()]);
        c
    }

    /// Set the switch for `to` on monitor `mi` to input `value` (from the
    /// panel).  Replaces earlier ddc/nvapi/command entries for that computer.
    pub fn set_monitor_input(&mut self, mi: usize, to: &str, value: u16) {
        let Some(m) = self.monitors.get_mut(mi) else { return };
        m.switches.retain(|s| s.to != to);
        let new = input_switches(&m.id, to, value);
        m.switches.extend(new);
        m.switches.sort_by_key(|s| if s.to == "win" { 0 } else { 1 });
        let r = m.read.get_or_insert(ReadCfg { method: "ddc".into(), vcp: 0x60, source_addr: 0x51, win: vec![], mac: vec![] });
        if r.method == "ddc" && r.vcp == 0x60 {
            if to == "win" {
                r.win = vec![value];
            } else {
                r.mac = vec![value];
            }
        }
    }

    /// Current input value configured for `to` (standard VCP 0x60 if known).
    pub fn monitor_input(&self, mi: usize, to: &str) -> Option<u16> {
        let m = self.monitors.get(mi)?;
        m.switches
            .iter()
            .find(|s| s.to == to && s.method == "ddc" && s.vcp == 0x60)
            .map(|s| s.value)
            .or_else(|| {
                m.switches
                    .iter()
                    .find(|s| s.to == to && s.method == "nvapi" && s.vcp == 0xF4)
                    .and_then(|s| lg_std_from_alt(s.value))
            })
    }

    /// Full EDID id (including learned per-input aliases like "GSM5CEC|GSM5CEB")
    /// of the configured primary monitor.  Older configs often have only the
    /// Windows EDID in `mac.primary`; matching it against `self.monitors` gives
    /// the full alias list so macOS matches it too.
    pub fn primary_id(&self) -> String {
        let want = self.mac.primary.trim();
        if want.is_empty() {
            return String::new();
        }
        if let Some(m) = self.monitors.iter().find(|m| {
            m.id.split('|')
                .any(|part| !part.trim().is_empty() && crate::edid::key_matches(want, part.trim()))
        }) {
            return m.id.clone();
        }
        want.to_string()
    }

    /// Rename a monitor and the hotkeys that refer to it.
    pub fn rename_monitor(&mut self, mi: usize, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("empty name".into());
        }
        if self.monitors.iter().enumerate().any(|(i, m)| i != mi && m.name.eq_ignore_ascii_case(name)) {
            return Err(format!("'{name}' is already used"));
        }
        let Some(m) = self.monitors.get_mut(mi) else { return Err("no such monitor".into()) };
        let old = std::mem::replace(&mut m.name, name.to_string());
        for h in &mut self.hotkeys {
            if let Some(k) = h.sources.keys().find(|k| k.eq_ignore_ascii_case(&old)).cloned() {
                let op = h.sources.remove(&k).unwrap();
                h.sources.insert(name.to_string(), op);
            }
        }
        Ok(())
    }
}

/// A hotkey resolved against the monitor list.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub label: String,
    pub sources: Vec<(usize, SourceOp)>,
    pub control: ControlSpec,
    pub audio_output: SourceOp,
    pub audio_mic: SourceOp,
}

fn audio_op(s: &str) -> Result<SourceOp, String> {
    match s.to_ascii_lowercase().as_str() {
        "" | "keep" => Ok(SourceOp::Keep),
        "toggle" | "swap" => Ok(SourceOp::Toggle),
        o => Computer::parse(o).map(SourceOp::Set).ok_or_else(|| format!("bad audio route '{o}'")),
    }
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub hotkey: Hotkey,
    pub action: Action,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let s = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// Load, or create with defaults (and a fresh key when `gen_key`).
    pub fn load_or_create(path: &Path, gen_key: bool) -> Result<Config, String> {
        if path.exists() {
            let mut c = Config::load(path)?;
            if gen_key && c.network.key.is_empty() {
                c.network.key = crate::net::generate_key();
                c.save(path)?;
            }
            return Ok(c);
        }
        let mut c = Config::default();
        if gen_key {
            c.network.key = crate::net::generate_key();
        }
        c.save(path)?;
        Ok(c)
    }

    pub fn monitors(&self) -> Vec<Monitor> {
        self.monitors
            .iter()
            .map(|m| Monitor {
                name: m.name.clone(),
                id: m.id.clone(),
                phys: Rect::new(m.x, m.y, m.w, m.h),
                fixed: m.fixed.as_deref().and_then(Computer::parse),
            })
            .collect()
    }

    /// Validate and resolve hotkeys.  Unknown monitor names / bad strings are
    /// reported, not silently ignored.
    pub fn bindings(&self) -> (Vec<Binding>, Vec<String>) {
        let mut out = Vec::new();
        let mut errs = Vec::new();
        for h in &self.hotkeys {
            let hotkey = match Hotkey::parse(&h.keys) {
                Ok(k) => k,
                Err(e) => {
                    errs.push(format!("hotkey '{}': {e}", h.keys));
                    continue;
                }
            };
            let control = match h.control.to_ascii_lowercase().as_str() {
                "win" | "windows" => ControlSpec::Win,
                "mac" => ControlSpec::Mac,
                "dynamic" | "auto" => ControlSpec::Dynamic,
                "keep" | "" => ControlSpec::Keep,
                o => {
                    errs.push(format!("hotkey '{}': bad control '{o}'", h.keys));
                    continue;
                }
            };
            let mut sources = Vec::new();
            let mut bad = false;
            for (name, op) in &h.sources {
                let Some(i) = self.monitors.iter().position(|m| m.name.eq_ignore_ascii_case(name)) else {
                    errs.push(format!("hotkey '{}': unknown monitor '{name}'", h.keys));
                    bad = true;
                    continue;
                };
                let op = match op.to_ascii_lowercase().as_str() {
                    "toggle" | "swap" => SourceOp::Toggle,
                    "keep" => SourceOp::Keep,
                    o => match Computer::parse(o) {
                        Some(c) => SourceOp::Set(c),
                        None => {
                            errs.push(format!("hotkey '{}': bad source '{o}'", h.keys));
                            bad = true;
                            continue;
                        }
                    },
                };
                sources.push((i, op));
            }
            let (audio_output, audio_mic) = match (audio_op(&h.audio_output), audio_op(&h.audio_mic)) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) | (_, Err(e)) => {
                    errs.push(format!("hotkey '{}': {e}", h.keys));
                    continue;
                }
            };
            if bad {
                continue;
            }
            out.push(Binding { hotkey, action: Action { label: h.keys.clone(), sources, control, audio_output, audio_mic } });
        }
        // duplicate detection
        for i in 0..out.len() {
            for j in i + 1..out.len() {
                if out[i].hotkey == out[j].hotkey {
                    errs.push(format!("hotkey '{}' defined twice", out[j].action.label));
                }
            }
        }
        (out, errs)
    }
}

pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("glide")
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/glide")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join(".config/glide")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrip_and_bindings() {
        let c = Config::reference_setup();
        let s = toml::to_string_pretty(&c).unwrap();
        let c2: Config = toml::from_str(&s).unwrap();
        assert_eq!(c2.monitors, c.monitors);
        assert_eq!(c2.hotkeys, c.hotkeys);
        let (b, errs) = c2.bindings();
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(b.len(), 9);
        // F3: LG mac, ASUS win
        let f3 = &b[2].action;
        let lg = c.monitors.iter().position(|m| m.name == "LG").unwrap();
        let asus = c.monitors.iter().position(|m| m.name == "ASUS").unwrap();
        assert!(f3.sources.contains(&(lg, SourceOp::Set(Computer::Mac))));
        assert!(f3.sources.contains(&(asus, SourceOp::Set(Computer::Win))));
        assert_eq!(f3.control, ControlSpec::Dynamic);
        // F11: no source change
        assert!(b[7].action.sources.is_empty());
        assert_eq!(b[7].action.control, ControlSpec::Win);
    }

    #[test]
    fn verified_values_are_kept() {
        let c = Config::reference_setup();
        let lg = c.monitors.iter().find(|m| m.name == "LG").unwrap();
        let v: Vec<_> = lg.switches.iter().filter(|s| s.method == "nvapi").map(|s| (s.to.as_str(), s.vcp, s.value, s.source_addr)).collect();
        assert_eq!(v, vec![("win", 0xF4, 208, 0x50), ("mac", 0xF4, 144, 0x50)]);
        let asus = c.monitors.iter().find(|m| m.name == "ASUS").unwrap();
        let v: Vec<_> = asus.switches.iter().filter(|s| s.method == "ddc").map(|s| (s.to.as_str(), s.vcp, s.value)).collect();
        assert_eq!(v, vec![("win", 0x60, 18), ("mac", 0x60, 15)]);
    }

    #[test]
    fn errors_reported() {
        let mut c = Config::reference_setup();
        c.hotkeys.push(HotkeyCfg { keys: "Ctrl+Alt+F1".into(), sources: BTreeMap::new(), control: "win".into(), audio_output: String::new(), audio_mic: String::new() });
        c.hotkeys.push(HotkeyCfg { keys: "Ctrl+Nope".into(), sources: BTreeMap::new(), control: "win".into(), audio_output: String::new(), audio_mic: String::new() });
        let mut s = BTreeMap::new();
        s.insert("Dell".into(), "mac".into());
        c.hotkeys.push(HotkeyCfg { keys: "F13".into(), sources: s, control: "win".into(), audio_output: String::new(), audio_mic: String::new() });
        let (_, errs) = c.bindings();
        assert_eq!(errs.len(), 3, "{errs:?}");
    }
}

#[cfg(test)]
mod hotkey_table_tests {
    //! The hotkey table from the specification, executed against the model
    //! from every starting state.  (Logic only: hardware is tested separately.)
    use super::*;
    use crate::layout::{OsDisplay, Rect, World};

    fn world(c: &Config) -> World {
        let mut w = World::new(c.monitors());
        let lg = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let asus = Rect::new(-2560.0, 0.0, 2560.0, 1440.0);
        let d = |k: &str, r: Rect| OsDisplay { key: k.into(), name: k.into(), rect: r, scale: 1.0, builtin: false };
        w.displays[0] = vec![d("GSM5CEC", lg), d("AUS2723", asus)];
        w.displays[1] = vec![d("GSM5CEC#1", Rect::new(2560.0, 0.0, 2560.0, 1440.0)), d("AUS2723#2", Rect::new(0.0, 0.0, 2560.0, 1440.0))];
        w.mac_connected = true;
        w
    }

    #[test]
    fn spec_table() {
        use Computer::{Mac as M, Win as W};
        let c = Config::reference_setup();
        let (b, _) = c.bindings();
        let lg = c.monitors.iter().position(|m| m.name == "LG").unwrap();
        let asus = c.monitors.iter().position(|m| m.name == "ASUS").unwrap();
        let find = |k: &str| b.iter().find(|x| x.action.label == k).unwrap().action.clone();
        let states = [(W, W), (M, M), (M, W), (W, M)];
        for &(slg, sasus) in &states {
            for &prev in &[W, M] {
                for cursor_on in [lg, asus] {
                    let run = |key: &str| {
                        let mut w = world(&c);
                        w.sources[lg] = Some(slg);
                        w.sources[asus] = Some(sasus);
                        let a = find(key);
                        w.apply_sources(&a.sources);
                        let p = w.place(prev, Some((cursor_on, 0.5, 0.5)), a.control);
                        (w.sources[lg].unwrap(), w.sources[asus].unwrap(), p.control)
                    };
                    let ctx = format!("from LG={slg:?} ASUS={sasus:?} control={prev:?} cursor on {cursor_on}");
                    assert_eq!(run("Ctrl+Alt+F1"), (W, W, W), "F1 {ctx}");
                    assert_eq!(run("Ctrl+Alt+F2"), (M, M, M), "F2 {ctx}");
                    let (l, a, _) = run("Ctrl+Alt+F3");
                    assert_eq!((l, a), (M, W), "F3 {ctx}");
                    let (l, a, _) = run("Ctrl+Alt+F4");
                    assert_eq!((l, a), (W, M), "F4 {ctx}");
                    let (l, a, k) = run("Ctrl+Alt+F5");
                    assert_eq!((l, a), (slg.other(), sasus), "F5 {ctx}");
                    if l == a {
                        assert_eq!(k, l, "F5 same source -> follow {ctx}");
                    }
                    let (l, a, k) = run("Ctrl+Alt+F6");
                    assert_eq!((l, a), (slg, sasus.other()), "F6 {ctx}");
                    if l == a {
                        assert_eq!(k, l, "F6 {ctx}");
                    }
                    let (l, a, k) = run("Ctrl+Alt+F7");
                    assert_eq!((l, a), (slg.other(), sasus.other()), "F7 {ctx}");
                    if l == a {
                        assert_eq!(k, l, "F7 {ctx}");
                    }
                    assert_eq!(run("Ctrl+Alt+F11"), (slg, sasus, W), "F11 {ctx}");
                    assert_eq!(run("Ctrl+Alt+F12"), (slg, sasus, M), "F12 {ctx}");
                    // Dynamic control never lands on a computer with no visible monitor
                    for k in ["Ctrl+Alt+F3", "Ctrl+Alt+F4", "Ctrl+Alt+F5", "Ctrl+Alt+F6", "Ctrl+Alt+F7"] {
                        let (l, a, ctl) = run(k);
                        assert!(l == ctl || a == ctl, "{k} control {ctl:?} not visible {ctx}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod detect_tests {
    use super::*;

    fn det(key: &str, x: f64, input: Option<u16>, inputs: &[u16], primary: bool) -> DetectedMonitor {
        DetectedMonitor { key: key.into(), friendly: String::new(), x, y: 0.0, w: 2560.0, h: 1440.0, builtin: false, primary, input, inputs: inputs.to_vec() }
    }

    #[test]
    fn caps_parsing() {
        let caps = "(prot(monitor)type(LCD)model(VG27AQ)cmds(01 02 03 07)vcp(02 04 05 08 10 12 14(05 08 0B) 16 18 1A 60(0F 11 12) 62 AC AE B6 C6 C8 D6(01 04 05) DF)mswhql(1)mccs_ver(2.2))";
        assert_eq!(parse_input_caps(caps), vec![0x0F, 0x11, 0x12]);
        assert_eq!(parse_input_caps("vcp(10 12 60( 1 3 f ) 62)"), vec![1, 3, 0xF]);
        assert!(parse_input_caps("vcp(10 12 62)").is_empty());
        assert!(parse_input_caps("garbage").is_empty());
        // "160(" must not be read as "60("
        assert!(parse_input_caps("vcp(160(01 02) 62)").is_empty());
    }

    #[test]
    fn detected_two_monitors_match_reference_behaviour() {
        // Windows layout of the reference setup: LG primary at 0,0; ASUS left of it.
        let c = Config::from_detected(&[det("GSM5CEC", 0.0, Some(0x0F), &[0x0F, 0x11], true), det("AUS2723", -2560.0, Some(18), &[0x0F, 0x11, 0x12], false)]);
        let names: Vec<_> = c.monitors.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["ASUS", "LG"]);
        assert_eq!((c.monitors[0].x, c.monitors[1].x), (0.0, 2560.0));
        assert_eq!(c.mac.primary, "GSM5CEC");
        // LG: alt protocol first, standard DDC as fallback; Mac input guessed (two inputs)
        let lg = &c.monitors[1];
        assert_eq!(lg.switches.iter().filter(|s| s.to == "win").map(|s| (s.method.as_str(), s.value)).collect::<Vec<_>>(), vec![("nvapi", 0xD0), ("ddc", 0x0F)]);
        assert_eq!(lg.switches.iter().filter(|s| s.to == "mac").map(|s| (s.method.as_str(), s.value)).collect::<Vec<_>>(), vec![("nvapi", 0x90), ("ddc", 0x11)]);
        // ASUS: three inputs, the Mac's is unknown until chosen in the panel
        let asus = &c.monitors[0];
        assert!(asus.switches.iter().all(|s| s.to == "win" && s.method == "ddc" && s.value == 18));
        // Same hotkeys as the reference setup
        assert_eq!(c.hotkeys, Config::reference_setup().hotkeys);
        let (_, errs) = c.bindings();
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn duplicate_brands_and_choosing_inputs() {
        let mut c = Config::from_detected(&[det("DEL4321", 0.0, Some(0x11), &[], true), det("DEL4321", 2560.0, None, &[], false), det("XYZ0001", 5120.0, None, &[], false)]);
        let names: Vec<_> = c.monitors.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["Dell 1", "Dell 2", "Monitor"]);
        assert_eq!(c.hotkeys.len(), 2 + 3 + 2);
        c.set_monitor_input(1, "mac", 0x0F);
        c.set_monitor_input(1, "win", 0x11);
        assert_eq!(c.monitor_input(1, "mac"), Some(0x0F));
        assert_eq!(c.monitor_input(1, "win"), Some(0x11));
        assert_eq!(c.monitors[1].switches[0].to, "win");
        assert_eq!(c.monitors[1].read.as_ref().unwrap().mac, vec![0x0F]);
        c.rename_monitor(0, "Left").unwrap();
        assert!(c.hotkeys[0].sources.contains_key("Left"));
        assert!(c.rename_monitor(1, "left").is_err());
        let (_, errs) = c.bindings();
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn blank_default_has_no_hardware() {
        let c = Config::default();
        assert!(c.monitors.is_empty());
        assert!(c.mac.primary.is_empty());
        assert!(c.network.host.is_empty());
        let (b, errs) = c.bindings();
        assert!(errs.is_empty());
        assert_eq!(b.len(), 2);
    }

    #[test]
    fn primary_id_expands_aliases_and_lg_std_roundtrip() {
        let mut c = Config::reference_setup();
        c.mac.primary = "GSM5CEC".into();
        assert_eq!(c.primary_id(), "GSM5CEC|GSM5CEB");
        assert!(crate::edid::key_matches(&c.primary_id(), "GSM5CEB#634208"));
        for std in [0x0Fu16, 0x10, 0x11, 0x12] {
            let alt = lg_alt_input(std).unwrap();
            assert_eq!(lg_std_from_alt(alt), Some(std));
        }
        let lg = c.monitors.iter().position(|m| m.name == "LG").unwrap();
        assert_eq!(c.monitor_input(lg, "win"), Some(0x0F));
        assert_eq!(c.monitor_input(lg, "mac"), Some(0x11));
    }
}
