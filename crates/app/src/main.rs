//! Minimal CLI shell for `key-companion`.
//!
//! Exposes configuration tooling, live Windows audio endpoint enumeration
//! through the `WASAPI` backend, and the `run` daemon that maps the three
//! physical knobs to audio through the low-level keyboard hook.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use clap::{Parser, Subcommand};
use key_companion_core::audio::AudioBackend;
use key_companion_core::config::{InputConfig, KnobRole, MixCeiling};
use key_companion_core::engine::{Engine, KnobState};
use key_companion_core::input::InputHandle;
use key_companion_core::model::{
    AudioDeviceInfo, DeviceDirection, EndpointTarget, HidDeviceInfo, KnobAction, KnobEvent, KnobId,
};
use key_companion_core::tray_render::{
    encode_ico, encode_png_rgba, render_app_icon, render_icon_preview_sheet,
};
use key_companion_core::{AppConfig, Error, Result};
use key_companion_win::{
    RawHidPacket, RawHidStatus, WasapiBackend, create_input_source_with_hid_status,
    list_hid_devices, start_raw_hid_monitor,
};

/// Configuration and diagnostics for the key-companion knob daemon.
#[derive(Debug, Parser)]
#[command(name = "key-companion", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print the built-in default configuration as TOML.
    ShowDefaultConfig,
    /// Load and validate a TOML configuration file.
    CheckConfig {
        /// Path to the configuration file to check.
        path: PathBuf,
    },
    /// List the active Windows playback and recording devices.
    ListDevices,
    /// List connected USB HID devices and flag QMK Raw HID support.
    ListHid,
    /// Monitor live QMK Raw HID (`0xFF60:0x61`) packets for firmware diagnostics.
    MonitorHid {
        /// Optional config file whose `selected_hid_devices` filter should be applied.
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Run the knob daemon against real Windows audio.
    Run {
        /// Path to a TOML configuration file (defaults to the built-in config).
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Render a PNG contact sheet of all tray icons (16px, 32px, and 4x zoomed).
    PreviewIcons {
        /// Output PNG path (defaults to `icon-preview.png`).
        #[arg(short, long, default_value = "icon-preview.png")]
        out: PathBuf,
    },
    /// Generate a multi-resolution Windows `.ico` file from the built-in app icon.
    ExportAppIcon {
        /// Output ICO path (defaults to `assets/app.ico`).
        #[arg(short, long, default_value = "assets/app.ico")]
        out: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::ShowDefaultConfig => {
            let toml = AppConfig::default().to_toml_string()?;
            println!("{}", toml.trim_end());
        }
        Command::CheckConfig { path } => {
            let config = AppConfig::load_from_path(&path)?;
            println!(
                "OK: `{}` is a valid configuration ({} knob(s) configured)",
                path.display(),
                config.knobs.len()
            );
        }
        Command::ListDevices => {
            let backend = WasapiBackend::new()?;
            let devices = backend.list_devices()?;
            print!("{}", format_device_list(&devices));
        }
        Command::ListHid => {
            let devices = list_hid_devices()?;
            print!("{}", format_hid_list(&devices));
        }
        Command::MonitorHid { config } => {
            run_hid_monitor(config)?;
        }
        Command::Run { config } => {
            run_daemon(config)?;
        }
        Command::PreviewIcons { out } => {
            let (width, height, rgba) = render_icon_preview_sheet();
            let png = encode_png_rgba(width, height, &rgba);
            write_artifact(&out, &png)?;
            println!(
                "Wrote icon preview contact sheet ({width}x{height}) to `{}`",
                out.display()
            );
        }
        Command::ExportAppIcon { out } => {
            let frames = [16_u32, 32, 48, 256]
                .into_iter()
                .map(|size| (size, render_app_icon(size)))
                .collect::<Vec<_>>();
            let ico = encode_ico(&frames);
            write_artifact(&out, &ico)?;
            println!("Wrote multi-resolution app icon to `{}`", out.display());
        }
    }
    Ok(())
}

/// Writes binary output, creating any missing parent directories first.
fn write_artifact(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| Error::ConfigIo {
            path: path.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(path, bytes).map_err(|source| Error::ConfigIo {
        path: path.to_path_buf(),
        source,
    })
}

/// Runs the knob daemon until `Ctrl+C` (or the input channel closes).
fn run_daemon(config_path: Option<PathBuf>) -> Result<()> {
    let (config, source) = match config_path {
        Some(path) => (
            AppConfig::load_from_path(&path)?,
            format!("`{}`", path.display()),
        ),
        None => (AppConfig::default(), "built-in default".to_owned()),
    };

    let backend = WasapiBackend::new()?;
    let mut engine = Engine::new(config.clone(), backend)?;

    let hid_status_cb = Arc::new(|status: RawHidStatus| {
        for line in format_raw_hid_status(&status) {
            eprintln!("raw-hid: {line}");
        }
    });
    let input_source = create_input_source_with_hid_status(&config, Some(hid_status_cb))?;
    let (sender, receiver) = mpsc::channel();
    let handle: Box<dyn InputHandle> = input_source.start(sender)?;

    // Shared so the signal handler and the normal exit path both stop it exactly
    // once, whichever runs first.
    let handle_slot = Arc::new(Mutex::new(Some(handle)));
    {
        let handle_slot = Arc::clone(&handle_slot);
        ctrlc::set_handler(move || {
            let Ok(mut slot) = handle_slot.lock() else {
                return;
            };
            if let Some(handle) = slot.take() {
                let _ = handle.stop();
            }
        })
        .map_err(|error| {
            key_companion_core::Error::InputBackend(format!(
                "failed to install the Ctrl+C handler: {error}"
            ))
        })?;
    }

    print_startup_summary(&config, &source);

    for event in receiver {
        match engine.handle_event(event) {
            Ok(state) => println!("{}", format_knob_state(event.knob, state)),
            Err(error) => eprintln!("warning: {}: {error}", event.knob),
        }
    }

    // Normal exit: the hook thread has already dropped its sender, so the loop
    // above ended. Stop the handle if `Ctrl+C` did not already do so.
    if let Ok(mut slot) = handle_slot.lock()
        && let Some(handle) = slot.take()
    {
        let _ = handle.stop();
    }

    println!("Stopped.");
    Ok(())
}

/// Prints incoming QMK Raw HID packets live until `Ctrl+C`.
fn run_hid_monitor(config_path: Option<PathBuf>) -> Result<()> {
    let selected_devices = match config_path {
        Some(path) => AppConfig::load_from_path(&path)?.selected_hid_devices,
        None => Vec::new(),
    };

    println!("key-companion: monitoring QMK Raw HID (0xFF60:0x61)");
    if selected_devices.is_empty() {
        println!("  filter: all connected QMK Raw HID devices");
    } else {
        let list = selected_devices
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("  filter: {list}");
    }

    let status_cb = Arc::new(|status: RawHidStatus| {
        for line in format_raw_hid_status(&status) {
            println!("  {line}");
        }
    });
    let (sender, receiver) = mpsc::channel();
    let handle = start_raw_hid_monitor(selected_devices, sender, Some(status_cb))?;
    let handle_slot = Arc::new(Mutex::new(Some(handle)));
    {
        let handle_slot = Arc::clone(&handle_slot);
        ctrlc::set_handler(move || {
            let Ok(mut slot) = handle_slot.lock() else {
                return;
            };
            if let Some(mut handle) = slot.take() {
                handle.shutdown();
            }
        })
        .map_err(|error| {
            Error::InputBackend(format!("failed to install the Ctrl+C handler: {error}"))
        })?;
    }

    println!("Turn or press a knob... Press Ctrl+C to stop.");

    for packet in receiver {
        println!("{}", format_raw_hid_packet(&packet));
    }

    if let Ok(mut slot) = handle_slot.lock()
        && let Some(mut handle) = slot.take()
    {
        handle.shutdown();
    }

    println!("Stopped.");
    Ok(())
}

/// Formats live Raw HID connection status and any open errors for CLI output.
fn format_raw_hid_status(status: &RawHidStatus) -> Vec<String> {
    let mut lines = Vec::new();
    if status.open_devices.is_empty() {
        lines.push("opened: (none — waiting for a QMK Raw HID device)".to_owned());
    } else {
        let devices = status
            .open_devices
            .iter()
            .map(|device| {
                if device.product.is_empty() {
                    device.id.to_string()
                } else {
                    format!("{} ({})", device.id, device.product)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("opened: {devices}"));
    }
    for error in &status.errors {
        lines.push(format!("warning: {error}"));
    }
    lines
}

/// Formats one Raw HID packet for `monitor-hid` output.
fn format_raw_hid_packet(packet: &RawHidPacket) -> String {
    let product = if packet.product.is_empty() {
        String::new()
    } else {
        format!(" ({})", packet.product)
    };
    let decoded = match packet.event {
        Some(KnobEvent {
            knob,
            action: KnobAction::Turn(delta),
        }) => format!("{knob} turn {delta:+}"),
        Some(KnobEvent {
            knob,
            action: KnobAction::Press,
        }) => format!("{knob} press"),
        None => "ignored (non-Key-Companion packet)".to_owned(),
    };
    let preview_len = packet.bytes.len().min(12);
    let mut hex = String::new();
    for (index, byte) in packet.bytes[..preview_len].iter().enumerate() {
        if index > 0 {
            hex.push(' ');
        }
        let _ = write!(hex, "{byte:02X}");
    }
    if packet.bytes.len() > preview_len {
        hex.push_str(" ...");
    }
    format!("[{}{product}] {decoded} | {hex}", packet.device)
}

/// Prints a concise summary of the configuration and the bindings in effect.
fn print_startup_summary(config: &AppConfig, source: &str) {
    println!("key-companion: starting");
    println!("  config: {source}");
    match &config.input {
        InputConfig::KeyboardHook {
            q11_left,
            q11_right,
            q0,
        } => {
            for (label, keymap) in [
                ("Q11 Left ", q11_left),
                ("Q11 Right", q11_right),
                ("Q0       ", q0),
            ] {
                println!(
                    "  {label} keys: ccw={:?} cw={:?} press={:?}",
                    keymap.ccw, keymap.cw, keymap.press
                );
            }
        }
        InputConfig::RawHid => {
            if config.selected_hid_devices.is_empty() {
                println!("  input: raw_hid (0xFF60:0x61, all QMK Raw HID devices)");
            } else {
                let ids = config
                    .selected_hid_devices
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("  input: raw_hid (0xFF60:0x61, devices: {ids})");
            }
        }
    }
    for knob in KnobId::ALL {
        if let Some(entry) = config.knobs.iter().find(|entry| entry.id == knob) {
            println!("  {knob} -> {}", describe_role(&entry.role));
        }
    }
    println!("Listening for knob events... Press Ctrl+C to stop.");
}

/// Describes a knob's role for the startup summary.
fn describe_role(role: &KnobRole) -> String {
    match role {
        KnobRole::Volume {
            target,
            step,
            press_mutes,
        } => format!(
            "volume {} (step {step}, press {})",
            describe_target(target),
            if *press_mutes {
                "mutes"
            } else {
                "does nothing"
            }
        ),
        KnobRole::DeviceMix {
            left,
            right,
            step,
            ceiling,
            ..
        } => format!(
            "mix {} <-> {} (step {step}, ceiling: {})",
            describe_target(left),
            describe_target(right),
            describe_ceiling(*ceiling)
        ),
        KnobRole::Unassigned => "unassigned".to_owned(),
    }
}

/// Describes a [`MixCeiling`] in human-readable terms.
fn describe_ceiling(ceiling: MixCeiling) -> String {
    match ceiling {
        MixCeiling::Fixed { volume } => format!("{}%", volume.percent()),
        MixCeiling::Knob { knob } => knob.to_string(),
    }
}

/// Describes an [`EndpointTarget`] in human-readable terms.
fn describe_target(target: &EndpointTarget) -> String {
    match target {
        EndpointTarget::DefaultRender => "default audio (render)".to_owned(),
        EndpointTarget::DefaultCapture => "default audio (capture)".to_owned(),
        EndpointTarget::DefaultCommunicationsRender => "default communications (render)".to_owned(),
        EndpointTarget::DefaultCommunicationsCapture => {
            "default communications (capture)".to_owned()
        }
        EndpointTarget::ById { id } => format!("id `{}`", id.as_str()),
        EndpointTarget::ByName { name } => format!("name `{name}`"),
    }
}

/// Formats one knob's post-event state as a concise status line.
fn format_knob_state(knob: KnobId, state: KnobState) -> String {
    match state {
        KnobState::Volume { volume, muted } => {
            let muted = if muted { "muted" } else { "unmuted" };
            format!("[{knob}] Volume: {}% ({muted})", volume.percent())
        }
        KnobState::DeviceMix {
            balance,
            left_gain,
            right_gain,
        } => format!(
            "[{knob}] Mix: balance={:.2} (left={}%, right={}%)",
            balance.as_f32(),
            left_gain.percent(),
            right_gain.percent()
        ),
        KnobState::Unassigned => format!("[{knob}] Unassigned"),
    }
}

/// Renders the device list grouped by direction, tagging default endpoints.
///
/// Each entry shows the friendly name, a role tag when the endpoint is one of
/// Windows' defaults (`[default]` for `eConsole`, `[comms]` for
/// `eCommunications`, or `[default, comms]` when it serves both), and the
/// stable endpoint id so the id can be pasted into `config.toml` as a `by_id`
/// target.
fn format_device_list(devices: &[AudioDeviceInfo]) -> String {
    let mut output = String::new();
    output.push_str("Playback devices (render):\n");
    write_device_section(&mut output, devices, DeviceDirection::Render);
    output.push('\n');
    output.push_str("Recording devices (capture):\n");
    write_device_section(&mut output, devices, DeviceDirection::Capture);
    output
}

/// Returns the role tag for a device, if it is any kind of default.
fn device_role_tag(device: &AudioDeviceInfo) -> Option<&'static str> {
    match (device.is_default, device.is_default_communications) {
        (true, true) => Some("default, comms"),
        (true, false) => Some("default"),
        (false, true) => Some("comms"),
        (false, false) => None,
    }
}

/// Writes one direction's devices, or `(none)` when the section is empty.
fn write_device_section(
    output: &mut String,
    devices: &[AudioDeviceInfo],
    direction: DeviceDirection,
) {
    let mut any = false;
    for device in devices
        .iter()
        .filter(|device| device.direction == direction)
    {
        any = true;
        match device_role_tag(device) {
            Some(tag) => {
                let _ = writeln!(output, "  {} [{tag}]", device.name);
            }
            None => {
                let _ = writeln!(output, "  {}", device.name);
            }
        }
        let _ = writeln!(output, "      id: {}", device.id.as_str());
    }
    if !any {
        output.push_str("  (none)\n");
    }
}

/// Renders the connected HID devices, flagging QMK Raw HID support.
///
/// Each entry shows `VID:PID`, an optional `[QMK Raw HID]` badge, the product
/// name, the manufacturer, and the number of HID interfaces that were grouped
/// into the entry.
fn format_hid_list(devices: &[HidDeviceInfo]) -> String {
    if devices.is_empty() {
        return "No HID devices found.\n".to_owned();
    }

    let mut output = String::new();
    for device in devices {
        let badge = if device.has_raw_hid {
            " [QMK Raw HID]"
        } else {
            ""
        };
        let _ = writeln!(
            output,
            "{:04X}:{:04X}{badge}",
            device.vendor_id, device.product_id
        );
        let product = if device.product.is_empty() {
            "(unknown)"
        } else {
            device.product.as_str()
        };
        let manufacturer = if device.manufacturer.is_empty() {
            "(unknown)"
        } else {
            device.manufacturer.as_str()
        };
        let _ = writeln!(output, "    product:      {product}");
        let _ = writeln!(output, "    manufacturer: {manufacturer}");
        let _ = writeln!(output, "    interfaces:   {}", device.interface_count);
    }
    output
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use clap::Parser;
    use key_companion_core::config::{KnobRole, MixCeiling};
    use key_companion_core::engine::KnobState;
    use key_companion_core::model::{
        AudioDeviceInfo, DeviceDirection, DeviceId, EndpointTarget, HidDeviceId, HidDeviceInfo,
        KnobAction, KnobEvent, KnobId, Volume,
    };
    use key_companion_win::RawHidPacket;

    use super::{
        Cli, Command, describe_role, device_role_tag, format_device_list, format_hid_list,
        format_knob_state, format_raw_hid_packet,
    };

    fn device(
        id: &str,
        name: &str,
        direction: DeviceDirection,
        is_default: bool,
        is_default_communications: bool,
    ) -> AudioDeviceInfo {
        AudioDeviceInfo {
            id: DeviceId::new(id).unwrap(),
            name: name.to_owned(),
            direction,
            is_default,
            is_default_communications,
        }
    }

    #[test]
    fn parses_show_default_config() {
        let cli = Cli::try_parse_from(["key-companion", "show-default-config"]).unwrap();
        assert!(matches!(cli.command, Command::ShowDefaultConfig));
    }

    #[test]
    fn parses_check_config_with_path() {
        let cli = Cli::try_parse_from(["key-companion", "check-config", "config.toml"]).unwrap();
        match cli.command {
            Command::CheckConfig { path } => {
                assert_eq!(path, std::path::PathBuf::from("config.toml"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn check_config_requires_path() {
        assert!(Cli::try_parse_from(["key-companion", "check-config"]).is_err());
    }

    #[test]
    fn parses_list_devices() {
        let cli = Cli::try_parse_from(["key-companion", "list-devices"]).unwrap();
        assert!(matches!(cli.command, Command::ListDevices));
    }

    #[test]
    fn parses_list_hid() {
        let cli = Cli::try_parse_from(["key-companion", "list-hid"]).unwrap();
        assert!(matches!(cli.command, Command::ListHid));
    }

    #[test]
    fn parses_monitor_hid_with_optional_config() {
        let bare = Cli::try_parse_from(["key-companion", "monitor-hid"]).unwrap();
        assert!(matches!(bare.command, Command::MonitorHid { config: None }));

        let with_cfg =
            Cli::try_parse_from(["key-companion", "monitor-hid", "-c", "config.toml"]).unwrap();
        match with_cfg.command {
            Command::MonitorHid { config } => {
                assert_eq!(config, Some(std::path::PathBuf::from("config.toml")));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn formats_decoded_and_ignored_raw_hid_packets() {
        let decoded = RawHidPacket {
            device: HidDeviceId {
                vendor_id: 0x3434,
                product_id: 0x01E0,
            },
            product: "Keychron Q11".to_owned(),
            bytes: vec![0x4B, 0x43, 0x01, 0x01, 0x01, 0x02, 0x01, 0x00],
            event: Some(KnobEvent {
                knob: KnobId::Q11Left,
                action: KnobAction::Turn(1),
            }),
        };
        let line = format_raw_hid_packet(&decoded);
        assert!(line.contains("[3434:01E0 (Keychron Q11)]"), "{line}");
        assert!(line.contains("Q11 Left turn +1"), "{line}");
        assert!(line.contains("4B 43 01 01 01 02 01 00"), "{line}");

        let ignored = RawHidPacket {
            device: HidDeviceId {
                vendor_id: 0x3434,
                product_id: 0x0131,
            },
            product: String::new(),
            bytes: vec![0x01; 32],
            event: None,
        };
        let line = format_raw_hid_packet(&ignored);
        assert!(line.contains("[3434:0131]"), "{line}");
        assert!(line.contains("ignored"), "{line}");
        assert!(line.ends_with(" ..."), "{line}");
    }

    #[test]
    fn parses_preview_icons_and_export_app_icon() {
        let preview = Cli::try_parse_from(["key-companion", "preview-icons"]).unwrap();
        match preview.command {
            Command::PreviewIcons { out } => {
                assert_eq!(out, std::path::PathBuf::from("icon-preview.png"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let ico =
            Cli::try_parse_from(["key-companion", "export-app-icon", "-o", "custom.ico"]).unwrap();
        match ico.command {
            Command::ExportAppIcon { out } => {
                assert_eq!(out, std::path::PathBuf::from("custom.ico"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn hid_device(
        vendor_id: u16,
        product_id: u16,
        manufacturer: &str,
        product: &str,
        has_raw_hid: bool,
        interface_count: u16,
    ) -> HidDeviceInfo {
        HidDeviceInfo {
            vendor_id,
            product_id,
            manufacturer: manufacturer.to_owned(),
            product: product.to_owned(),
            has_raw_hid,
            interface_count,
        }
    }

    #[test]
    fn format_hid_list_prints_none_when_empty() {
        assert_eq!(format_hid_list(&[]), "No HID devices found.\n");
    }

    #[test]
    fn format_hid_list_shows_vid_pid_badge_and_details() {
        let devices = [
            hid_device(0x3434, 0x0A11, "Keychron", "Keychron Q11", true, 4),
            hid_device(0x1234, 0x5678, "", "", false, 1),
        ];
        let output = format_hid_list(&devices);

        assert!(output.contains("3434:0A11 [QMK Raw HID]"), "{output}");
        assert!(output.contains("product:      Keychron Q11"), "{output}");
        assert!(output.contains("manufacturer: Keychron"), "{output}");
        assert!(output.contains("interfaces:   4"), "{output}");

        assert!(output.contains("1234:5678\n"), "{output}");
        assert!(!output.contains("1234:5678 [QMK Raw HID]"), "{output}");
        assert!(output.contains("product:      (unknown)"), "{output}");
        assert!(output.contains("manufacturer: (unknown)"), "{output}");
    }

    #[test]
    fn parses_run_without_config() {
        let cli = Cli::try_parse_from(["key-companion", "run"]).unwrap();
        match cli.command {
            Command::Run { config } => assert!(config.is_none()),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_run_with_short_and_long_config() {
        let short = Cli::try_parse_from(["key-companion", "run", "-c", "config.toml"]).unwrap();
        let Command::Run { config } = short.command else {
            panic!("expected run");
        };
        assert_eq!(config, Some(std::path::PathBuf::from("config.toml")));

        let long = Cli::try_parse_from(["key-companion", "run", "--config", "other.toml"]).unwrap();
        let Command::Run { config } = long.command else {
            panic!("expected run");
        };
        assert_eq!(config, Some(std::path::PathBuf::from("other.toml")));
    }

    #[test]
    fn rejects_unknown_subcommand() {
        assert!(Cli::try_parse_from(["key-companion", "nope"]).is_err());
    }

    #[test]
    fn format_device_list_prints_none_for_empty_sections() {
        let output = format_device_list(&[]);
        assert!(
            output.starts_with("Playback devices (render):\n"),
            "{output}"
        );
        assert!(
            output.contains("Recording devices (capture):\n"),
            "{output}"
        );
        assert_eq!(output.matches("(none)").count(), 2, "{output}");
    }

    #[test]
    fn device_role_tags_cover_every_combination() {
        assert_eq!(
            device_role_tag(&device("a", "A", DeviceDirection::Render, true, true)),
            Some("default, comms")
        );
        assert_eq!(
            device_role_tag(&device("a", "A", DeviceDirection::Render, true, false)),
            Some("default")
        );
        assert_eq!(
            device_role_tag(&device("a", "A", DeviceDirection::Render, false, true)),
            Some("comms")
        );
        assert_eq!(
            device_role_tag(&device("a", "A", DeviceDirection::Render, false, false)),
            None
        );
    }

    #[test]
    fn format_device_list_groups_by_direction_and_tags_roles() {
        let devices = [
            device("render-1", "Speakers", DeviceDirection::Render, true, false),
            device("render-2", "Headset", DeviceDirection::Render, true, true),
            device(
                "render-3",
                "Headphones",
                DeviceDirection::Render,
                false,
                false,
            ),
            device(
                "capture-1",
                "Microphone",
                DeviceDirection::Capture,
                false,
                true,
            ),
        ];
        let output = format_device_list(&devices);

        let render_section = output.split("Recording devices (capture):").next().unwrap();
        assert!(render_section.contains("Speakers [default]"), "{output}");
        assert!(
            render_section.contains("Headset [default, comms]"),
            "{output}"
        );
        assert!(render_section.contains("  Headphones\n"), "{output}");
        assert!(!render_section.contains("Microphone"), "{output}");

        assert!(output.contains("Microphone [comms]"), "{output}");
        assert!(output.contains("id: render-1"), "{output}");
        assert!(output.contains("id: render-2"), "{output}");
        assert!(output.contains("id: render-3"), "{output}");
        assert!(output.contains("id: capture-1"), "{output}");
    }

    #[test]
    fn formats_volume_states() {
        assert_eq!(
            format_knob_state(
                KnobId::Q11Left,
                KnobState::Volume {
                    volume: Volume::clamped(0.74),
                    muted: false,
                },
            ),
            "[Q11 Left] Volume: 74% (unmuted)"
        );
        assert_eq!(
            format_knob_state(
                KnobId::Q0,
                KnobState::Volume {
                    volume: Volume::clamped(0.1),
                    muted: true,
                },
            ),
            "[Q0] Volume: 10% (muted)"
        );
    }

    #[test]
    fn formats_mix_states() {
        assert_eq!(
            format_knob_state(
                KnobId::Q11Right,
                KnobState::DeviceMix {
                    balance: key_companion_core::model::Balance::new(-0.25).unwrap(),
                    left_gain: Volume::clamped(1.0),
                    right_gain: Volume::clamped(0.75),
                },
            ),
            "[Q11 Right] Mix: balance=-0.25 (left=100%, right=75%)"
        );
    }

    #[test]
    fn formats_unassigned_states() {
        assert_eq!(
            format_knob_state(KnobId::Q11Left, KnobState::Unassigned),
            "[Q11 Left] Unassigned"
        );
    }

    #[test]
    fn describes_fixed_and_linked_mix_ceilings() {
        let linked = KnobRole::DeviceMix {
            left: EndpointTarget::DefaultRender,
            right: EndpointTarget::DefaultCommunicationsRender,
            step: 0.05,
            ceiling: MixCeiling::Knob {
                knob: KnobId::Q11Left,
            },
            press_resets: true,
        };
        let text = describe_role(&linked);
        assert!(text.contains("ceiling: Q11 Left"), "{text}");

        let fixed = KnobRole::DeviceMix {
            left: EndpointTarget::DefaultRender,
            right: EndpointTarget::DefaultCommunicationsRender,
            step: 0.05,
            ceiling: MixCeiling::Fixed {
                volume: Volume::clamped(0.8),
            },
            press_resets: true,
        };
        let text = describe_role(&fixed);
        assert!(text.contains("ceiling: 80%"), "{text}");
    }
}
