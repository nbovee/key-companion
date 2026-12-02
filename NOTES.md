# key-companion — Design Notes

Working notes for a Rust/Windows utility that maps three physical rotary encoders to
Windows audio control. Captured before pausing implementation.

---

## 1. Goal & Hardware

### Hardware
- **Keychron Q11** — 2 rotary encoders (Left & Right)
- **Keychron Q0** — 1 rotary encoder
- Both boards are **wired** (USB).

### Knob roles (3 total)

| Knob | Hardware | Turn | Press |
|------|----------|------|-------|
| **Knob 1** | Q11 Left | Master volume (default playback device, or a pinned output) | Mute |
| **Knob 2** | Q11 Right | Device-to-device **mix** between two separate audio devices | Reset mix to center |
| **Knob 3** | Q0 | Individual output (or input/mic) device level | Mute |

---

## 2. Tech Stack & Local Environment

- **Rust on Windows**
  - `rustc 1.100.1` / `cargo 1.100.1`
  - Toolchain: `stable-x86_64-pc-windows-msvc`
  - **Edition 2024**, Cargo workspace with `resolver = "3"`, `rust-version = "1.88"`
  - `unsafe_code = "deny"` and `unsafe_op_in_unsafe_fn = "deny"` workspace-wide,
    plus strict `clippy::pedantic` lints (`unwrap_used` denied, `expect_used` warned).
- **UI / tray (Milestone 3)**
  - `gpui-kit` for the settings window and pure-GPUI knob/level rendering.
  - `tray-icon` for the 1–3 live Windows system-tray icons and quick-action
    menus. It replaced `gpui-tray` so each knob gets a distinct Win32 `uID`
    (see Milestone 3), keeping all UI and the event loop in GPUI.
  - Both live in `crates/gui` (`key-companion-gui`); the core stays UI-agnostic.
- **Windows Core Audio API (WASAPI)**
  - Accessed via the `windows` crate (Milestone 1B, `crates/win`).
  - Key interfaces: `IMMDeviceEnumerator` (device discovery/enumeration) and
    `IAudioEndpointVolume` (per-endpoint volume, mute, and scalar control).
- **Crates**
  - `crates/core` (`key-companion-core`) — pure Rust, no OS dependencies.
  - `crates/win` (`key-companion-win`) — Windows Core Audio (`WASAPI`) backend; the
    only crate that contains `unsafe` code, isolated in documented COM helpers.
  - `crates/app` (`key-companion`) — daemon + CLI shell.
  - `crates/gui` (`key-companion-gui`) — native Windows GPUI window and
    multi-icon system tray (safe Rust only; FFI is confined to `crates/win`).

---

## 3. Phased Input Strategy

All input backends sit behind a shared abstraction so the engine never knows how an
event was produced:

```
InputSource  ->  KnobEvent { id, Turn(delta) | Press }
```

### Phase 1 — MVP (Option A): F13–F24 via keyboard hook

Remap the 3 encoders in **VIA / Keychron Launcher** to `F13`–`F24` (no modifiers, so they
never collide with normal typing) and intercept/swallow them with a Windows
`WH_KEYBOARD_LL` low-level keyboard hook.

- Works over USB immediately with **zero firmware flashing** required.
- Suggested keymap:

| Encoder | CCW | CW | Press |
|---------|-----|----|-------|
| Q11 Left  | `F13` | `F14` | `F15` |
| Q11 Right | `F16` | `F17` | `F18` |
| Q0        | `F19` | `F20` | `F21` |

### Phase 2 — Future (Option B): QMK Raw HID

Custom QMK firmware sends 32-byte Raw HID packets (`Usage Page 0xFF60`,
`Usage 0x61`), read via `hidapi`.

- Eliminates global hooks and UAC concerns.
- Enables **bidirectional feedback** (e.g. RGB indicating mute / mix state).
- Both boards are wired USB, so Raw HID works cleanly without wireless firmware caveats.

