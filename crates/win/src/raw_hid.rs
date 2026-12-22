//! QMK Raw HID (`Usage Page 0xFF60`, `Usage 0x61`) input backend.
//!
//! Reads 32-byte Raw HID reports directly from connected QMK keyboards through
//! [`hidapi`]'s safe `windows-native` backend. Because Raw HID bypasses the
//! Windows keyboard pipeline, fullscreen games, `DirectInput` exclusive mode,
//! UIPI elevation mismatches, and anti-cheat keyboard hooks cannot interfere
//! with knob control.
//!
//! ## Event-driven hotplug (0% idle USB churn)
//!
//! Rather than polling `HidApi::refresh_devices()` on a timer (which walks the
//! entire Windows HID tree and queries every connected mouse, headset, and RGB
//! controller), [`crate::hid_hotplug::HidHotplugWatcher`] subscribes to
//! windowless `CM_Register_Notification` events for `GUID_DEVINTERFACE_HID`.
//! The supervisor thread sleeps indefinitely on a condition variable when idle
//! and only re-scans after a real USB HID arrival/removal (debounced) or a
//! reader disconnect.
//!
//! This module contains zero `unsafe` code; all `cfgmgr32` FFI lives in
//! [`crate::hid_hotplug`].
//!
//! Live status updates ([`RawHidStatus`]) report the exact set of currently
//! open interfaces and any non-fatal open errors so both the GUI and CLI
//! reflect reality instead of stale device lists.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use hidapi::{DeviceInfo, HidApi, HidDevice};
use key_companion_core::error::{Error, Result};
use key_companion_core::hid_protocol::{
    RAW_HID_USAGE, RAW_HID_USAGE_PAGE, REPORT_SIZE, decode_report,
};
use key_companion_core::input::{InputHandle, InputSource};
use key_companion_core::model::{HidDeviceId, HidDeviceInfo, KnobEvent};

use crate::hid_hotplug::HidHotplugWatcher;

/// Read timeout for each per-device HID reader thread.
///
/// Inside `hidapi`'s Windows backend this blocks in `WaitForSingleObject` on
/// an existing overlapped `ReadFile` IRP (zero USB traffic while waiting),
/// keeping idle CPU at ~0% while letting shutdown finish in <= 250 ms.
const READ_TIMEOUT_MS: i32 = 250;

/// Debounce window that coalesces multi-interface USB enumeration bursts
/// (a single QMK keyboard exposes 4–6 HID interfaces within a few milliseconds)
/// into one `HidApi::refresh_devices()` scan.
const HOTPLUG_DEBOUNCE: Duration = Duration::from_millis(150);

/// Conservative fallback poll interval used *only* if `CM_Register_Notification`
/// fails to initialize. Unused during normal operation.
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// One raw 32-byte packet observed on a QMK Raw HID interface, used by
/// diagnostic tooling (`key-companion monitor-hid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHidPacket {
    /// USB vendor/product identifier of the device that sent the report.
    pub device: HidDeviceId,
    /// Product string reported by the device (may be empty).
    pub product: String,
    /// Raw report bytes read from the HID interface.
    pub bytes: Vec<u8>,
    /// Decoded Key Companion knob event, or `None` for non-KC traffic (e.g. VIA).
    pub event: Option<KnobEvent>,
}

/// One QMK Raw HID interface that is currently open and actively being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHidOpenDevice {
    /// USB vendor/product identifier.
    pub id: HidDeviceId,
    /// Product string reported by the device (may be empty).
    pub product: String,
}

/// Live runtime status reported by [`RawHidSource`] whenever the set of open
/// Raw HID interfaces changes or an open error occurs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawHidStatus {
    /// Interfaces currently open and actively reading.
    pub open_devices: Vec<RawHidOpenDevice>,
    /// Non-fatal errors encountered during the most recent scan (for example,
    /// `open_path` failed because another process held an exclusive lock).
    pub errors: Vec<String>,
}

/// Callback invoked whenever [`RawHidSource`]'s open device list or errors change.
pub type RawHidStatusCallback = Arc<dyn Fn(RawHidStatus) + Send + Sync + 'static>;

