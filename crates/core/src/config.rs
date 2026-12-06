//! Configuration (TOML).  One file per computer:
//!   Windows: %APPDATA%\monkvm\config.toml
//!   macOS:   ~/Library/Application Support/monkvm/config.toml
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
            host: format!("192.168.1.12:{}", crate::DEFAULT_PORT),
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
        }
    }
}

impl Default for MacOpts {
    fn default() -> Self {
        MacOpts { swap_iso_keys: false, keyboard_type: 41, remap: BTreeMap::new(), confine_local_cursor: true, primary: "GSM5CEC|GSM5CEB".into(), primary_follows: true, move_windows: true }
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

fn hk(keys: &str, lg: &str, asus: &str, control: &str) -> HotkeyCfg {
    let mut sources = BTreeMap::new();
    if lg != "keep" {
        sources.insert("LG".into(), lg.into());
    }
    if asus != "keep" {
        sources.insert("ASUS".into(), asus.into());
    }
    HotkeyCfg { keys: keys.into(), sources, control: control.into(), audio_output: String::new(), audio_mic: String::new() }
}

impl Default for Config {
    /// Defaults = the user's verified hardware setup.
    fn default() -> Self {
        let winddc = r"C:\ControlMyMonitor\winddc.exe";
        Config {
            network: Network::default(),
            input: Input::default(),
            mac: MacOpts::default(),
            detect: Detect::default(),
            layout_editor: Editor::default(),
            audio: AudioCfg::default(),
            windows: WindowsOpts::default(),
            monitors: vec![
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
            ],
            hotkeys: vec![
                hk("Ctrl+Alt+F1", "win", "win", "win"),
                hk("Ctrl+Alt+F2", "mac", "mac", "mac"),
                hk("Ctrl+Alt+F3", "mac", "win", "dynamic"),
                hk("Ctrl+Alt+F4", "win", "mac", "dynamic"),
                hk("Ctrl+Alt+F5", "toggle", "keep", "dynamic"),
                hk("Ctrl+Alt+F6", "keep", "toggle", "dynamic"),
                hk("Ctrl+Alt+F7", "toggle", "toggle", "dynamic"),
                hk("Ctrl+Alt+F11", "keep", "keep", "win"),
                hk("Ctrl+Alt+F12", "keep", "keep", "mac"),
            ],
        }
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
        base.join("monkvm")
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/monkvm")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join(".config/monkvm")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrip_and_bindings() {
        let c = Config::default();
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
        let c = Config::default();
        let lg = c.monitors.iter().find(|m| m.name == "LG").unwrap();
        let v: Vec<_> = lg.switches.iter().filter(|s| s.method == "nvapi").map(|s| (s.to.as_str(), s.vcp, s.value, s.source_addr)).collect();
        assert_eq!(v, vec![("win", 0xF4, 208, 0x50), ("mac", 0xF4, 144, 0x50)]);
        let asus = c.monitors.iter().find(|m| m.name == "ASUS").unwrap();
        let v: Vec<_> = asus.switches.iter().filter(|s| s.method == "ddc").map(|s| (s.to.as_str(), s.vcp, s.value)).collect();
        assert_eq!(v, vec![("win", 0x60, 18), ("mac", 0x60, 15)]);
    }

    #[test]
    fn errors_reported() {
        let mut c = Config::default();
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
        let c = Config::default();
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
