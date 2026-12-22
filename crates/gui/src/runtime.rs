//! Dedicated audio + input worker thread.
//!
//! The worker owns the non-`Send`/blocking pieces of the application:
//! a [`WasapiBackend`] (COM apartment), an [`AudioWatcher`] (event-driven
//! `IMMNotificationClient` + `IAudioEndpointVolumeCallback` subscriptions), and
//! the [`KeyboardHookSource`] (a Win32 low-level hook thread). All knob events,
//! external Windows audio notifications, and UI commands are funnelled into a
//! single blocking channel, so the worker sleeps with 0% idle CPU and the GPUI
//! foreground only ever wakes up for a [`RuntimeEvent`] snapshot.
//!
//! The hook emits on a `std::sync::mpsc` channel (its [`InputSource`] contract);
//! a tiny bridge thread forwards those events into the same `async-channel` the
//! UI uses for commands.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};
use key_companion_core::audio::AudioBackend;
use key_companion_core::config::{AppConfig, InputConfig, KnobRole};
use key_companion_core::engine::{Engine, EngineSnapshot, KnobState};
use key_companion_core::input::{InputHandle, InputSource};
use key_companion_core::model::{
    AudioDeviceInfo, Balance, EndpointTarget, HidDeviceInfo, KnobEvent, KnobId,
};
use key_companion_win::{
    AudioChangeEvent, AudioWatcher, KeyboardHookSource, RawHidHandle, RawHidSource, RawHidStatus,
    WasapiBackend, list_hid_devices,
};

use crate::log::{self, Level};

/// Commands sent from the UI (or tray actions) to the worker thread.
#[derive(Debug)]
enum UiCommand {
    AdjustVolume { knob: KnobId, delta: f32 },
    AdjustBalance { knob: KnobId, delta: f32 },
    ResetMix { knob: KnobId },
    ToggleMute { knob: KnobId },
    ApplyConfig(Box<AppConfig>),
    RefreshDevices,
    RefreshHid,
    Shutdown,
}

/// Anything the worker consumes from the shared blocking channel.
#[derive(Debug)]
enum WorkerMessage {
    Knob(KnobEvent),
    Command(UiCommand),
    /// Coalesced wakeup from Windows Core Audio (`AudioWatcher`).
    ExternalAudioSync,
    /// Live open-device / error update from `RawHidSource`.
    RawHidStatus(RawHidStatus),
}

/// Coalesces bursts of WASAPI callbacks (e.g. dragging the Windows volume
/// slider) into a single wakeup message on the worker channel.
#[derive(Debug, Default)]
struct PendingAudioChanges {
    volume_changed: AtomicBool,
    devices_changed: AtomicBool,
    wake_pending: AtomicBool,
}

impl PendingAudioChanges {
    fn mark(&self, event: AudioChangeEvent) -> bool {
        match event {
            AudioChangeEvent::VolumeOrMuteChanged => {
                self.volume_changed.store(true, Ordering::Release);
            }
            AudioChangeEvent::DevicesChanged => {
                self.devices_changed.store(true, Ordering::Release);
            }
        }
        !self.wake_pending.swap(true, Ordering::AcqRel)
    }

    fn take(&self) -> (bool, bool) {
        // Clear `wake_pending` before reading the flags so an event arriving
        // concurrently always schedules a follow-up wakeup.
        self.wake_pending.store(false, Ordering::Release);
        let devices = self.devices_changed.swap(false, Ordering::AcqRel);
        let volume = self.volume_changed.swap(false, Ordering::AcqRel);
        (devices, volume)
    }
}

/// Snapshots pushed from the worker to the GPUI foreground.
#[derive(Debug)]
pub(crate) enum RuntimeEvent {
    /// Initial state after the backend, engine, and hook are up.
    Loaded {
        snapshot: EngineSnapshot,
        muted: Vec<(KnobId, bool)>,
        devices: Vec<AudioDeviceInfo>,
        hid: Vec<HidDeviceInfo>,
        warning: Option<String>,
    },
    /// Live knob state after a turn, press, external audio change, or UI command.
    Snapshot {
        snapshot: EngineSnapshot,
        muted: Vec<(KnobId, bool)>,
    },
    /// Refreshed audio endpoints.
    Devices(Vec<AudioDeviceInfo>),
    /// Refreshed HID devices.
    Hid(Vec<HidDeviceInfo>),
    /// Live open-device and error status from the QMK Raw HID backend.
    RawHidStatus(RawHidStatus),
    /// A validated configuration was applied (and saved when possible).
    Config {
        config: AppConfig,
        snapshot: EngineSnapshot,
        muted: Vec<(KnobId, bool)>,
        warning: Option<String>,
    },
    /// A non-fatal problem worth surfacing in the UI.
    Warning(String),
    /// Clears a previously surfaced warning once the underlying condition resolves.
    ClearWarning,
}