---

## 4. Audio Mixer Design

Knob 2 uses a **ChatMix-style balance curve** whose ceiling is **dynamically driven by Knob 1 (Master)**. State tracks `master: Volume` (from Knob 1) and `balance: f32` in `[-1.0, 1.0]` (from Knob 2), applied to **Device A** (`DefaultRender`) and **Device B** (`DefaultCommunicationsRender`):

| Condition | Device A | Device B |
|-----------|----------|----------|
| Center (`0.0`) | `master` | `master` |
| Turn left (`< 0.0`) | stays `master` | `master * (1 + balance)` |
| Turn right (`> 0.0`) | `master * (1 - balance)` | stays `master` |

- **Knob 1 turn:** scales **both** Device A and Device B proportionally while preserving Knob 2's current mix balance.
- **Knob 1 press:** toggles mute across both mixed endpoints (master mute).
- **Knob 2 press:** resets `balance` to `0.0` (both back to `master`, never jumping above Knob 1's ceiling).

---

## 5. Milestone Plan

### Milestone 1A — pure-Rust core (done)

The workspace, domain model, config, and engine are complete and fully tested;
no OS-specific code has been written yet.

- **Workspace**: `crates/core` (`key-companion-core`) + `crates/app` (`key-companion`)
  (plus `crates/win` from Milestone 1B), Edition 2024, shared workspace lints,
  `rustfmt.toml`.
- **`error`**: typed `thiserror` errors and a crate-wide `Result<T>`.
- **`model`**: `Volume` and `Balance` newtypes that enforce their invariants on
  construction *and* deserialization; `KnobId`, `KnobAction`, `KnobEvent`,
  `DeviceId`, `DeviceDirection`, `AudioDeviceInfo`, `EndpointTarget`.
- **`mixer`**: pure `chat_mix_gains(balance, ceiling)` ChatMix curve.
- **`config`**: validated TOML config with defaults for all three knobs
  (Q11 Left = master volume, Q11 Right = device mix, Q0 = capture volume),
  `F13`–`F21` keyboard-hook bindings, semantic validation, and load/save APIs.
- **`audio` / `input`**: safe `AudioBackend` and `InputSource` traits, plus
  deterministic `MockAudioBackend` / `ScriptedInputSource` test doubles behind
  the `test-support` feature.
- **`engine`**: synchronous `Engine<A: AudioBackend>` turning `KnobEvent`s into
  backend calls, with `KnobState`/`EngineSnapshot` ready for future GPUI rendering.
- **`app`**: `show-default-config`, `check-config <PATH>`, and a placeholder
  `list-devices` (wired to real endpoints in Milestone 1B).

### Milestone 1B — Windows Core Audio (done)

All `WASAPI` access lives in the dedicated `crates/win` (`key-companion-win`) crate;
`crates/core` and `crates/app` are `#![forbid(unsafe_code)]`.

- **`WasapiBackend`** (`crates/win/src/wasapi.rs`) implements `AudioBackend`:
  - `list_devices` enumerates active render and capture endpoints with
    `IMMDeviceEnumerator` and marks the system default for each direction.
  - `get_volume` / `set_volume` / `get_mute` / `set_mute` use
    `IAudioEndpointVolume`, resolving `DefaultRender`, `DefaultCapture`, `ById`, and
    `ByName` targets.
  - RAII guards (`ComGuard` for `CoInitializeEx`/`CoUninitialize`, `CoTaskMemPwstr`
    for `CoTaskMemFree`) plus `PROPVARIANT`'s own `Drop` keep cleanup unconditional.
  - Friendly names come from `PKEY_Device_FriendlyName` (read-only `STGM_READ`);
    missing or blank names fall back to the stable endpoint id.
  - `ByName` matching is case-insensitive and exact-first, and reports ambiguity
    instead of silently choosing between devices.
- **`list-devices` CLI** prints real playback and recording endpoints grouped by
  direction, with a `*` default marker, friendly name, and stable endpoint id.
- **Tests** cover the pure name-resolution and output-formatting helpers. A
  read-only `WasapiBackend` smoke test runs with `KEY_COMPANION_WASAPI_SMOKE=1`
  and never changes volume or mute state.
- **Deferred to Milestone 2**: the `WH_KEYBOARD_LL` input backend and daemon wiring
  (now delivered there).

### Milestone 2 — Input backend and daemon wiring (done)

`WH_KEYBOARD_LL` input backend for the `F13`–`F24` keymaps (swallowing the bound
keys), wired through the existing `InputSource` trait into the synchronous `Engine`,
with configured endpoints resolved at startup. The QMK Raw HID backend from Phase 2
(`Usage Page 0xFF60`, `Usage 0x61`) remains the longer-term replacement.

- **Default Communications support**: `AudioDeviceInfo` now reports both the
  `eConsole` (`is_default`) and `eCommunications` (`is_default_communications`)
  role, `EndpointTarget` gained `DefaultCommunicationsRender` /
  `DefaultCommunicationsCapture`, and `list-devices` tags endpoints with
  `[default]`, `[comms]`, or `[default, comms]`.
- **Default Knob 2 mix**: Knob 2 now crossfades **Default Audio ↔ Default
  Communications** (both `eRender`), i.e. `left = default_render`,
  `right = default_communications_render`, `step = 0.05`, press resets to center.
  This makes the knob work out of the box without pinning a specific device name.
- **Keyboard hook** (`crates/win/src/hook.rs`): a pure, safe `KeymapTable` /
  `HookState` state machine maps `VK_F13..=VK_F24` to knob events, swallows
  bound keys, deduplicates held-knob press repeats, and always swallows bound
  key-ups. All Win32 calls live in a `#[allow(unsafe_code)] mod ffi` that keeps
  state in a thread-local on the dedicated hook thread (no `static mut`, no
  global mutex) and unhooks via RAII on every exit path.
- **`run` command**: `key-companion run [--config <PATH>]` starts the WASAPI
  backend and keyboard hook on the main thread, prints a startup summary, streams
  formatted knob states, warns (without crashing) on backend errors such as an
  unplugged device, and shuts down cleanly on `Ctrl+C`.

### Milestone 2B — Linked ChatMix ceiling (done)

Knob 2's `DeviceMix` ceiling is now coupled to Knob 1 (Master Volume) by default,
so the mix always scales within the master level instead of jumping to 100%.

- **`MixCeiling`** in `crates/core::config`: a `DeviceMix` ceiling is either
  `Fixed { volume }` (independent static maximum) or `Knob { knob }` (tracks a
  configured volume knob). Validation rejects self-references, references to
  unconfigured knobs, and references to anything that is not a `KnobRole::Volume`.
- **Default config**: `Q11Right` uses `ceiling = { kind = "knob", knob = "q11_left" }`.
- **Engine**: a linked master keeps a `cached_volume` so mix attenuation on
  `DefaultRender` never masquerades as the master level. Turning the master
  recomputes every linked mix from the *master* level (preserving balance);
  turning the mix scales within the master ceiling; pressing the mix resets to
  the master ceiling; pressing the master mutes every mixed endpoint
  (deduplicated). All backend writes complete before in-memory state commits, so
  a failing write leaves `cached_volume`, `balance`, and gains untouched.
- **Snapshot**: linked masters report `cached_volume` (falling back to the
  backend), and linked mixes recompute their gains from the master's real
  starting volume even before the first event.
- **Startup summary**: `describe_role` prints `ceiling: Q11 Left` for linked
  ceilings and `ceiling: 80%` for fixed ones.

### Milestone 3 — UI and tray (done)

`crates/gui` (`key-companion-gui`) is a native Windows binary built on
`gpui-kit` 0.6 and `tray-icon` 0.27. It runs directly in the system tray
(`QuitMode::Explicit`, no window unless `--open`) with **0% idle CPU**: a
dedicated worker thread owns `WasapiBackend`, `Engine`, and the
`KeyboardHookSource`, while a blocking `async-channel` carries knob events and
UI commands.

- **Tray**: one live 32×32 icon per active knob, in the physical
  **`Q11 Left · Q0 · Q11 Right`** desk order (the split Q11 halves flank the
  Q0 numpad; or one fallback icon when every knob is unassigned). Icons are
  re-rendered with `tray_render::render_knob_icon` on every turn, press, or UI
  change; tooltips report volume/mute or left/right mix gains. Right-click
  offers *Open Key Companion*, per-knob *Mute* (live checkmarks) and *Reset
  Mix*, *Refresh Devices*, and *Quit*. Left-click focuses the settings window
  (`with_menu_on_left_click(false)`); closing it returns to the tray.
- **Distinct pinned identities**: `tray-icon` replaced `gpui-tray` because
  `gpui-tray` hardcoded `uID = 1` on every icon. `tray-icon` assigns each icon
  a distinct Win32 `uID` (`1`, `2`, `3`) via its internal counter so Windows
  treats the three knobs as separate persistent tray items that can be
  reordered freely. (We deliberately avoid `with_guid` because `tray-icon`
  0.27.0's Windows `set_tooltip` omits `NIF_GUID`, which breaks live tooltip
  updates.) Trays are created once `RuntimeEvent::Loaded` arrives so icons
  and tooltips start with real audio levels immediately.
- **Clean `Ctrl+C`**: a `ctrlc` handler routes `Ctrl+C` into the same
  `TrayCommand::Quit` path as the tray menu, which drops every `TrayIcon`
  (immediate `Shell_NotifyIconW(NIM_DELETE)`), stops the hook and audio worker,
  and exits with status 0 — no ghost icons and no `STATUS_CONTROL_C_EXIT`.
- **Settings window** (~860×680, dark and scrollable): per-knob role switcher
  (Volume / Device Mix / Unassigned), live level and ChatMix meters with
  `-`/`+`, *Mute*, and *Reset Mix*, inline expandable endpoint pickers
  (Default Audio, Default Comms, Default Mic, Default Comms Mic, plus every
  live playback/recording endpoint), mix ceiling (Linked Knob or fixed %),
  step size (1/2/5/10%), and `F13`–`F24` bindings for CCW/CW/Press.
- **HID & input**: lists `key_companion_win::list_hid_devices()` with a
  `[QMK Raw HID]` badge, lets the selection be toggled into
  `AppConfig.selected_hid_devices`, and shows the Keyboard Hook as active with
  QMK Raw HID marked as Phase 2.
- **Config**: validated edits auto-save to `%APPDATA%\key-companion\config.toml`
  (or `--config <PATH>`); the worker re-installs the keyboard hook when the
  keymap or input backend changes. Only `--config <PATH>` and `--open` are
  accepted on the command line.

---

## 6. Operating Notes

- Run the standard checks before committing:
  `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`.
- Generate a starter config with `cargo run -p key-companion -- show-default-config`.
- List real endpoint names/ids with `cargo run -p key-companion -- list-devices`, then
  use them when you want to pin a device instead of the default/comms roles.
- Run the daemon (all three knobs live) with `cargo run -p key-companion -- run`
  (optionally `--config <PATH>`); press `Ctrl+C` to stop.
- Run the tray GUI with `cargo run -p key-companion-gui` (tray only) or
  `cargo run -p key-companion-gui -- --open` (tray + settings window); pass
  `--config <PATH>` to override `%APPDATA%\key-companion\config.toml`. Press
  `Ctrl+C` to remove all tray icons and exit cleanly (status 0).
- Run the read-only `WASAPI` smoke test with `KEY_COMPANION_WASAPI_SMOKE=1 cargo test
  -p key-companion-win`.

