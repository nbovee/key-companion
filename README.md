# Key Companion

Key Companion is a small Windows utility that turns keyboard rotary encoders into live audio controls. It lives quietly in the system tray, watches your Windows audio devices, and lets you adjust volume, mute, and game/chat balance right from your desk without opening the Windows mixer.

It was built around a wired **Keychron Q11** (two encoders) and **Keychron Q0** (one encoder), though it works with any keyboard whose encoders can send `F13` through `F24`.

## What it does

Out of the box, the three knobs are set up in desk order (`Q11 Left`, `Q0`, `Q11 Right`):

| Knob | Turn | Press | Default target |
| :--- | :--- | :--- | :--- |
| **Q11 Left** | Master volume | Toggle mute | Windows default playback device |
| **Q0** | Device volume | Toggle mute | Windows default microphone |
| **Q11 Right** | Device mix (ChatMix) | Reset balance to center | Default playback <-> Default communications |

Every active knob gets its own icon in the Windows system tray so you can see levels and mute state at a glance. Left-click any tray icon to open the settings window, or right-click for quick mute, reset mix, device refresh, and quit actions.

### How the linked mix works

By default, the mix knob (`Q11 Right`) uses the master knob (`Q11 Left`) as its ceiling rather than jumping to 100%:

- At center, both devices sit at the master volume.
- Turning left lowers the right device while keeping the left device at the master volume.
- Turning right lowers the left device while keeping the right device at the master volume.
- Turning the master knob scales both devices together while keeping your current mix balance intact.
- Pressing the master knob mutes or unmutes both mixed devices together.

If you prefer an independent mix, you can switch the ceiling to a fixed percentage in the settings window.

### Live sync with Windows

Key Companion listens for Windows audio notifications. If Windows or another app changes volume, toggles mute, or switches your default headset, the tray icons and settings window update on their own. When nothing is happening, the app sleeps at 0% CPU.

## Keyboard setup

Key Companion supports two toggleable input backends (switchable anytime inside the settings window under **Input backend**, or via `config.toml`):

### Option 1: Keyboard Hook (`F13`–`F24`, stock VIA / Keychron Launcher)

No custom firmware is required. Map your encoders in VIA or Keychron Launcher to `F13`–`F21` (with no modifiers). Key Companion intercepts those keys globally so they will not interfere with desktop apps.

| Encoder | Counter-clockwise | Clockwise | Press |
| :--- | :--- | :--- | :--- |
| **Q11 Left** | `F13` | `F14` | `F15` |
| **Q11 Right** | `F16` | `F17` | `F18` |
| **Q0** | `F19` | `F20` | `F21` |

You can reassign any binding (`F13`–`F24`), change knob roles, pick specific playback or recording devices, or adjust step sizes inside the settings window.

### Option 2: QMK Raw HID (`0xFF60:0x61`, bypasses fullscreen games)

Some fullscreen games (elevated under UIPI, using `DirectInput` exclusive mode, or running kernel anti-cheat) block or swallow Windows keyboard hooks. Switching **Input backend** to **QMK Raw HID** reads 32-byte Raw HID reports directly from QMK firmware so encoders emit no keyboard keys at all.

See [docs/qmk-raw-hid.md](docs/qmk-raw-hid.md) for the exact packet format, custom keycode table, and `key-companion monitor-hid` test command.

## Installing

Run the Windows installer (`KeyCompanion-Setup-<version>.exe`). It installs for your user account only (no administrator prompt needed) into `%LOCALAPPDATA%\Programs\Key Companion`, adds a **Key Companion** Start Menu shortcut, and includes an option to launch silently in the tray when you sign in to Windows.

- Launching **Key Companion** from the Start Menu while it is already running in the tray brings up the settings window instead of starting a second copy.
- You can toggle **Launch at Windows login** at any time inside the settings window under **Startup & Diagnostics**.
- To uninstall, use **Windows Settings -> Apps -> Installed apps**.

> Note: On Windows 11, new tray icons sometimes start hidden under the `^` overflow arrow on the taskbar. You can drag the knob icons directly onto the taskbar to keep them visible.

## Settings and logs

Changes in the settings window save automatically to:

```text
%APPDATA%\key-companion\config.toml
```

If something goes wrong, runtime warnings and startup notes are logged to:

```text
%APPDATA%\key-companion\key-companion.log
```

## Building from source

If you want to build the installer yourself, tweak the tray icons, or work on the code, see [DEVELOPMENT.md](DEVELOPMENT.md).