/// [`InputSource`] that reads knob events from QMK Raw HID (`0xFF60:0x61`)
/// interfaces.
#[derive(Clone)]
pub struct RawHidSource {
    /// Optional VID:PID allow-list. When empty, every connected device exposing
    /// QMK Raw HID (`0xFF60:0x61`) is opened.
    selected_devices: Vec<HidDeviceId>,
    /// Optional listener notified on startup and every hotplug/disconnect change.
    on_status: Option<RawHidStatusCallback>,
}

impl fmt::Debug for RawHidSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawHidSource")
            .field("selected_devices", &self.selected_devices)
            .field("has_status_callback", &self.on_status.is_some())
            .finish()
    }
}

impl RawHidSource {
    /// Builds a Raw HID input source.
    ///
    /// Pass `AppConfig::selected_hid_devices`: when non-empty, only matching
    /// `(vendor_id, product_id)` devices are opened; when empty, every
    /// connected QMK Raw HID keyboard is opened automatically.
    #[must_use]
    pub fn new(selected_devices: Vec<HidDeviceId>) -> Self {
        Self {
            selected_devices,
            on_status: None,
        }
    }

    /// Attaches a status callback that receives live [`RawHidStatus`] snapshots
    /// on startup and whenever keyboards connect, disconnect, or fail to open.
    #[must_use]
    pub fn with_status_callback(mut self, callback: RawHidStatusCallback) -> Self {
        self.on_status = Some(callback);
        self
    }

    /// Starts the Raw HID supervisor and returns its typed [`RawHidHandle`] so
    /// callers can trigger manual rescans in addition to stopping it.
    pub fn start_raw_hid(self, events: Sender<KnobEvent>) -> Result<RawHidHandle> {
        spawn_supervisor(
            self.selected_devices,
            EventSink::Knobs(events),
            self.on_status,
        )
    }

    /// Returns the configured device filter.
    #[must_use]
    pub fn selected_devices(&self) -> &[HidDeviceId] {
        &self.selected_devices
    }
}

impl InputSource for RawHidSource {
    fn name(&self) -> &'static str {
        "raw-hid"
    }

    fn start(self: Box<Self>, events: Sender<KnobEvent>) -> Result<Box<dyn InputHandle>> {
        Ok(Box::new((*self).start_raw_hid(events)?))
    }
}

/// Starts a live Raw HID diagnostic monitor that emits every incoming report
/// (both decoded Key Companion events and raw bytes) on `packets` and reports
/// open/disconnected devices via `on_status`.
///
/// Intended for `key-companion monitor-hid` so QMK firmware can be verified
/// immediately after flashing.
pub fn start_raw_hid_monitor(
    selected_devices: Vec<HidDeviceId>,
    packets: Sender<RawHidPacket>,
    on_status: Option<RawHidStatusCallback>,
) -> Result<RawHidHandle> {
    spawn_supervisor(selected_devices, EventSink::Packets(packets), on_status)
}

/// Counts how many connected [`HidDeviceInfo`] entries expose QMK Raw HID and
/// match the user's `selected_devices` filter.
///
/// Pure and platform-independent helper for pre-activation readiness badges.
#[must_use]
pub fn matching_raw_hid_device_count(
    selected_devices: &[HidDeviceId],
    devices: &[HidDeviceInfo],
) -> usize {
    devices
        .iter()
        .filter(|device| device.has_raw_hid && device_matches_filter(selected_devices, device.id()))
        .count()
}

/// Returns whether a VID:PID passes the selection filter (an empty selection
/// matches every device).
#[must_use]
pub(crate) fn device_matches_filter(selected_devices: &[HidDeviceId], device: HidDeviceId) -> bool {
    selected_devices.is_empty() || selected_devices.contains(&device)
}

/// Returns whether a `hidapi` interface descriptor is a QMK Raw HID endpoint
/// matching the user's device filter.
fn is_matching_raw_hid_interface(selected_devices: &[HidDeviceId], info: &DeviceInfo) -> bool {
    if info.usage_page() != RAW_HID_USAGE_PAGE || info.usage() != RAW_HID_USAGE {
        return false;
    }
    let id = HidDeviceId {
        vendor_id: info.vendor_id(),
        product_id: info.product_id(),
    };
    device_matches_filter(selected_devices, id)
}

