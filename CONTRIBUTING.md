# Contributing to monkvm

Thanks for helping! Issues, compatibility reports and pull requests are all welcome.

## Easiest ways to help

- **Report your monitors** with the [compatibility template](https://github.com/edaaoneerr/monkvm/issues/new?template=compatibility.yml),
  or add a row to [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).
- Pick a [good first issue](https://github.com/edaaoneerr/monkvm/labels/good%20first%20issue).
- Translate the panel: strings live in the `STR` table at the top of the script
  in [`packaging/ui/panel.html`](packaging/ui/panel.html).

## Development

```sh
cargo test -p monkvm-core                       # runs anywhere
rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin
cargo check -p monkvm-win --target x86_64-pc-windows-gnu
cargo check -p monkvm-mac --target aarch64-apple-darwin
```

Full builds need the real OS (Windows for `monkvm.exe`, macOS for the `.app`);
CI builds both on every push and pull request, and you can download the
results from the run's *Artifacts*.

The panel is plain HTML/JS: open `packaging/ui/panel.html` in a browser and
call `monkvm.update({...})` from the console with a state object (see
`ui_state` in `crates/win/src/hub.rs`) to work on it without hardware.

### Where things are

| | |
|---|---|
| `crates/core/src/layout.rs` | Physical monitor model, cursor routing, "dynamic" control |
| `crates/core/src/config.rs` | `config.toml`, first-start detection, default hotkeys |
| `crates/win/src/ddc.rs` | DDC/CI, NVAPI I2C, input probing |
| `crates/win/src/hub.rs` | Windows event loop, panel commands |
| `crates/mac/src/agent.rs` | Mac side of the connection |
| `packaging/ui/panel.html` | Panel UI (both platforms) |

## Pull requests

- Keep logic in `monkvm-core` where you can, with a unit test.
- Never hard-code a monitor model, EDID id, IP address or path: everything
  hardware specific is detected or lives in `config.toml`.
- Hardware you could not test: say so in the PR. Nobody owns every monitor.
- Match the style around you; no new dependencies without a reason.

## Releases (maintainers)

Pushing to `main` builds but does **not** publish. To release:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

CI builds `monkvm.exe` and `monkvm-mac.zip` and attaches them to the release.
Both apps check GitHub Releases every 6 hours and offer the update in the
panel (Settings → Updates); nobody has to uninstall anything.

**Testing a branch on your own machines:** Actions → build → *Run workflow*,
pick the branch, check "release", channel **beta**. That publishes a
pre-release `<VERSION_BASE>.<run>` (repository variable `VERSION_BASE`, default
`0.1`). Only installs set to the **Beta** channel are offered it. To go back,
Settings → Updates → *Install another version* and pick the last stable one;
`config.toml` is copied to `backups/` before every switch. Keep
`VERSION_BASE` at or above the last tag so test builds count as newer.

By contributing you agree that your contribution is licensed under the MIT license.