/// Cloneable handle used by the UI to talk to the worker.
#[derive(Clone)]
pub(crate) struct RuntimeHandle {
    commands: Sender<WorkerMessage>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
    bridge: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl RuntimeHandle {
    fn send(&self, command: UiCommand) {
        // A closed channel simply means the worker already shut down.
        let _ = self.commands.send_blocking(WorkerMessage::Command(command));
    }

    pub(crate) fn adjust_volume(&self, knob: KnobId, delta: f32) {
        self.send(UiCommand::AdjustVolume { knob, delta });
    }

    pub(crate) fn adjust_balance(&self, knob: KnobId, delta: f32) {
        self.send(UiCommand::AdjustBalance { knob, delta });
    }

    pub(crate) fn reset_mix(&self, knob: KnobId) {
        self.send(UiCommand::ResetMix { knob });
    }

    pub(crate) fn toggle_mute(&self, knob: KnobId) {
        self.send(UiCommand::ToggleMute { knob });
    }

    pub(crate) fn apply_config(&self, config: AppConfig) {
        self.send(UiCommand::ApplyConfig(Box::new(config)));
    }

    pub(crate) fn refresh_devices(&self) {
        self.send(UiCommand::RefreshDevices);
    }

    pub(crate) fn refresh_hid(&self) {
        self.send(UiCommand::RefreshHid);
    }

    /// Stops the worker, input hook, and COM apartment; idempotent.
    pub(crate) fn shutdown(&self) {
        self.send(UiCommand::Shutdown);
        join_slot(&self.worker);
        join_slot(&self.bridge);
    }
}

/// Takes and joins a thread handle if it is still present.
fn join_slot(slot: &Mutex<Option<JoinHandle<()>>>) {
    let Ok(mut slot) = slot.lock() else {
        return;
    };
    if let Some(handle) = slot.take() {
        let _ = handle.join();
    }
}

/// Starts the worker thread and returns its command handle plus the event feed.
pub(crate) fn spawn(
    config: AppConfig,
    config_path: PathBuf,
    initial_warning: Option<String>,
) -> (RuntimeHandle, Receiver<RuntimeEvent>) {
    let (commands, inbox) = async_channel::unbounded::<WorkerMessage>();
    let (events_out, events_in) = async_channel::unbounded::<RuntimeEvent>();

    // The keyboard hook insists on a `std::sync::mpsc::Sender`; the bridge
    // thread turns that into the same blocking channel the worker sleeps on.
    let (knob_tx, knob_rx) = mpsc::channel::<KnobEvent>();
    let bridge_tx = commands.clone();
    let bridge = match thread::Builder::new()
        .name("key-companion-input-bridge".to_owned())
        .spawn(move || {
            while let Ok(event) = knob_rx.recv() {
                if bridge_tx.send_blocking(WorkerMessage::Knob(event)).is_err() {
                    break;
                }
            }
        }) {
        Ok(handle) => Some(handle),
        Err(error) => {
            log::log_line(
                Level::Error,
                &format!("failed to spawn input bridge thread: {error}"),
            );
            None
        }
    };

    let worker_self_tx = commands.clone();
    let worker_events = events_out.clone();
    let worker = match thread::Builder::new()
        .name("key-companion-runtime".to_owned())
        .spawn(move || {
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                Worker::new(
                    config,
                    config_path,
                    initial_warning,
                    knob_tx,
                    worker_self_tx,
                    worker_events.clone(),
                )
                .run(&inbox);
            }));
            if result.is_err() {
                let message = "The audio worker stopped after an unexpected error.".to_owned();
                log::log_line(Level::Error, &message);
                let _ = worker_events.send_blocking(RuntimeEvent::Warning(message));
            }
        }) {
        Ok(handle) => Some(handle),
        Err(error) => {
            let message = format!("The audio worker thread could not start: {error}");
            log::log_line(Level::Error, &message);
            let _ = events_out.send_blocking(RuntimeEvent::Loaded {
                snapshot: empty_snapshot(),
                muted: Vec::new(),
                devices: Vec::new(),
                hid: Vec::new(),
                warning: Some(message),
            });
            None
        }
    };

    let handle = RuntimeHandle {
        commands,
        worker: Arc::new(Mutex::new(worker)),
        bridge: Arc::new(Mutex::new(bridge)),
    };
    (handle, events_in)
}