/// Handle to a running [`RawHidSource`] or diagnostic monitor.
///
/// Dropping the handle always signals the hotplug watcher, supervisor, and
/// reader threads to exit and joins them, so no background threads or HID
/// handles leak.
#[derive(Debug)]
pub struct RawHidHandle {
    signal: Arc<SupervisorSignal>,
    supervisor: Option<JoinHandle<()>>,
}

impl RawHidHandle {
    /// Triggers an immediate HID rescan (for example when the user clicks
    /// Refresh in the settings window).
    pub fn request_rescan(&self) {
        self.signal.request_rescan();
    }

    /// Signals the supervisor, hotplug watcher, and all reader threads to stop,
    /// then joins them.
    ///
    /// Idempotent: calling `stop` or dropping multiple times is a no-op after
    /// the first shutdown.
    pub fn shutdown(&mut self) {
        let Some(supervisor) = self.supervisor.take() else {
            return;
        };
        self.signal.stop();
        let _ = supervisor.join();
    }
}

impl InputHandle for RawHidHandle {
    fn stop(mut self: Box<Self>) -> Result<()> {
        self.shutdown();
        Ok(())
    }
}

impl Drop for RawHidHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Shared wakeup + shutdown primitive between the hotplug watcher, per-device
/// reader threads, handle, and supervisor thread.
///
/// Mirrors the shutdown flag into an [`AtomicBool`] so reader threads can check
/// [`Self::is_stopped`] lock-free on every read timeout while the supervisor
/// coordinates wakeups through the [`Mutex`] and [`Condvar`].
#[derive(Debug)]
struct SupervisorSignal {
    stopped: AtomicBool,
    state: Mutex<SignalState>,
    condvar: Condvar,
}

#[derive(Debug, Default)]
struct SignalState {
    stopped: bool,
    rescan_requested: bool,
}

/// Outcome of waiting for the next supervisor action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Rescan,
    Shutdown,
}

impl SupervisorSignal {
    fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            state: Mutex::new(SignalState::default()),
            condvar: Condvar::new(),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn request_rescan(&self) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.stopped {
                return;
            }
            guard.rescan_requested = true;
            self.condvar.notify_all();
        }
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut guard) = self.state.lock() {
            guard.stopped = true;
            self.condvar.notify_all();
        }
    }

    /// Parks the supervisor until a rescan is requested, shutdown is triggered,
    /// or `fallback_timeout` expires (when `Some`).
    ///
    /// When `fallback_timeout` is `None` (normal operation with the `cfgmgr32`
    /// `CM_Register_Notification` hotplug watcher active), the thread sleeps
    /// indefinitely with zero periodic wakeups.
    fn wait_for_rescan(&self, fallback_timeout: Option<Duration>) -> WaitOutcome {
        let Ok(mut guard) = self.state.lock() else {
            return WaitOutcome::Shutdown;
        };
        loop {
            if guard.stopped {
                return WaitOutcome::Shutdown;
            }
            if guard.rescan_requested {
                guard.rescan_requested = false;
                return WaitOutcome::Rescan;
            }
            match fallback_timeout {
                None => match self.condvar.wait(guard) {
                    Ok(next) => guard = next,
                    Err(_) => return WaitOutcome::Shutdown,
                },
                Some(timeout) => match self.condvar.wait_timeout(guard, timeout) {
                    Ok((next, result)) => {
                        guard = next;
                        if guard.stopped {
                            return WaitOutcome::Shutdown;
                        }
                        if guard.rescan_requested || result.timed_out() {
                            guard.rescan_requested = false;
                            return WaitOutcome::Rescan;
                        }
                    }
                    Err(_) => return WaitOutcome::Shutdown,
                },
            }
        }
    }

    /// Sleeps for `debounce` to coalesce rapid hotplug bursts, returning `true`
    /// if shutdown was requested during the wait.
    fn debounce_wait(&self, debounce: Duration) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return true;
        };
        if guard.stopped {
            return true;
        }
        let Ok((next, _)) = self
            .condvar
            .wait_timeout_while(guard, debounce, |state| !state.stopped)
        else {
            return true;
        };
        guard = next;
        // Any additional hotplug notifications that arrived during the debounce
        // window are satisfied by the scan we are about to perform.
        guard.rescan_requested = false;
        guard.stopped
    }
}

