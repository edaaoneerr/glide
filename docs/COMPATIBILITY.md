# Hardware compatibility

monkvm's cursor crossing, clipboard and audio work on any monitors. What
depends on the hardware is **switching a monitor's input from the computer**
(hotkeys and clicking a monitor in the panel), which goes over DDC/CI.

## How switching works

1. **Standard DDC/CI** (`method = "ddc"`): VCP 0x60 through Windows' dxva2.
   Most desktop monitors made in the last ten years support it, as long as
   DDC/CI is enabled in the monitor's own menu.
2. **LG alternate protocol** (`method = "nvapi"`): many recent LG monitors
   ignore VCP 0x60 and only switch with LG's own command (VCP 0xF4 sent from
   I2C source address 0x50). Windows' API cannot send that, so monkvm writes
   the DDC frame itself over the **NVIDIA** GPU's I2C bus (NVAPI). On AMD or
   Intel GPUs this method is skipped and standard DDC is tried instead.
   First start picks this automatically for LG (EDID vendor `GSM`) monitors.
3. **External command** (`method = "command"`): any tool you like, e.g.
   ControlMyMonitor/winddc. `{winddc_index}` is replaced with the monitor's
   current index, found by EDID.

Methods are tried in order until one succeeds.

## What happens without DDC/CI

Everything except input switching keeps working. Switch the monitor with its
own buttons: Windows notices the display going away (or the panel's *Read
current inputs* button reads it back where DDC reads work), and the cursor
routing follows. Hotkeys that only move keyboard/mouse (F11/F12) are not
affected.

Known blockers: many TVs, some USB-C/Thunderbolt docks and DisplayLink
adapters, KVM switches in the signal path, DDC/CI turned off in the OSD.

## Input values

Standard MCCS values: DisplayPort 1 = 0x0F (15), DisplayPort 2 = 0x10 (16),
HDMI 1 = 0x11 (17), HDMI 2 = 0x12 (18), USB-C is often 0x1B (27).
Monitors are free to deviate. The panel's **Monitors → Read monitor inputs**
asks each monitor for the list it supports.

LG alternate codes (VCP 0xF4): DisplayPort 0xD0 (208), USB-C/DP2 0xD1 (209),
HDMI 1 0x90 (144), HDMI 2 0x91 (145).

## Tested setups

Add yours! Open a [compatibility report](https://github.com/edaaoneerr/monkvm/issues/new?template=compatibility.yml)
or send a pull request that adds a row.

| Monitor | Connection (PC / Mac) | GPU | Switching | Method | Notes | Reported by |
|---|---|---|---|---|---|---|
| LG 27GX790B (540 Hz OLED) | DP / HDMI | NVIDIA RTX 5080 | ✅ both ways | LG alt (0xF4: 208 / 144) | Standard 0x60 ignored. Reports a different EDID product code per input (GSM5CEC / GSM5CEB), handled by aliases. | @edaaoneerr |
| ASUS VG27AQ | HDMI 2 / DP | NVIDIA RTX 5080 | ✅ both ways | DDC 0x60 (18 / 15) | EDID product code differs per input (AUS2723 / AUS2722). | @edaaoneerr |

Computers in that setup: Windows desktop PC and a MacBook Pro.

Legend: ✅ works · ⚠️ works with a workaround (say which) · ❌ does not switch
