# Development Guide

Everything needed to build Key Companion from source, run checks, tweak tray icons, and package the Windows installer.

## Prerequisites

- **Windows 10 or 11** (x64)
- **Rust 1.88+** with the `x86_64-pc-windows-msvc` toolchain ([rustup.rs](https://rustup.rs/))
- **Inno Setup 6** (only needed to build the installer):
  ```powershell
  winget install --id JRSoftware.InnoSetup --scope user
  ```

## Running from source

Run the desktop tray app (`key-companion-gui`):

```powershell
# Start in the system tray
cargo run -p key-companion-gui

# Start in the tray and open the settings window immediately
cargo run -p key-companion-gui -- --open

# Override the config file path (or bypass the single-instance lock while testing)
cargo run -p key-companion-gui -- --config test.toml --open --allow-multiple
```

Use the CLI crate (`key-companion`) for diagnostics or running a headless terminal daemon:

```powershell
# List active Windows playback and recording devices with their stable ids
cargo run -p key-companion -- list-devices

# List connected USB HID devices and flag QMK Raw HID support
cargo run -p key-companion -- list-hid

# Print the built-in default TOML config
cargo run -p key-companion -- show-default-config

# Validate a TOML config file
cargo run -p key-companion -- check-config path\to\config.toml

# Run the headless daemon in a terminal (Ctrl+C to stop)
cargo run -p key-companion -- run
```

## Project layout

The Cargo workspace has four crates:

- `crates/core` (`key-companion-core`) — Domain model, ChatMix math, TOML config, synchronous engine, and tray/app icon renderer. Pure Rust with no OS dependencies and `#![forbid(unsafe_code)]`.
- `crates/win` (`key-companion-win`) — Windows backends: WASAPI audio control and `IMMNotificationClient` / `IAudioEndpointVolumeCallback` notifications, `WH_KEYBOARD_LL` keyboard hook, HID discovery, single-instance lock, and login startup registration. All `unsafe` Win32/COM interop is isolated here.
- `crates/gui` (`key-companion-gui`) — Native Windows desktop app built on `gpui-kit` and `tray-icon`, plus release file logging and `.exe` icon/version embedding (`build.rs`).
- `crates/app` (`key-companion`) — Command-line shell, headless daemon, and icon preview/export commands.

See [NOTES.md](NOTES.md) for the design history and milestone notes.

## Editing tray and app icons

All tray and app icon artwork lives in `crates/core/src/tray_render.rs`. Palette colors (`Color::rgb`), ASCII-art sprites (`SPEAKER_SPRITE`, `MIC_SPRITE`), and icon drawing functions (`draw_volume`, `draw_mix`, `draw_dial`, `render_app_icon`) sit at the top of the file.

To preview changes across every state at 16px (dark taskbar), 32px (light taskbar), and 4x zoom:

```powershell
cargo run -p key-companion -- preview-icons
```

This writes `icon-preview.png` (pass `--out <PATH>` to put it elsewhere).

If you change `render_app_icon`, regenerate the multi-resolution Windows icon (`assets/app.ico`) before building:

```powershell
cargo run -p key-companion -- export-app-icon
```

## Building the Windows installer

`scripts/build-installer.ps1` reads the workspace version from `Cargo.toml`, compiles release binaries with thin LTO and stripped symbols, and runs Inno Setup against `installer/key-companion.iss`:

```powershell
pwsh -File scripts/build-installer.ps1
```

Pass `-SkipBuild` if `target\release\` is already up to date. The compiled installer is written to:

```text
target\installer\KeyCompanion-Setup-<version>.exe
```

## Checks and tests

Run the standard workspace checks before committing:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

To run the opt-in read-only WASAPI smoke test against your local Windows audio endpoints (it never modifies volume or mute state):

```powershell
$env:KEY_COMPANION_WASAPI_SMOKE = "1"
cargo test -p key-companion-win
```