/// Active input handle owned by [`Worker`].
enum ActiveInput {
    Hook(Box<dyn InputHandle>),
    RawHid(RawHidHandle),
}

impl ActiveInput {
    fn stop(self) {
        match self {
            Self::Hook(handle) => {
                let _ = handle.stop();
            }
            Self::RawHid(mut handle) => handle.shutdown(),
        }
    }
}

/// The worker's owned state. Constructed on the worker thread only.
///
/// Field drop order is load-bearing for panic unwind safety: `input` stops
/// first, then `watcher` unregisters COM callbacks while the COM apartment
/// owned by `engine` is still alive, and `engine` drops last.
struct Worker {
    config: AppConfig,
    config_path: PathBuf,
    input: Option<ActiveInput>,
    watcher: Option<AudioWatcher>,
    engine: Option<Engine<WasapiBackend>>,
    pending_audio: Arc<PendingAudioChanges>,
    knob_tx: mpsc::Sender<KnobEvent>,
    self_tx: Sender<WorkerMessage>,
    out: Sender<RuntimeEvent>,
    snapshot: EngineSnapshot,
    muted: Vec<(KnobId, bool)>,
    warning: Option<String>,
    last_raw_hid_error: Option<String>,
}

impl Worker {
    fn new(
        config: AppConfig,
        config_path: PathBuf,
        initial_warning: Option<String>,
        knob_tx: mpsc::Sender<KnobEvent>,
        self_tx: Sender<WorkerMessage>,
        out: Sender<RuntimeEvent>,
    ) -> Self {
        Self {
            config,
            config_path,
            input: None,
            watcher: None,
            engine: None,
            pending_audio: Arc::new(PendingAudioChanges::default()),
            knob_tx,
            self_tx,
            out,
            snapshot: empty_snapshot(),
            muted: Vec::new(),
            warning: initial_warning,
            last_raw_hid_error: None,
        }
    }

    /// Boots the backend, engine, watcher, and input hook, then announces the result.
    fn run(mut self, inbox: &Receiver<WorkerMessage>) {
        self.boot();

        while let Ok(message) = inbox.recv_blocking() {
            let keep_running = match message {
                WorkerMessage::Knob(event) => {
                    self.handle_knob(event);
                    true
                }
                WorkerMessage::ExternalAudioSync => {
                    self.handle_external_audio_sync();
                    true
                }
                WorkerMessage::RawHidStatus(status) => {
                    self.handle_raw_hid_status(status);
                    true
                }
                WorkerMessage::Command(UiCommand::Shutdown) => false,
                WorkerMessage::Command(command) => {
                    self.handle_command(command);
                    true
                }
            };
            if !keep_running {
                break;
            }
        }

        if let Some(handle) = self.input.take() {
            handle.stop();
        }
        // Unregister COM callbacks while the COM apartment owned by `engine`
        // is still alive, then release COM and close the input bridge.
        drop(self.watcher.take());
        drop(self.engine.take());
        drop(self.knob_tx);
    }

    fn boot(&mut self) {
        let mut devices = Vec::new();
        match WasapiBackend::new() {
            Ok(backend) => {
                match backend.list_devices() {
                    Ok(list) => devices = list,
                    Err(error) => {
                        self.record_warning(format!(
                            "Windows audio endpoints could not be listed: {error}."
                        ));
                    }
                }
                match Engine::new(self.config.clone(), backend) {
                    Ok(engine) => {
                        self.engine = Some(engine);
                        self.start_audio_watcher();
                    }
                    Err(error) => {
                        self.record_warning(format!(
                            "The audio engine could not start: {error}. \
                             Knobs will not control audio until the configuration is fixed."
                        ));
                    }
                }
            }
            Err(error) => {
                self.record_warning(format!("Windows audio could not be initialized: {error}."));
            }
        }

        self.start_input();
        self.rebuild_snapshot();
        let hid = list_hid_devices().unwrap_or_default();
        let _ = self.out.send_blocking(RuntimeEvent::Loaded {
            snapshot: self.snapshot.clone(),
            muted: self.muted.clone(),
            devices,
            hid,
            warning: self.warning.clone(),
        });
    }

