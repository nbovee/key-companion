//! QMK Raw HID (`Usage Page 0xFF60`, `Usage 0x61`) input backend.
//!
//! Reads 32-byte Raw HID reports directly from connected QMK keyboards through
//! [`hidapi`]'s safe `windows-native` backend (zero `unsafe` code). Because
//! Raw HID bypasses the Windows keyboard pipeline, fullscreen games, `DirectInput`
//! exclusive mode, UIPI elevation mismatches, and anti-cheat keyboard hooks
//! cannot interfere with knob control.
//!
//! A lightweight supervisor thread tracks matching `0xFF60:0x61` HID interfaces
//! across multiple keyboards (for example, both a Keychron Q11 and a Keychron
//! Q0 Plus) and spawns one blocking reader thread per open interface. If a
//! keyboard is unplugged and replugged—or Windows wakes from sleep—the
//! supervisor picks the interface back up automatically.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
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

/// Read timeout for each per-device HID reader thread.
///
/// Short enough that shutdown and hotplug teardown feel instantaneous, long
/// enough that idle readers consume ~0% CPU.
const READ_TIMEOUT_MS: i32 = 200;

/// Interval between hotplug re-scans while the supervisor is idle.
const RESCAN_INTERVAL: Duration = Duration::from_secs(2);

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

/// [`InputSource`] that reads knob events from QMK Raw HID (`0xFF60:0x61`)
/// interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHidSource {
    /// Optional VID:PID allow-list. When empty, every connected device exposing
    /// QMK Raw HID (`0xFF60:0x61`) is opened.
    selected_devices: Vec<HidDeviceId>,
}

impl RawHidSource {
    /// Builds a Raw HID input source.
    ///
    /// Pass `AppConfig::selected_hid_devices`: when non-empty, only matching
    /// `(vendor_id, product_id)` devices are opened; when empty, every
    /// connected QMK Raw HID keyboard is opened automatically.
    #[must_use]
    pub fn new(selected_devices: Vec<HidDeviceId>) -> Self {
        Self { selected_devices }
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
        let handle = spawn_supervisor(self.selected_devices, EventSink::Knobs(events))?;
        Ok(Box::new(handle))
    }
}

/// Starts a live Raw HID diagnostic monitor that emits every incoming report
/// (both decoded Key Companion events and raw bytes) on `packets`.
///
/// Intended for `key-companion monitor-hid` so QMK firmware can be verified
/// immediately after flashing.
pub fn start_raw_hid_monitor(
    selected_devices: Vec<HidDeviceId>,
    packets: Sender<RawHidPacket>,
) -> Result<RawHidHandle> {
    spawn_supervisor(selected_devices, EventSink::Packets(packets))
}

/// Counts how many connected [`HidDeviceInfo`] entries expose QMK Raw HID and
/// match the user's `selected_devices` filter.
///
/// Pure and platform-independent so the GUI can display live Raw HID status
/// without re-initializing `HidApi` on the UI thread.
#[must_use]
pub fn matching_raw_hid_device_count(
    selected_devices: &[HidDeviceId],
    devices: &[HidDeviceInfo],
) -> usize {
    devices
        .iter()
        .filter(|device| {
            device.has_raw_hid && device_matches_filter(selected_devices, &device.id())
        })
        .count()
}

/// Returns whether a VID:PID passes the selection filter (an empty selection
/// matches every device).
#[must_use]
pub(crate) fn device_matches_filter(
    selected_devices: &[HidDeviceId],
    device: &HidDeviceId,
) -> bool {
    selected_devices.is_empty() || selected_devices.contains(device)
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
    device_matches_filter(selected_devices, &id)
}

/// Handle to a running [`RawHidSource`] or diagnostic monitor.
///
/// Dropping the handle always signals the supervisor and reader threads to exit
/// and joins them, so no background threads or HID handles leak.
#[derive(Debug)]
pub struct RawHidHandle {
    shutdown: Arc<ShutdownSignal>,
    supervisor: Option<JoinHandle<()>>,
}

