//! Native Windows desktop shell for `key-companion`.
//!
//! Launches directly into the system tray (one live icon per assigned knob),
//! with an optional GPUI settings window (`--open`) and 0% idle CPU: the only
//! wakeups come from knob turns/presses, Windows audio notifications, and
//! explicit UI commands.

#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod log;
mod runtime;
mod state;
mod tray;
mod window;

use std::path::PathBuf;
use std::process::ExitCode;

use async_channel::Receiver;
use gpui_kit::{App, AppContext as _, QuitMode};
use key_companion_core::config::{AppConfig, default_config_path};
use key_companion_win::{SingleInstanceOutcome, acquire_single_instance, is_autostart_enabled};

use crate::log::Level;
use crate::runtime::{RuntimeEvent, RuntimeHandle};
use crate::state::AppState;
use crate::tray::TrayCommand;
use crate::window::open_main_window;

/// Bundled startup dependencies handed into the GPUI `App` callback.
struct LaunchContext {
    config: AppConfig,
    config_path: PathBuf,
    log_path: PathBuf,
    autostart: bool,
    warning: Option<String>,
    runtime: RuntimeHandle,
    events: Receiver<RuntimeEvent>,
    tray_events: Receiver<TrayCommand>,
    open_on_start: bool,
}

/// Parsed command-line options.
#[derive(Debug, Default, PartialEq, Eq)]
struct Cli {
    config: Option<PathBuf>,
    open: bool,
    allow_multiple: bool,
}

/// Result of parsing arguments.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run(Cli),
    Help,
}

fn main() -> ExitCode {
    let command = match parse_args(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("error: {message}");
            print_usage();
            return ExitCode::FAILURE;
        }
    };

    let Command::Run(cli) = command else {
        print_usage();
        return ExitCode::SUCCESS;
    };

    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();

    let mut instance_warning = None;
    let instance_guard = if cli.allow_multiple {
        None
    } else {
        let activate_tx = tray_tx.clone();
        match acquire_single_instance(move || {
            let _ = activate_tx.try_send(TrayCommand::OpenSettings);
        }) {
            Ok(SingleInstanceOutcome::Primary(guard)) => Some(guard),
            Ok(SingleInstanceOutcome::SecondarySignaled) => {
                // Exit immediately without touching or truncating the primary
                // instance's log file.
                return ExitCode::SUCCESS;
            }
            Err(error) => {
                instance_warning = Some(format!("Could not acquire single-instance lock: {error}"));
                None
            }
        }
    };

    let (config, config_path, mut warning) = load_config(&cli);
    let log_path = log::init(
        &config_path,
        !cli.allow_multiple && instance_guard.is_some(),
    );
    if let Some(message) = &warning {
        log::log_line(Level::Warn, message);
    }
    if let Some(message) = instance_warning {
        log::log_line(Level::Warn, &message);
        if warning.is_none() {
            warning = Some(message);
        }
    }

    let autostart = match is_autostart_enabled() {
        Ok(enabled) => enabled,
        Err(error) => {
            log::log_line(
                Level::Warn,
                &format!("could not read autostart state: {error}"),
            );
            false
        }
    };

    let (runtime, events) = runtime::spawn(config.clone(), config_path.clone(), warning.clone());
    // Keep a handle so a platform-initiated exit still joins the worker.
    let shutdown = runtime.clone();

    tray::install_event_handlers(tray_tx.clone());

    let ctrlc_tx = tray_tx.clone();
    if let Err(error) = ctrlc::set_handler(move || {
        // A `try_send` failure only means the app is already shutting down.
        let _ = ctrlc_tx.try_send(TrayCommand::Quit);
    }) {
        // Release builds use `windows_subsystem = "windows"`, so there may be no
        // console to attach to. Tray *Quit* remains available in that case.
        log::log_line(
            Level::Warn,
            &format!("could not install Ctrl+C handler: {error}"),
        );
    }

    let launch = LaunchContext {
        config,
        config_path,
        log_path,
        autostart,
        warning,
        runtime,
        events,
        tray_events: tray_rx,
        open_on_start: cli.open,
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| setup(cx, launch));

    tray::clear_event_handlers();
    shutdown.shutdown();
    drop(instance_guard);
    log::log_line(Level::Info, "key-companion-gui exited cleanly");
    ExitCode::SUCCESS
}