    /// Starts the event-driven WASAPI watcher for external volume/mute and
    /// device-change notifications.
    fn start_audio_watcher(&mut self) {
        let pending = Arc::clone(&self.pending_audio);
        let tx = self.self_tx.clone();
        let on_change = Arc::new(move |event: AudioChangeEvent| {
            if pending.mark(event) {
                let _ = tx.try_send(WorkerMessage::ExternalAudioSync);
            }
        });

        match AudioWatcher::new(on_change) {
            Ok(watcher) => {
                self.watcher = Some(watcher);
                self.sync_watcher_targets();
            }
            Err(error) => {
                log::log_line(
                    Level::Warn,
                    &format!("could not subscribe to Windows audio notifications: {error}"),
                );
            }
        }
    }

    /// Updates the set of watched WASAPI endpoints to match active knobs.
    fn sync_watcher_targets(&mut self) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        let targets = configured_targets(&self.config);
        watcher.watch_targets(&targets);
    }

    /// Handles coalesced external volume/mute or device hotplug notifications.
    fn handle_external_audio_sync(&mut self) {
        let (devices_changed, volume_changed) = self.pending_audio.take();
        if !devices_changed && !volume_changed {
            return;
        }

        if devices_changed {
            self.refresh_devices();
            self.sync_watcher_targets();
        }

        if let Some(engine) = self.engine.as_mut() {
            engine.invalidate_external_cache();
        }
        self.refresh();
    }

    /// (Re)starts the active input backend (`KeyboardHook` or `RawHid`).
    fn start_input(&mut self) {
        if let Some(handle) = self.input.take() {
            handle.stop();
        }

        match &self.config.input {
            InputConfig::KeyboardHook { .. } => {
                let _ = self
                    .out
                    .send_blocking(RuntimeEvent::RawHidStatus(RawHidStatus::default()));
                let source = match KeyboardHookSource::from_input_config(&self.config.input) {
                    Ok(source) => source,
                    Err(error) => {
                        self.warn(format!(
                            "The keyboard hook could not be configured: {error}"
                        ));
                        return;
                    }
                };
                match (Box::new(source) as Box<dyn InputSource>).start(self.knob_tx.clone()) {
                    Ok(handle) => {
                        log::log_line(Level::Info, "input backend started: keyboard-hook");
                        self.input = Some(ActiveInput::Hook(handle));
                    }
                    Err(error) => {
                        self.warn(format!("The keyboard hook could not start: {error}"));
                    }
                }
            }
            InputConfig::RawHid => {
                let tx = self.self_tx.clone();
                let on_status = Arc::new(move |status: RawHidStatus| {
                    let _ = tx.try_send(WorkerMessage::RawHidStatus(status));
                });
                let source = RawHidSource::new(self.config.selected_hid_devices.clone())
                    .with_status_callback(on_status);
                match source.start_raw_hid(self.knob_tx.clone()) {
                    Ok(handle) => {
                        log::log_line(Level::Info, "input backend started: raw-hid");
                        self.input = Some(ActiveInput::RawHid(handle));
                    }
                    Err(error) => {
                        self.warn(format!("The QMK Raw HID backend could not start: {error}"));
                    }
                }
            }
        }
    }

    /// Processes a live status snapshot from `RawHidSource`, logging any open
    /// errors and refreshing the enumerated HID device list on hotplug.
    fn handle_raw_hid_status(&mut self, status: RawHidStatus) {
        if !self.config.input.is_raw_hid() {
            return;
        }
        for error in &status.errors {
            log::log_line(Level::Warn, error);
        }
        if let Some(first_error) = status.errors.first() {
            self.last_raw_hid_error = Some(first_error.clone());
            self.warning = Some(first_error.clone());
            let _ = self
                .out
                .send_blocking(RuntimeEvent::Warning(first_error.clone()));
        } else if let Some(previous) = self.last_raw_hid_error.take()
            && self.warning.as_deref() == Some(previous.as_str())
        {
            self.warning = None;
            let _ = self.out.send_blocking(RuntimeEvent::ClearWarning);
        }
        let _ = self.out.send_blocking(RuntimeEvent::RawHidStatus(status));
        self.refresh_hid();
    }

    fn handle_knob(&mut self, event: KnobEvent) {
        let Some(engine) = self.engine.as_mut() else {
            return;
        };
        match engine.handle_event(event) {
            Ok(_) => self.refresh(),
            Err(error) => {
                self.warn(format!("{}: {error}", event.knob));
                self.refresh();
            }
        }
    }

    fn handle_command(&mut self, command: UiCommand) {
        match command {
            UiCommand::AdjustVolume { knob, delta } => {
                let Some(KnobState::Volume { volume, .. }) = self.snapshot.knob(knob).copied()
                else {
                    return;
                };
                if let Some(engine) = self.engine.as_mut() {
                    match engine.set_knob_volume(knob, volume.adjust(delta)) {
                        Ok(_) => self.refresh(),
                        Err(error) => self.warn(format!("{knob}: {error}")),
                    }
                }
            }
            UiCommand::AdjustBalance { knob, delta } => {
                let Some(KnobState::DeviceMix { balance, .. }) = self.snapshot.knob(knob).copied()
                else {
                    return;
                };
                if let Some(engine) = self.engine.as_mut() {
                    match engine.set_knob_balance(knob, balance.adjust(delta)) {
                        Ok(_) => self.refresh(),
                        Err(error) => self.warn(format!("{knob}: {error}")),
                    }
                }
            }
            UiCommand::ResetMix { knob } => {
                if let Some(engine) = self.engine.as_mut() {
                    match engine.set_knob_balance(knob, Balance::CENTER) {
                        Ok(_) => self.refresh(),
                        Err(error) => self.warn(format!("{knob}: {error}")),
                    }
                }
            }
            UiCommand::ToggleMute { knob } => self.toggle_mute(knob),
            UiCommand::ApplyConfig(config) => self.apply_config(*config),
            UiCommand::RefreshDevices => {
                self.refresh_devices();
                self.sync_watcher_targets();
                if let Some(engine) = self.engine.as_mut() {
                    engine.invalidate_external_cache();
                }
                self.refresh();
            }
            UiCommand::RefreshHid => {
                if let Some(ActiveInput::RawHid(handle)) = &self.input {
                    handle.request_rescan();
                }
                self.refresh_hid();
            }
            UiCommand::Shutdown => {}
        }
    }

    fn toggle_mute(&mut self, knob: KnobId) {
        let Some(engine) = self.engine.as_mut() else {
            return;
        };
        match engine.toggle_knob_mute(knob) {
            Ok(_) => self.refresh(),
            Err(error) => self.warn(format!("{knob}: {error}")),
        }
    }

    fn apply_config(&mut self, config: AppConfig) {
        if let Err(error) = config.validate() {
            self.record_warning(format!("The configuration was rejected: {error}"));
            self.emit_config_state();
            return;
        }

        let input_changed = config.input != self.config.input
            || (config.input.is_raw_hid()
                && config.selected_hid_devices != self.config.selected_hid_devices);
        let applied = match self.engine.as_mut() {
            Some(engine) => match engine.apply_config(config.clone()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.record_warning(format!("The configuration could not be applied: {error}"));
                    self.emit_config_state();
                    return;
                }
            },
            None => empty_snapshot(),
        };

        self.warning = None;
        self.config = config;
        self.sync_watcher_targets();

        if input_changed || self.input.is_none() {
            self.start_input();
        }

        if let Err(error) = self.config.save_to_path(&self.config_path) {
            self.record_warning(format!(
                "The configuration was applied but could not be saved: {error}"
            ));
        }

        self.snapshot = applied;
        self.recompute_state();
        self.emit_config_state();
    }

    fn record_warning(&mut self, message: String) {
        log::log_line(Level::Warn, &message);
        self.warning = Some(message);
    }

    fn emit_config_state(&self) {
        let _ = self.out.send_blocking(RuntimeEvent::Config {
            config: self.config.clone(),
            snapshot: self.snapshot.clone(),
            muted: self.muted.clone(),
            warning: self.warning.clone(),
        });
    }

    fn refresh_devices(&mut self) {
        let devices = match self.engine.as_ref() {
            Some(engine) => engine.backend().list_devices(),
            None => Ok(Vec::new()),
        };
        match devices {
            Ok(devices) => {
                let _ = self.out.send_blocking(RuntimeEvent::Devices(devices));
            }
            Err(error) => self.warn(format!("Audio devices could not be refreshed: {error}")),
        }
    }

    fn refresh_hid(&mut self) {
        match list_hid_devices() {
            Ok(devices) => {
                let _ = self.out.send_blocking(RuntimeEvent::Hid(devices));
            }
            Err(error) => self.warn(format!("HID devices could not be refreshed: {error}")),
        }
    }

    /// Rebuilds the cached snapshot and mute map, then notifies the UI.
    fn refresh(&mut self) {
        self.rebuild_snapshot();
        let _ = self.out.send_blocking(RuntimeEvent::Snapshot {
            snapshot: self.snapshot.clone(),
            muted: self.muted.clone(),
        });
    }

    /// Updates the cached snapshot and mute map without emitting an event.
    fn rebuild_snapshot(&mut self) {
        let snapshot = match self.engine.as_ref() {
            Some(engine) => match engine.snapshot() {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.warn(format!("Audio state could not be read: {error}"));
                    self.snapshot.clone()
                }
            },
            None => empty_snapshot(),
        };
        self.snapshot = snapshot;
        self.recompute_state();
    }

    fn recompute_state(&mut self) {
        self.muted = compute_mutes(self.engine.as_ref(), &self.config, &self.snapshot);
    }

    fn warn(&mut self, message: String) {
        log::log_line(Level::Warn, &message);
        self.warning = Some(message.clone());
        let _ = self.out.send_blocking(RuntimeEvent::Warning(message));
    }
}

