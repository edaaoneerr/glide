# monkvm

**A software KVM for Windows + macOS that thinks in physical monitors.**
Move the cursor onto a monitor, and keyboard, mouse and (optionally) the
monitor's own input follow the computer that monitor shows.

[Türkçe README](README.tr.md) · [Download](https://github.com/edaaoneerr/monkvm/releases/latest) · [Compatibility](docs/COMPATIBILITY.md) · [Contributing](CONTRIBUTING.md)

<!-- TODO: add docs/media/demo.gif (cursor crosses from the left monitor to the right one, control moves from Windows to the Mac) above the screenshots -->
<p>
<img src="docs/media/panel-home-tr-light.png" width="260" alt="Panel: home">
<img src="docs/media/panel-monitors-tr-light.png" width="260" alt="Panel: monitors">
<img src="docs/media/panel-hotkeys-en-dark.png" width="260" alt="Panel: hotkeys">
</p>

## How is this different from Synergy / Deskflow / Barrier?

Synergy-style tools place *computers* next to each other ("the Mac is to the
right of the PC"). That breaks down when the same monitors are plugged into
both computers and you flip inputs: suddenly the "right" screen shows the
other machine and the cursor walks onto a desktop you cannot see. monkvm
models the **physical monitors on your desk** (identified by their EDID) and
tracks which computer each one shows right now. The cursor crosses to whatever
the neighbouring monitor is displaying, at the same physical height, and it
never enters a desktop that is not on screen. Hotkeys can also switch the
monitors' inputs over DDC/CI, so one key turns "both monitors on the PC" into
"left PC, right Mac" with keyboard and mouse following. On top of that it
carries headset audio and the microphone between the computers, which
Synergy-style tools do not do.

## Features

- **Monitor-aware cursor crossing**: works with mixed layouts (left monitor on
  Windows, right on the Mac) and any input you flip by hand or by hotkey.
- **Input switching over DDC/CI** (standard VCP 0x60), with the LG alternate
  protocol over NVIDIA I2C for LG monitors that ignore standard switching.
- **Hotkeys** (Ctrl+Alt+F1…F12 by default, editable in the panel): all to PC,
  all to Mac, split either way, toggle one monitor, keyboard/mouse only.
- **Headset sharing**: Mac sound in the headset on the PC, and the headset
  microphone as a virtual microphone on the Mac.
- **Clipboard** text and images, both ways.
- **Pairing by a 6-digit code**, end-to-end encryption (Noise NNpsk0).
- **Stays out of the way of games**: no mouse hook while the PC is in control,
  raw input only while a monitor shows the Mac, mouse moves batched up to
  1000 Hz, no screen capture, and the display path (HDR, VRR, high refresh) is
  never touched. Latency is your network's round trip (shown in the panel);
  wired Ethernet is best.
- **Tray / menu-bar panel** with monitor arrangement (drag and drop), input
  pickers, hotkey editor, English/Turkish, light/dark.
- **In-app updates** on Windows and macOS from GitHub Releases, with a Beta channel for test builds and one-click install of any earlier version.

## Install

### Windows (the computer with the keyboard and mouse)
1. Download `monkvm.exe` from [Releases](https://github.com/edaaoneerr/monkvm/releases/latest) and run it.
   The build is not code-signed yet: SmartScreen shows *More info → Run anyway*.
2. It installs itself for your user, starts in the tray, detects your monitors,
   reads their current inputs over DDC/CI and writes
   `%APPDATA%\monkvm\config.toml`.
3. Allow it on **private networks** when the firewall asks (TCP 24810).
4. Open the panel (click the tray icon) → **Monitors**: drag the monitors to
   match your desk and pick the input the Mac is plugged into on each monitor.

### macOS
1. Download `monkvm-mac.zip`, unzip, move `monkvm.app` to Applications, open it.
2. Grant **System Settings → Privacy & Security → Accessibility**.
3. Click the menu-bar icon: your PC appears under *Connect to Windows* → **Pair**,
   then confirm the same 6-digit code on Windows.
   If discovery cannot see the PC (different subnet, VPN), use
   *Connect by address*: copy the key on Windows (Settings → Copy pairing key),
   type the PC's IP on the Mac and press **Paste key & connect**.
4. Optional: install the virtual microphone from the panel (Home → Sound).

## Default hotkeys (two monitors)

| Hotkey | Left monitor | Right monitor | Keyboard/mouse |
|---|---|---|---|
| Ctrl+Alt+F1 | Windows | Windows | Windows |
| Ctrl+Alt+F2 | Mac | Mac | Mac |
| Ctrl+Alt+F3 | Windows | Mac | follows the cursor |
| Ctrl+Alt+F4 | Mac | Windows | follows the cursor |
| Ctrl+Alt+F5 | – | switch | follows the cursor |
| Ctrl+Alt+F6 | switch | – | follows the cursor |
| Ctrl+Alt+F7 | switch | switch | follows the cursor |
| Ctrl+Alt+F11 | – | – | Windows (emergency key, always works) |
| Ctrl+Alt+F12 | – | – | Mac |

With one or three+ monitors, F5… toggle each monitor. Everything is editable in
the panel (Hotkeys tab) or in `config.toml` (`[[hotkey]]`, including mouse
buttons such as `XButton2`).

## What it does not do (yet)

- **Linux** and **more than two computers** are not supported. Deskflow,
  Input Leap and Lan Mouse do this today. Help wanted: see the
  [good first issues](https://github.com/edaaoneerr/monkvm/labels/good%20first%20issue).
- The keyboard and mouse must be on the **Windows** PC.
- **Input switching needs DDC/CI.** Without it (some TVs, some docks, DDC
  turned off in the monitor menu) monkvm still works as a regular software KVM:
  switch the monitor with its own button and the cursor follows; monitor
  hotkeys just do nothing. See [Compatibility](docs/COMPATIBILITY.md).
- No file drag and drop between computers (Deskflow has it on some platforms).
- Builds are not code-signed on Windows yet.

## Configuration

`%APPDATA%\monkvm\config.toml` (Windows) and
`~/Library/Application Support/monkvm/config.toml` (Mac). The panel covers the
common settings; the file documents the rest (pointer speed, scroll, edge
threshold, key remaps, audio buffer, …). A complete worked example of a
two-monitor setup lives in `Config::reference_setup()` in
[`crates/core/src/config.rs`](crates/core/src/config.rs).

Command line (Windows): `monkvm.exe --diag`, `--switch <monitor> win|mac`,
`--print-key`, `--install-task`. Mac: `monkvm-mac --diag`, `--set-key`, `--set-host`.

## Building

```sh
cargo test -p monkvm-core                 # logic tests, any OS
cargo build --release -p monkvm-win       # on Windows -> target/release/monkvm.exe
cargo build --release -p monkvm-mac       # on macOS (see .github/workflows/build.yml for the .app bundle)
```

| Path | What |
|---|---|
| `crates/core` | Monitor model and routing, config, protocol, encryption, key maps (platform independent, unit tested) |
| `crates/win` → `monkvm.exe` | Windows host: input hooks, DDC/CI + NVAPI, tray, panel (WebView2), audio, updater |
| `crates/mac` → `monkvm.app` | macOS agent: event injection, menu bar, panel (WKWebView), audio, virtual mic |
| `packaging/ui/panel.html` | The panel UI shared by both platforms |

## License

[MIT](LICENSE). The macOS virtual microphone is built with
[libASPL](https://github.com/gavv/libASPL) (MIT).