impl RawHidHandle {
    /// Signals the supervisor and all reader threads to stop, then joins them.
    ///
    /// Idempotent: calling `stop` or dropping multiple times is a no-op after
    /// the first shutdown.
    pub fn shutdown(&mut self) {
        let Some(supervisor) = self.supervisor.take() else {
            return;
        };
        self.shutdown.trigger();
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

/// Shared shutdown flag paired with a condition variable so the supervisor
/// wakes immediately instead of waiting out [`RESCAN_INTERVAL`].
#[derive(Debug)]
struct ShutdownSignal {
    stopped: AtomicBool,
    lock: Mutex<bool>,
    condvar: Condvar,
}

impl ShutdownSignal {
    fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            lock: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn trigger(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut guard) = self.lock.lock() {
            *guard = true;
            self.condvar.notify_all();
        }
    }

    /// Sleeps up to `duration`, waking immediately if [`trigger`] is called.
    /// Returns `true` if shutdown was triggered.
    fn wait_timeout(&self, duration: Duration) -> bool {
        let Ok(guard) = self.lock.lock() else {
            return true;
        };
        if *guard {
            return true;
        }
        let Ok((guard, _)) = self.condvar.wait_timeout(guard, duration) else {
            return true;
        };
        *guard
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
    alive: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Spawns the Raw HID supervisor thread and waits until `HidApi` initialization
/// and the initial device scan complete.
fn spawn_supervisor(selected_devices: Vec<HidDeviceId>, sink: EventSink) -> Result<RawHidHandle> {
    let shutdown = Arc::new(ShutdownSignal::new());
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);

    let thread_shutdown = Arc::clone(&shutdown);
    let supervisor = thread::Builder::new()
        .name("key-companion-raw-hid".to_owned())
        .spawn(move || {
            supervisor_loop(&selected_devices, &sink, &thread_shutdown, &ready_tx);
        })
        .map_err(|error| {
            Error::InputBackend(format!("failed to spawn the Raw HID thread: {error}"))
        })?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(RawHidHandle {
            shutdown,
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

/// Owns the [`HidApi`] instance, tracks open `0xFF60:0x61` interfaces, and
/// re-scans periodically for hotplugged or sleep-woken keyboards.
fn supervisor_loop(
    selected_devices: &[HidDeviceId],
    sink: &EventSink,
    shutdown: &Arc<ShutdownSignal>,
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

    let mut readers: HashMap<CString, ReaderEntry> = HashMap::new();
    attach_matching_devices(&api, selected_devices, sink, shutdown, &mut readers);

    if ready.send(Ok(())).is_err() {
        shutdown.trigger();
        join_all_readers(&mut readers);
        return;
    }

    while !shutdown.wait_timeout(RESCAN_INTERVAL) {
        reap_exited_readers(&mut readers);
        if api.refresh_devices().is_ok() {
            attach_matching_devices(&api, selected_devices, sink, shutdown, &mut readers);
        }
    }

    join_all_readers(&mut readers);
}

/// Opens any newly-seen matching `0xFF60:0x61` interface and starts a reader
/// thread for it.
fn attach_matching_devices(
    api: &HidApi,
    selected_devices: &[HidDeviceId],
    sink: &EventSink,
    shutdown: &Arc<ShutdownSignal>,
    readers: &mut HashMap<CString, ReaderEntry>,
) {
    let mut seen_paths = HashSet::new();
    for info in api.device_list() {
        if !is_matching_raw_hid_interface(selected_devices, info) {
            continue;
        }
        let path = info.path().to_owned();
        if !seen_paths.insert(path.clone()) || readers.contains_key(&path) {
            continue;
        }

        let Ok(device) = api.open_path(&path) else {
            continue;
        };

        let device_id = HidDeviceId {
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
        };
        let product = info.product_string().unwrap_or_default().trim().to_owned();

        let alive = Arc::new(AtomicBool::new(true));
        let reader_alive = Arc::clone(&alive);
        let reader_shutdown = Arc::clone(shutdown);
        let reader_sink = sink.clone();

        if let Ok(handle) = thread::Builder::new()
            .name(format!("key-companion-hid-{device_id}"))
            .spawn(move || {
                reader_loop(
                    &device,
                    &device_id,
                    &product,
                    &reader_sink,
                    &reader_shutdown,
                );
                reader_alive.store(false, Ordering::Release);
            })
        {
            readers.insert(path, ReaderEntry { alive, handle });
        }
    }
}

/// Blocking read loop for one open QMK Raw HID interface.
fn reader_loop(
    device: &HidDevice,
    device_id: &HidDeviceId,
    product: &str,
    sink: &EventSink,
    shutdown: &ShutdownSignal,
) {
    let mut buffer = [0_u8; REPORT_SIZE + 1];
    while !shutdown.is_stopped() {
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
                            break;
                        }
                    }
                    EventSink::Packets(sender) => {
                        let packet = RawHidPacket {
                            device: device_id.clone(),
                            product: product.to_owned(),
                            bytes: report.to_vec(),
                            event: decoded,
                        };
                        if sender.send(packet).is_err() {
                            break;
                        }
                    }
                }
            }
            Err(_) => {
                // Device was unplugged, suspended, or invalidated; exit so the
                // supervisor can reap and re-open it when it comes back.
                break;
            }
        }
    }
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

    use key_companion_core::model::{HidDeviceId, HidDeviceInfo};

    use super::{device_matches_filter, matching_raw_hid_device_count};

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
        assert!(device_matches_filter(&[], &q11));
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

        let selected = [q11.clone(), q0.clone()];
        assert!(device_matches_filter(&selected, &q11));
        assert!(device_matches_filter(&selected, &q0));
        assert!(!device_matches_filter(&selected, &other));
    }

    #[test]
    fn matching_raw_hid_device_count_respects_raw_hid_flag_and_selection() {
        let q11 = hid_info(0x3434, 0x01E0, true);
        let q0 = hid_info(0x3434, 0x0131, true);
        let mouse = hid_info(0x046D, 0xC547, false);
        let devices = [q11.clone(), q0.clone(), mouse.clone()];

        // Empty selection counts every QMK Raw HID device.
        assert_eq!(matching_raw_hid_device_count(&[], &devices), 2);

        // Selecting one Raw HID board and one non-Raw-HID mouse counts only the board.
        assert_eq!(
            matching_raw_hid_device_count(&[q11.id(), mouse.id()], &devices),
            1
        );

        // Selecting a disconnected device counts zero.
        let unplugged = HidDeviceId {
            vendor_id: 0x3434,
            product_id: 0x9999,
        };
        assert_eq!(matching_raw_hid_device_count(&[unplugged], &devices), 0);
    }
}