/// Collects every distinct endpoint target referenced by active knobs.
fn configured_targets(config: &AppConfig) -> Vec<EndpointTarget> {
    let mut targets = Vec::new();
    for entry in &config.knobs {
        match &entry.role {
            KnobRole::Volume { target, .. } => {
                if !targets.contains(target) {
                    targets.push(target.clone());
                }
            }
            KnobRole::DeviceMix { left, right, .. } => {
                if !targets.contains(left) {
                    targets.push(left.clone());
                }
                if !targets.contains(right) {
                    targets.push(right.clone());
                }
            }
            KnobRole::Unassigned => {}
        }
    }
    targets
}

/// Computes which knobs are currently muted, for tray checkmarks.
fn compute_mutes(
    engine: Option<&Engine<WasapiBackend>>,
    config: &AppConfig,
    snapshot: &EngineSnapshot,
) -> Vec<(KnobId, bool)> {
    let Some(engine) = engine else {
        return Vec::new();
    };

    config
        .knobs
        .iter()
        .filter_map(|entry| match &entry.role {
            KnobRole::Volume { .. } => Some((
                entry.id,
                match snapshot.knob(entry.id) {
                    Some(KnobState::Volume { muted, .. }) => *muted,
                    _ => false,
                },
            )),
            KnobRole::DeviceMix { left, right, .. } => Some((
                entry.id,
                engine.backend().get_mute(left).unwrap_or(false)
                    && engine.backend().get_mute(right).unwrap_or(false),
            )),
            KnobRole::Unassigned => None,
        })
        .collect()
}

