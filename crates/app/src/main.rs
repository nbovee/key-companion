//! Minimal CLI shell for `key-companion`.
//!
//! Exposes configuration tooling, live Windows audio endpoint and HID
//! enumeration, icon export utilities, and the `run` daemon that maps the three
//! physical knobs to audio through either the low-level keyboard hook or QMK
//! Raw HID.

#![forbid(unsafe_code)]

mod format;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use clap::{Parser, Subcommand};
use key_companion_core::audio::AudioBackend;
use key_companion_core::engine::Engine;
use key_companion_core::input::InputHandle;
use key_companion_core::tray_render::{
    encode_ico, encode_png_rgba, render_app_icon, render_icon_preview_sheet,
};
use key_companion_core::{AppConfig, Error, Result};
use key_companion_win::{
    RawHidStatus, WasapiBackend, create_input_source_with_hid_status, list_hid_devices,
    start_raw_hid_monitor,
};

use crate::format::{
    format_device_list, format_hid_list, format_knob_state, format_raw_hid_packet,
    format_raw_hid_status, print_startup_summary,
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
fn write_artifact(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(path, bytes).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Signals and joins the shutdown waiter thread on drop so input handles are
/// always stopped cleanly on normal exit, Ctrl+C, or panic unwind.
struct ShutdownWaiter {
    stop_tx: mpsc::Sender<()>,
    waiter: Option<JoinHandle<()>>,
}

impl Drop for ShutdownWaiter {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.join();
        }
    }
}

/// Runs `body` while routing `Ctrl+C` through a non-blocking channel to a
/// dedicated waiter thread that stops `handle` once and joins before returning.
fn run_with_ctrlc_shutdown<H, Stop, Body>(handle: H, stop: Stop, body: Body) -> Result<()>
where
    H: Send + 'static,
    Stop: FnOnce(H) + Send + 'static,
    Body: FnOnce(),
{
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let waiter = thread::Builder::new()
        .name("key-companion-ctrlc".to_owned())
        .spawn(move || {
            let _ = stop_rx.recv();
            stop(handle);
        })
        .map_err(|error| Error::Platform(format!("failed to spawn shutdown waiter: {error}")))?;

    let _guard = ShutdownWaiter {
        stop_tx: stop_tx.clone(),
        waiter: Some(waiter),
    };

    ctrlc::set_handler(move || {
        // Non-blocking: signal the waiter thread rather than joining inside the
        // Windows console control handler.
        let _ = stop_tx.send(());
    })
    .map_err(|error| Error::Platform(format!("failed to install the Ctrl+C handler: {error}")))?;

    body();
    Ok(())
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

    run_with_ctrlc_shutdown(
        handle,
        |handle| {
            let _ = handle.stop();
        },
        || {
            print_startup_summary(&config, &source);
            for event in receiver {
                match engine.handle_event(event) {
                    Ok(state) => println!("{}", format_knob_state(event.knob, state)),
                    Err(error) => eprintln!("warning: {}: {error}", event.knob),
                }
            }
        },
    )?;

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

    run_with_ctrlc_shutdown(
        handle,
        |mut handle| handle.shutdown(),
        || {
            println!("Turn or press a knob... Press Ctrl+C to stop.");
            for packet in receiver {
                println!("{}", format_raw_hid_packet(&packet));
            }
        },
    )?;

    println!("Stopped.");
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;

    use clap::Parser;

    use super::{Cli, Command};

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
                assert_eq!(path, PathBuf::from("config.toml"));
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
                assert_eq!(config, Some(PathBuf::from("config.toml")));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn parses_preview_icons_and_export_app_icon() {
        let preview = Cli::try_parse_from(["key-companion", "preview-icons"]).unwrap();
        match preview.command {
            Command::PreviewIcons { out } => {
                assert_eq!(out, PathBuf::from("icon-preview.png"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let ico =
            Cli::try_parse_from(["key-companion", "export-app-icon", "-o", "custom.ico"]).unwrap();
        match ico.command {
            Command::ExportAppIcon { out } => {
                assert_eq!(out, PathBuf::from("custom.ico"));
            }
            other => panic!("unexpected command: {other:?}"),
        }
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
        assert_eq!(config, Some(PathBuf::from("config.toml")));

        let long = Cli::try_parse_from(["key-companion", "run", "--config", "other.toml"]).unwrap();
        let Command::Run { config } = long.command else {
            panic!("expected run");
        };
        assert_eq!(config, Some(PathBuf::from("other.toml")));
    }

    #[test]
    fn rejects_unknown_subcommand() {
        assert!(Cli::try_parse_from(["key-companion", "nope"]).is_err());
    }
}