/// Wires state, trays, the runtime event loop, and the window.
fn setup(cx: &mut App, launch: LaunchContext) {
    gpui_kit::init(cx);

    let LaunchContext {
        config,
        config_path,
        log_path,
        autostart,
        warning,
        runtime,
        events,
        tray_events,
        open_on_start,
    } = launch;

    let entity = cx
        .new(move |_cx| AppState::new(config, config_path, log_path, autostart, runtime, warning));

    let event_state = entity.clone();
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv().await {
            let is_loaded = matches!(event, RuntimeEvent::Loaded { .. });
            cx.update(|cx| {
                event_state.update(cx, |state, cx| state.handle_runtime_event(event, cx));
                if is_loaded && event_state.read(cx).tray_manager.is_empty() {
                    let message =
                        "The system tray could not be created. The settings window stays open instead."
                            .to_owned();
                    log::log_line(Level::Warn, &message);
                    event_state.update(cx, |state, cx| {
                        if state.warning.is_none() {
                            state.warning = Some(message);
                        }
                        cx.notify();
                    });
                    open_main_window(&event_state, cx);
                }
            });
        }
    })
    .detach();

    let tray_state = entity.clone();
    cx.spawn(async move |cx| {
        while let Ok(command) = tray_events.recv().await {
            let quit = matches!(command, TrayCommand::Quit);
            cx.update(|cx| match command {
                TrayCommand::OpenSettings => open_main_window(&tray_state, cx),
                TrayCommand::RefreshDevices => {
                    tray_state.update(cx, |state, _| state.refresh_devices());
                }
                TrayCommand::ToggleMute(knob) => {
                    tray_state.update(cx, |state, _| state.toggle_mute(knob));
                }
                TrayCommand::ResetMix(knob) => {
                    tray_state.update(cx, |state, _| state.reset_mix(knob));
                }
                TrayCommand::Quit => tray_state.update(cx, AppState::quit),
            });
            if quit {
                break;
            }
        }
    })
    .detach();

    if open_on_start {
        open_main_window(&entity, cx);
    }
}

/// Loads `--config <PATH>` or `%APPDATA%\key-companion\config.toml`.
fn load_config(cli: &Cli) -> (AppConfig, PathBuf, Option<String>) {
    let path = cli
        .config
        .clone()
        .or_else(default_config_path)
        .unwrap_or_else(|| PathBuf::from("config.toml"));

    match AppConfig::load_or_default(&path) {
        Ok(config) => (config, path, None),
        Err(error) => (
            AppConfig::default(),
            path.clone(),
            Some(format!(
                "Could not load `{}`: {error}. Using built-in defaults; changes will be saved there.",
                path.display()
            )),
        ),
    }
}

/// Parses `--config <PATH>`, `--config=<PATH>`, `--open`, `--allow-multiple`,
/// and `--help`.
fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut cli = Cli::default();
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--open" => cli.open = true,
            "--allow-multiple" => cli.allow_multiple = true,
            "--config" | "-c" => {
                let Some(value) = args.next() else {
                    return Err("`--config` requires a path".to_owned());
                };
                if value.is_empty() {
                    return Err("`--config` requires a path".to_owned());
                }
                cli.config = Some(PathBuf::from(value));
            }
            other if other.starts_with("--config=") => {
                let value = other.trim_start_matches("--config=");
                if value.is_empty() {
                    return Err("`--config` requires a path".to_owned());
                }
                cli.config = Some(PathBuf::from(value));
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    Ok(Command::Run(cli))
}

fn print_usage() {
    eprintln!("Usage: key-companion-gui [--config <PATH>] [--open] [--allow-multiple]");
    eprintln!("  --config <PATH>   Use a specific config.toml");
    eprintln!("  --open            Open the settings window on startup");
    eprintln!("  --allow-multiple  Bypass the single-instance guard");
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;

    use super::{Cli, Command, parse_args};

    fn parse(args: &[&str]) -> Result<Command, String> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn defaults_to_tray_only() {
        assert_eq!(parse(&[]).unwrap(), Command::Run(Cli::default()));
    }

    #[test]
    fn parses_open_allow_multiple_and_config_in_both_forms() {
        assert_eq!(
            parse(&["--config", "a.toml", "--open", "--allow-multiple"]).unwrap(),
            Command::Run(Cli {
                config: Some(PathBuf::from("a.toml")),
                open: true,
                allow_multiple: true,
            })
        );
        assert_eq!(
            parse(&["--config=b.toml"]).unwrap(),
            Command::Run(Cli {
                config: Some(PathBuf::from("b.toml")),
                open: false,
                allow_multiple: false,
            })
        );
    }

    #[test]
    fn rejects_missing_config_value_and_unknown_flags() {
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["--config", ""]).is_err());
        assert!(parse(&["--config="]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }

    #[test]
    fn help_is_a_distinct_outcome() {
        assert_eq!(parse(&["--help"]).unwrap(), Command::Help);
        assert_eq!(parse(&["-h"]).unwrap(), Command::Help);
    }
}