/// Destination for decoded events or raw diagnostic packets.
#[derive(Clone)]
enum EventSink {
    Knobs(Sender<KnobEvent>),
    Packets(Sender<RawHidPacket>),
}

/// A live per-interface reader thread tracked by the supervisor.
struct ReaderEntry {
    device: RawHidOpenDevice,
    alive: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Spawns the Raw HID supervisor thread and waits until `HidApi` initialization
/// and the initial device scan complete.
fn spawn_supervisor(
    selected_devices: Vec<HidDeviceId>,
    sink: EventSink,
    on_status: Option<RawHidStatusCallback>,
) -> Result<RawHidHandle> {
    let signal = Arc::new(SupervisorSignal::new());
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);

    let thread_signal = Arc::clone(&signal);
    let supervisor = thread::Builder::new()
        .name("key-companion-raw-hid".to_owned())
        .spawn(move || {
            supervisor_loop(
                &selected_devices,
                &sink,
                on_status.as_ref(),
                &thread_signal,
                &ready_tx,
            );
        })
        .map_err(|error| {
            Error::InputBackend(format!("failed to spawn the Raw HID thread: {error}"))
        })?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(RawHidHandle {
            signal,
            supervisor: Some(supervisor),
        }),
        Ok(Err(error)) => {
            let _ = supervisor.join();
            Err(error)
        }
        Err(_) => {
            let _ = supervisor.join();
            Err(Error::InputBackend(
                "the Raw HID thread exited before signalling readiness".to_owned(),
            ))
        }
    }
}

/// Owns the [`HidApi`] instance, windowless [`HidHotplugWatcher`],
/// and per-interface reader threads.
fn supervisor_loop(
    selected_devices: &[HidDeviceId],
    sink: &EventSink,
    on_status: Option<&RawHidStatusCallback>,
    signal: &Arc<SupervisorSignal>,
    ready: &SyncSender<Result<()>>,
) {
    let mut api = match HidApi::new() {
        Ok(api) => api,
        Err(error) => {
            let _ = ready.send(Err(Error::InputBackend(format!(
                "failed to initialize the HID API: {error}"
            ))));
            return;
        }
    };

    let hotplug_signal = Arc::clone(signal);
    let (watcher, watcher_warning) = match HidHotplugWatcher::register(Arc::new(move || {
        hotplug_signal.request_rescan();
    })) {
        Ok(watcher) => (Some(watcher), None),
        Err(error) => (
            None,
            Some(format!(
                "USB hotplug notifications unavailable ({error}); using fallback polling"
            )),
        ),
    };
    let fallback_interval = if watcher.is_some() {
        None
    } else {
        Some(FALLBACK_POLL_INTERVAL)
    };

    let mut readers: HashMap<CString, ReaderEntry> = HashMap::new();
    let mut errors = attach_matching_devices(&api, selected_devices, sink, signal, &mut readers);
    if let Some(warning) = watcher_warning {
        errors.push(warning);
    }

    let mut last_status = snapshot_status(&readers, errors);
    if let Some(callback) = on_status {
        callback(last_status.clone());
    }

    if ready.send(Ok(())).is_err() {
        signal.stop();
        drop(watcher);
        join_all_readers(&mut readers);
        return;
    }

    while signal.wait_for_rescan(fallback_interval) == WaitOutcome::Rescan {
        if signal.debounce_wait(HOTPLUG_DEBOUNCE) {
            break;
        }

        reap_exited_readers(&mut readers);
        let errors = match api.refresh_devices() {
            Ok(()) => attach_matching_devices(&api, selected_devices, sink, signal, &mut readers),
            Err(error) => vec![format!("failed to refresh HID devices: {error}")],
        };

        let status = snapshot_status(&readers, errors);
        if status != last_status {
            if let Some(callback) = on_status {
                callback(status.clone());
            }
            last_status = status;
        }
    }

    drop(watcher);
    join_all_readers(&mut readers);
}