/// An empty snapshot, used when no audio backend is available.
pub(crate) fn empty_snapshot() -> EngineSnapshot {
    EngineSnapshot { knobs: Vec::new() }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use key_companion_core::config::AppConfig;
    use key_companion_win::AudioChangeEvent;

    use super::{PendingAudioChanges, configured_targets, empty_snapshot};

    #[test]
    fn empty_snapshot_has_no_knobs() {
        assert_eq!(empty_snapshot().knobs.len(), 0);
    }

    #[test]
    fn configured_targets_deduplicates_shared_endpoints() {
        let targets = configured_targets(&AppConfig::default());
        // Default config uses DefaultRender (shared by Q11Left + Q11Right left),
        // DefaultCapture (Q0), and DefaultCommunicationsRender (Q11Right right).
        assert_eq!(targets.len(), 3);
    }

    #[test]
    fn pending_audio_changes_coalesce_bursts_into_one_wakeup() {
        let pending = PendingAudioChanges::default();
        assert!(pending.mark(AudioChangeEvent::VolumeOrMuteChanged));
        assert!(!pending.mark(AudioChangeEvent::VolumeOrMuteChanged));
        assert!(!pending.mark(AudioChangeEvent::DevicesChanged));

        assert_eq!(pending.take(), (true, true));
        assert_eq!(pending.take(), (false, false));
        assert!(pending.mark(AudioChangeEvent::VolumeOrMuteChanged));
        assert_eq!(pending.take(), (false, true));
    }
}
