//! monkvm-core: platform independent pieces of the KVM.
//!
//! * `layout`  – physical monitor model and cursor routing (the "dynamic" part)
//! * `config`  – TOML configuration shared by both platforms
//! * `proto`   – wire messages between the Windows host and the macOS agent
//! * `net`     – authenticated + encrypted transport (Noise NNpsk0 over TCP)
//! * `keymap`  – Windows scancode / VK  <->  USB HID usage  <->  macOS keycode
//! * `hotkey`  – hotkey string parsing ("Ctrl+Alt+F1", "XButton2")
//! * `logger`  – tiny rotating file logger (no dependencies, no telemetry)

pub mod audio;
pub mod clip;
pub mod config;
pub mod edid;
pub mod hotkey;
pub mod keymap;
pub mod layout;
pub mod logger;
pub mod net;
pub mod proto;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: u32 = 2;
pub const DEFAULT_PORT: u16 = 24810;