/// Opens any newly-seen matching `0xFF60:0x61` interface and starts a reader
/// thread for it, returning any non-fatal `open_path` or thread-spawn errors.
fn attach_matching_devices(
    api: &HidApi,
    selected_devices: &[HidDeviceId],
    sink: &EventSink,
    signal: &Arc<SupervisorSignal>,
    readers: &mut HashMap<CString, ReaderEntry>,
) -> Vec<String> {
    let mut seen_paths = HashSet::new();
    let mut errors = Vec::new();

    for info in api.device_list() {
        if !is_matching_raw_hid_interface(selected_devices, info) {
            continue;
        }
        let path = info.path().to_owned();
        if !seen_paths.insert(path.clone()) || readers.contains_key(&path) {
            continue;
        }

        let device_id = HidDeviceId {
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
        };
        let product = info.product_string().unwrap_or_default().trim().to_owned();

        let device = match api.open_path(&path) {
            Ok(device) => device,
            Err(error) => {
                let label = if product.is_empty() {
                    device_id.to_string()
                } else {
                    format!("{product} ({device_id})")
                };
                errors.push(format!(
                    "could not open QMK Raw HID interface on {label}: {error}"
                ));
                continue;
            }
        };

        let open_info = RawHidOpenDevice {
            id: device_id,
            product: product.clone(),
        };
        let alive = Arc::new(AtomicBool::new(true));
        let reader_alive = Arc::clone(&alive);
        let reader_signal = Arc::clone(signal);
        let reader_sink = sink.clone();

        match thread::Builder::new()
            .name(format!("key-companion-hid-{device_id}"))
            .spawn(move || {
                let exit = reader_loop(&device, device_id, &product, &reader_sink, &reader_signal);
                reader_alive.store(false, Ordering::Release);
                apply_reader_exit(exit, &reader_signal);
            }) {
            Ok(handle) => {
                readers.insert(
                    path,
                    ReaderEntry {
                        device: open_info,
                        alive,
                        handle,
                    },
                );
            }
            Err(error) => {
                errors.push(format!(
                    "could not spawn Raw HID reader thread for {}: {error}",
                    open_info.id
                ));
            }
        }
    }

    errors
}

/// Builds a deterministic [`RawHidStatus`] snapshot from currently active readers.
fn snapshot_status(readers: &HashMap<CString, ReaderEntry>, errors: Vec<String>) -> RawHidStatus {
    let mut open_devices: Vec<RawHidOpenDevice> = readers
        .values()
        .filter(|entry| entry.alive.load(Ordering::Acquire))
        .map(|entry| entry.device.clone())
        .collect();
    open_devices.sort_by_cached_key(|device| {
        (
            device.product.to_lowercase(),
            device.id.vendor_id,
            device.id.product_id,
        )
    });
    RawHidStatus {
        open_devices,
        errors,
    }
}

/// Why a per-device reader thread exited its read loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReaderExit {
    /// Shutdown was signalled through [`SupervisorSignal`].
    Stopped,
    /// The HID read failed (device unplugged, suspended, or invalidated).
    DeviceDisconnected,
    /// The downstream event receiver was dropped.
    SinkClosed,
}

/// Applies the supervisor action corresponding to a reader's exit reason.
fn apply_reader_exit(exit: ReaderExit, signal: &SupervisorSignal) {
    match exit {
        ReaderExit::DeviceDisconnected => {
            // Wake the supervisor promptly so the disconnected interface is
            // reaped and status updates even if Windows delays hotplug events.
            signal.request_rescan();
        }
        ReaderExit::SinkClosed => {
            // The event receiver is gone; shut down the supervisor cleanly
            // instead of reopening the same interface in a loop.
            signal.stop();
        }
        ReaderExit::Stopped => {}
    }
}

/// Blocking read loop for one open QMK Raw HID interface.
fn reader_loop(
    device: &HidDevice,
    device_id: HidDeviceId,
    product: &str,
    sink: &EventSink,
    signal: &SupervisorSignal,
) -> ReaderExit {
    let mut buffer = [0_u8; REPORT_SIZE + 1];
    while !signal.is_stopped() {
        match device.read_timeout(&mut buffer, READ_TIMEOUT_MS) {
            Ok(0) => {}
            Ok(length) => {
                let report = &buffer[..length];
                let decoded = decode_report(report);
                match sink {
                    EventSink::Knobs(sender) => {
                        if let Some(event) = decoded
                            && sender.send(event).is_err()
                        {
                            return ReaderExit::SinkClosed;
                        }
                    }
                    EventSink::Packets(sender) => {
                        let packet = RawHidPacket {
                            device: device_id,
                            product: product.to_owned(),
                            bytes: report.to_vec(),
                            event: decoded,
                        };
                        if sender.send(packet).is_err() {
                            return ReaderExit::SinkClosed;
                        }
                    }
                }
            }
            Err(_) => {
                // Device was unplugged, suspended, or invalidated; exit so the
                // supervisor can reap and re-open it when it comes back.
                return ReaderExit::DeviceDisconnected;
            }
        }
    }
    ReaderExit::Stopped
}

/// Removes and joins any reader thread whose device disconnected.
fn reap_exited_readers(readers: &mut HashMap<CString, ReaderEntry>) {
    let finished: Vec<CString> = readers
        .iter()
        .filter(|(_, entry)| !entry.alive.load(Ordering::Acquire))
        .map(|(path, _)| path.clone())
        .collect();

    for path in finished {
        if let Some(entry) = readers.remove(&path) {
            let _ = entry.handle.join();
        }
    }
}

/// Joins every active reader thread during shutdown.
fn join_all_readers(readers: &mut HashMap<CString, ReaderEntry>) {
    for (_, entry) in readers.drain() {
        let _ = entry.handle.join();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::time::Duration;

    use key_companion_core::model::{HidDeviceId, HidDeviceInfo};

    use super::{
        ReaderExit, SupervisorSignal, WaitOutcome, apply_reader_exit, device_matches_filter,
        matching_raw_hid_device_count,
    };

    fn hid_info(vendor_id: u16, product_id: u16, has_raw_hid: bool) -> HidDeviceInfo {
        HidDeviceInfo {
            vendor_id,
            product_id,
            manufacturer: "Keychron".to_owned(),
            product: "Board".to_owned(),
            has_raw_hid,
            interface_count: 3,
        }
    }

    #[test]
    fn empty_selection_matches_every_device() {
        let q11 = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x01E0,
        };
        assert!(device_matches_filter(&[], q11));
    }

    #[test]
    fn non_empty_selection_only_matches_listed_devices() {
        let q11 = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x01E0,
        };
        let q0 = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x0131,
        };
        let other = HidDeviceId {
            vendor_id: 0x1234,
            product_id: 0x5678,
        };

        let selected = [q11, q0];
        assert!(device_matches_filter(&selected, q11));
        assert!(device_matches_filter(&selected, q0));
        assert!(!device_matches_filter(&selected, other));
    }

    #[test]
    fn matching_raw_hid_device_count_respects_raw_hid_flag_and_selection() {
        let q11 = hid_info(0x3434, 0x01E0, true);
        let q0 = hid_info(0x3434, 0x0131, true);
        let mouse = hid_info(0x046D, 0xC547, false);
        let devices = [q11.clone(), q0.clone(), mouse.clone()];

        assert_eq!(matching_raw_hid_device_count(&[], &devices), 2);
        assert_eq!(
            matching_raw_hid_device_count(&[q11.id(), mouse.id()], &devices),
            1
        );

        let unplugged = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x9999,
        };
        assert_eq!(matching_raw_hid_device_count(&[unplugged], &devices), 0);
    }

    #[test]
    fn supervisor_signal_coalesces_rescans_and_stops_cleanly() {
        let signal = SupervisorSignal::new();
        signal.request_rescan();
        signal.request_rescan();
        assert_eq!(signal.wait_for_rescan(None), WaitOutcome::Rescan);

        signal.stop();
        assert!(signal.is_stopped());
        assert_eq!(
            signal.wait_for_rescan(Some(Duration::from_secs(10))),
            WaitOutcome::Shutdown
        );
        assert!(signal.debounce_wait(Duration::from_secs(10)));
    }

    #[test]
    fn reader_exit_requests_rescan_on_disconnect_and_stops_on_closed_sink() {
        let disconnect_signal = SupervisorSignal::new();
        apply_reader_exit(ReaderExit::DeviceDisconnected, &disconnect_signal);
        assert!(!disconnect_signal.is_stopped());
        assert_eq!(disconnect_signal.wait_for_rescan(None), WaitOutcome::Rescan);

        let closed_signal = SupervisorSignal::new();
        apply_reader_exit(ReaderExit::SinkClosed, &closed_signal);
        assert!(closed_signal.is_stopped());
        assert_eq!(closed_signal.wait_for_rescan(None), WaitOutcome::Shutdown);
    }
}
