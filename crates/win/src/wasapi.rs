//! Windows Core Audio (`WASAPI`) implementation of [`AudioBackend`].
//!
//! This module owns every raw `unsafe` COM call in the workspace. The public
//! surface ([`WasapiBackend`]) is ordinary safe Rust; all pointer juggling,
//! `HRESULT` inspection, and ownership transfer lives in the private [`ffi`]
//! module, whose few functions carry explicit `// SAFETY:` contracts.
//!
//! Two RAII guards make the FFI safe to use from safe Rust:
//!
//! - `ComGuard` initializes COM with `CoInitializeEx` and balances it with
//!   `CoUninitialize` only when this process actually owns a COM reference. It
//!   is `!Send`/`!Sync`, so a backend can never be used or dropped on a
//!   different thread than the one that initialized COM.
//! - `CoTaskMemPwstr` owns a `PWSTR` returned by `IMMDevice::GetId` and frees it
//!   with `CoTaskMemFree` on drop, including on every early-return path.
//!
//! Device friendly names are read through `IPropertyStore` (read-only
//! `STGM_READ` access). The returned `PROPVARIANT` is dropped by its own safe
//! `Drop` implementation, which calls `PropVariantClear`; no raw union fields
//! are ever touched.

use key_companion_core::audio::AudioBackend;
use key_companion_core::error::{Error, Result};
use key_companion_core::model::{AudioDeviceInfo, DeviceId, EndpointTarget, Volume};

/// Notifications emitted by Windows Core Audio when endpoints or levels change
/// outside `key-companion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioChangeEvent {
    /// Another application (or Windows itself) changed volume or mute on a
    /// watched audio endpoint.
    VolumeOrMuteChanged,
    /// The set of active audio devices or a system default endpoint changed.
    DevicesChanged,
}

/// Event-driven watcher for external WASAPI volume/mute changes and device
/// hotplug or default-device switches.
///
/// Acquires its own COM apartment reference on the constructing thread and is
/// intentionally `!Send`/`!Sync`, so COM callbacks are always unregistered
/// before COM is uninitialized regardless of drop order relative to
/// [`WasapiBackend`]. Idle CPU usage is 0%.
pub struct AudioWatcher {
    inner: ffi::AudioWatcherInner,
}

impl std::fmt::Debug for AudioWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioWatcher").finish_non_exhaustive()
    }
}

impl AudioWatcher {
    /// Registers an `IMMNotificationClient` and invokes `on_change` whenever
    /// Windows reports a device or external volume/mute change.
    pub fn new(on_change: std::sync::Arc<dyn Fn(AudioChangeEvent) + Send + Sync>) -> Result<Self> {
        Ok(Self {
            inner: ffi::AudioWatcherInner::new(on_change)?,
        })
    }

    /// Subscribes to external volume/mute notifications for all currently
    /// active endpoints referenced by `targets`.
    ///
    /// Missing or unplugged targets are skipped silently so device removal
    /// never disrupts watching the remaining endpoints.
    pub fn watch_targets(&mut self, targets: &[EndpointTarget]) {
        self.inner.watch_targets(targets);
    }
}

/// `WASAPI`-backed [`AudioBackend`] for the active playback and recording endpoints.
///
/// Construct one with [`WasapiBackend::new`] on the thread that will use it.
/// Holds a reusable `IMMDeviceEnumerator` for the lifetime of the backend so
/// volume/mute calls avoid repeated `CoCreateInstance` round-trips. The type
/// is intentionally `!Send` and `!Sync`: COM must be uninitialized on the same
/// thread that initialized it.
#[derive(Debug)]
pub struct WasapiBackend {
    inner: ffi::BackendInner,
}

impl WasapiBackend {
    /// Initializes COM (multithreaded apartment) and returns a usable backend.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AudioBackend`] if COM cannot be initialized on the
    /// current thread or if the device enumerator cannot be created.
    pub fn new() -> Result<Self> {
        Ok(Self {
            inner: ffi::BackendInner::new()?,
        })
    }
}

impl AudioBackend for WasapiBackend {
    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        self.inner.list_devices()
    }

    fn get_volume(&self, target: &EndpointTarget) -> Result<Volume> {
        self.inner.get_volume(target)
    }

    fn set_volume(&self, target: &EndpointTarget, volume: Volume) -> Result<()> {
        self.inner.set_volume(target, volume)
    }

    fn get_mute(&self, target: &EndpointTarget) -> Result<bool> {
        self.inner.get_mute(target)
    }

    fn set_mute(&self, target: &EndpointTarget, muted: bool) -> Result<()> {
        self.inner.set_mute(target, muted)
    }

    fn resolve_id(&self, target: &EndpointTarget) -> Result<Option<DeviceId>> {
        self.inner.resolve_id(target)
    }
}

/// Chooses the friendly name for an endpoint, falling back to its stable id.
///
/// The property store may be unavailable, or may report a blank string, for
/// virtual or partially-installed endpoints; users still need something they
/// can copy into `config.toml`, so the device id is the fallback.
fn device_display_name(friendly_name: Option<&str>, device_id: &str) -> String {
    friendly_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| device_id.to_owned(), str::to_owned)
}

/// Resolves an [`EndpointTarget::ByName`] query against a device snapshot.
///
/// Matching is case-insensitive. An exact name match wins over a substring
/// match, and any ambiguity is reported instead of silently picking one device.
fn resolve_device_by_name<'a>(
    devices: &'a [AudioDeviceInfo],
    query: &str,
) -> Result<&'a AudioDeviceInfo> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(Error::DeviceNotFound(
            "device name query must not be empty".to_owned(),
        ));
    }

    let needle = trimmed.to_lowercase();
    let exact: Vec<&AudioDeviceInfo> = devices
        .iter()
        .filter(|device| device.name.trim().to_lowercase() == needle)
        .collect();

    match exact.as_slice() {
        [device] => return Ok(device),
        [] => {}
        many => {
            return Err(ambiguous_name_error(trimmed, many));
        }
    }

    let partial: Vec<&AudioDeviceInfo> = devices
        .iter()
        .filter(|device| device.name.to_lowercase().contains(&needle))
        .collect();

    match partial.as_slice() {
        [device] => Ok(device),
        [] => Err(Error::DeviceNotFound(format!(
            "no audio device matches `{trimmed}`"
        ))),
        many => Err(ambiguous_name_error(trimmed, many)),
    }
}

/// Builds the error shown when more than one endpoint matches a name query.
fn ambiguous_name_error(query: &str, matches: &[&AudioDeviceInfo]) -> Error {
    let names = matches
        .iter()
        .map(|device| format!("`{}`", device.name))
        .collect::<Vec<_>>()
        .join(", ");
    Error::AudioBackend(format!(
        "device name `{query}` is ambiguous ({} matches: {names}); \
         use `by_id` with one of the listed ids instead",
        matches.len()
    ))
}

/// `HRESULT` produced by `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` (`0x8007_0490`).
///
/// `WASAPI` returns this both when there is no default endpoint and when
/// `IMMDeviceEnumerator::GetDevice` cannot find an id.
const ENDPOINT_NOT_FOUND: windows::core::HRESULT =
    windows::core::HRESULT::from_win32(windows::Win32::Foundation::ERROR_NOT_FOUND.0);

/// Returns whether an API error means "this endpoint does not exist".
fn is_device_not_found(error: &windows::core::Error) -> bool {
    error.code() == ENDPOINT_NOT_FOUND
}

/// Wraps a `windows` crate error in the domain's backend error type.
fn backend_error(context: &str, error: &windows::core::Error) -> Error {
    Error::AudioBackend(format!("{context}: {error}"))
}

/// All raw `COM`/`Win32` interop for the `WASAPI` backend.
///
/// Every `unsafe` block documents why the call is sound, including the
/// ownership and lifetime expectations of the Windows API involved.
#[allow(unsafe_code)]
mod ffi {
    use std::collections::HashSet;
    use std::marker::PhantomData;
    use std::sync::Arc;

    use key_companion_core::error::{Error, Result};
    use key_companion_core::model::{
        AudioDeviceInfo, DeviceDirection, DeviceId, EndpointTarget, Volume,
    };
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::Media::Audio::Endpoints::{
        IAudioEndpointVolume, IAudioEndpointVolumeCallback,
    };
    use windows::Win32::Media::Audio::{
        DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator,
        IMMNotificationClient, MMDeviceEnumerator, eCapture, eCommunications, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, STGM_READ,
    };
    use windows::core::{GUID, PCWSTR, PWSTR};

    use super::{
        AudioChangeEvent, backend_error, device_display_name, is_device_not_found,
        resolve_device_by_name,
    };

    /// Stable event-context GUID passed on every `SetMasterVolumeLevelScalar`
    /// and `SetMute` call made by `key-companion`, so our
    /// `IAudioEndpointVolumeCallback` ignores self-originated writes and only
    /// reacts to external apps or Windows UI changes.
    static KEY_COMPANION_EVENT_CONTEXT: GUID =
        GUID::from_u128(0x9A6E_3C14_82B1_4E70_A1F2_5C8D_7B4E_1093);

    /// Keeps COM initialized for exactly as long as this guard lives.
    ///
    /// The `PhantomData<*mut ()>` makes the guard `!Send` and `!Sync` (raw
    /// pointers are neither), so `Drop` always runs on the initializing thread.
    #[derive(Debug)]
    pub(super) struct ComGuard {
        needs_uninit: bool,
        _not_send: PhantomData<*mut ()>,
    }

    impl ComGuard {
        /// Initializes the multithreaded apartment on the current thread.
        pub(super) fn new() -> Result<Self> {
            // SAFETY: `CoInitializeEx` is safe to call from any thread. `None` is the
            // documented value for the reserved parameter, and `COINIT_MULTITHREADED`
            // requests the apartment model this backend is written for. The returned
            // `HRESULT` is inspected before any apartment assumptions are made.
            let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

            if result.is_ok() {
                // `S_OK` and `S_FALSE` both mean this thread holds a COM reference that
                // must be released with `CoUninitialize`.
                Ok(Self {
                    needs_uninit: true,
                    _not_send: PhantomData,
                })
            } else if result == RPC_E_CHANGED_MODE {
                // COM is already initialized on this thread in another apartment (STA).
                // Reuse it, but never call `CoUninitialize` for a reference we don't own.
                Ok(Self {
                    needs_uninit: false,
                    _not_send: PhantomData,
                })
            } else {
                Err(Error::AudioBackend(format!(
                    "failed to initialize COM: {result}"
                )))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.needs_uninit {
                // SAFETY: `needs_uninit` is only set after a successful `CoInitializeEx`
                // on the thread that built this guard, and the `PhantomData<*mut ()>`
                // keeps the guard `!Send`, so `Drop` runs on that same thread. This
                // balances the one COM reference acquired in `new`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Owns a `PWSTR` allocated by `IMMDevice::GetId` and frees it on drop.
    #[derive(Debug)]
    struct CoTaskMemPwstr {
        ptr: PWSTR,
    }

    impl CoTaskMemPwstr {
        /// Takes ownership of a `PWSTR` returned by `IMMDevice::GetId`.
        fn new(ptr: PWSTR) -> Self {
            Self { ptr }
        }

        /// Copies the owned UTF-16 string into a Rust `String`, lossily.
        fn to_utf8_lossy(&self) -> String {
            if self.ptr.is_null() {
                return String::new();
            }
            // SAFETY: `GetId` returns a pointer to a NUL-terminated UTF-16 string
            // allocated with `CoTaskMemAlloc`. This guard owns the allocation and is
            // alive for the whole call, so the slice produced by `as_wide` (which scans
            // to the terminator) stays valid for the duration of `from_utf16_lossy`.
            let wide = unsafe { self.ptr.as_wide() };
            String::from_utf16_lossy(wide)
        }
    }

    impl Drop for CoTaskMemPwstr {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: the pointer came from `IMMDevice::GetId`, whose documentation
                // requires the caller to free it with `CoTaskMemFree`. This guard is the
                // unique owner (it is neither `Clone` nor `Copy`), so the allocation is
                // freed exactly once.
                unsafe { CoTaskMemFree(Some(self.ptr.0 as *const core::ffi::c_void)) };
            }
        }
    }

    /// Creates the process-wide device enumerator COM object.
    fn create_enumerator() -> Result<IMMDeviceEnumerator> {
        // SAFETY: `MMDeviceEnumerator` is the documented in-process COM class for endpoint
        // enumeration. `CoCreateInstance` takes a valid class id pointer, a `None` outer
        // unknown (allowed for this class), and returns an `AddRef`-ed interface or an error;
        // the returned `IMMDeviceEnumerator` owns that reference.
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|error| backend_error("failed to create the audio device enumerator", &error))
    }

    /// Returns the id of the current default endpoint for a role, or `None` if
    /// there is none.
    fn default_device_id(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        role: ERole,
    ) -> Result<Option<String>> {
        // SAFETY: `enumerator` is a live interface; `GetDefaultAudioEndpoint` returns an
        // owned `IMMDevice` for the requested data flow and role (`eConsole` or
        // `eCommunications`), or a failure `HRESULT` that is mapped to `None`/an error below.
        match unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) } {
            Ok(device) => Ok(Some(device_id(&device)?)),
            Err(error) if is_device_not_found(&error) => Ok(None),
            Err(error) => Err(backend_error(
                "failed to read the default audio endpoint",
                &error,
            )),
        }
    }

    /// Reads a device's stable endpoint id into a Rust string.
    fn device_id(device: &IMMDevice) -> Result<String> {
        // SAFETY: `device` is a live `IMMDevice`; `GetId` returns a `CoTaskMem`-allocated
        // NUL-terminated string (or an error). `CoTaskMemPwstr` takes ownership immediately,
        // so the allocation is freed even if the later emptiness check fails.
        let raw = unsafe { device.GetId() }
            .map_err(|error| backend_error("failed to read an audio device id", &error))?;
        let id = CoTaskMemPwstr::new(raw).to_utf8_lossy();
        if id.is_empty() {
            return Err(Error::AudioBackend(
                "an audio endpoint reported an empty id".to_owned(),
            ));
        }
        Ok(id)
    }

    /// Reads `PKEY_Device_FriendlyName` with read-only access.
    fn friendly_name(device: &IMMDevice) -> Option<String> {
        // SAFETY: `device` is a live `IMMDevice`; `OpenPropertyStore` returns an owned
        // `IPropertyStore` or an error. `STGM_READ` requests read-only access, so this can
        // never mutate the user's audio configuration.
        let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
        // SAFETY: `store` is a live read-only `IPropertyStore`; `GetValue` returns an owned
        // `PROPVARIANT` for the documented key. `PROPVARIANT`'s own `Drop` calls
        // `PropVariantClear`, so the value is released without any raw union access here.
        let value = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
        Some(value.to_string())
    }

    /// Collects the active endpoints of one direction.
    fn collect_direction(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        direction: DeviceDirection,
    ) -> Result<Vec<AudioDeviceInfo>> {
        let default_id = default_device_id(enumerator, flow, eConsole)?;
        let communications_id = default_device_id(enumerator, flow, eCommunications)?;

        // SAFETY: `enumerator` is a live interface; `EnumAudioEndpoints` returns an owned
        // collection of active endpoints for the requested data flow.
        let collection = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
            .map_err(|error| backend_error("failed to enumerate audio endpoints", &error))?;

        // SAFETY: `collection` is a live collection owned by this scope.
        let count = unsafe { collection.GetCount() }
            .map_err(|error| backend_error("failed to count audio endpoints", &error))?;

        let mut devices = Vec::with_capacity(count as usize);
        for index in 0..count {
            // SAFETY: `index` is strictly less than the count returned by `GetCount`, and
            // `collection` is live, so `Item` returns a valid owned `IMMDevice`.
            let device = unsafe { collection.Item(index) }
                .map_err(|error| backend_error("failed to read an audio endpoint", &error))?;

            let id = device_id(&device)?;
            let name = device_display_name(friendly_name(&device).as_deref(), &id);
            let id = DeviceId::new(id)?;
            let is_default = default_id.as_deref() == Some(id.as_str());
            let is_default_communications = communications_id.as_deref() == Some(id.as_str());

            devices.push(AudioDeviceInfo {
                id,
                name,
                direction,
                is_default,
                is_default_communications,
            });
        }

        Ok(devices)
    }

    /// Owns the reusable `IMMDeviceEnumerator` and the thread's COM apartment guard.
    ///
    /// Field order is load-bearing: `enumerator` must drop (calling COM
    /// `Release`) *before* `_com` calls `CoUninitialize`.
    #[derive(Debug)]
    pub(super) struct BackendInner {
        enumerator: IMMDeviceEnumerator,
        _com: ComGuard,
    }

    impl BackendInner {
        pub(super) fn new() -> Result<Self> {
            let com = ComGuard::new()?;
            let enumerator = create_enumerator()?;
            Ok(Self {
                enumerator,
                _com: com,
            })
        }

        pub(super) fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
            list_devices(&self.enumerator)
        }

        pub(super) fn get_volume(&self, target: &EndpointTarget) -> Result<Volume> {
            get_volume(&self.enumerator, target)
        }

        pub(super) fn set_volume(&self, target: &EndpointTarget, volume: Volume) -> Result<()> {
            set_volume(&self.enumerator, target, volume)
        }

        pub(super) fn get_mute(&self, target: &EndpointTarget) -> Result<bool> {
            get_mute(&self.enumerator, target)
        }

        pub(super) fn set_mute(&self, target: &EndpointTarget, muted: bool) -> Result<()> {
            set_mute(&self.enumerator, target, muted)
        }

        pub(super) fn resolve_id(&self, target: &EndpointTarget) -> Result<Option<DeviceId>> {
            resolve_id(&self.enumerator, target)
        }
    }

    /// Enumerates every active playback and recording endpoint.
    fn list_devices(enumerator: &IMMDeviceEnumerator) -> Result<Vec<AudioDeviceInfo>> {
        let mut devices = collect_direction(enumerator, eRender, DeviceDirection::Render)?;
        devices.extend(collect_direction(
            enumerator,
            eCapture,
            DeviceDirection::Capture,
        )?);
        Ok(devices)
    }

    /// Opens the current default endpoint for one direction and role.
    fn default_endpoint(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        role: ERole,
    ) -> Result<IMMDevice> {
        // SAFETY: `enumerator` is live; `GetDefaultAudioEndpoint` returns an owned
        // `IMMDevice` or a failure `HRESULT`, which is translated into a domain error.
        unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) }.map_err(|error| {
            if is_device_not_found(&error) {
                Error::DeviceNotFound(
                    "no default audio endpoint is available for this direction".to_owned(),
                )
            } else {
                backend_error("failed to open the default audio endpoint", &error)
            }
        })
    }

    /// Opens a specific endpoint by its stable id.
    fn device_by_id(enumerator: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice> {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();

        // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives this call, and
        // `enumerator` is live. `GetDevice` returns an owned `IMMDevice` or a failure
        // `HRESULT`; the buffer is only borrowed for the duration of the call.
        unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }.map_err(|error| {
            if is_device_not_found(&error) {
                Error::DeviceNotFound(format!("no audio device has id `{id}`"))
            } else {
                backend_error("failed to open an audio device by id", &error)
            }
        })
    }

    /// Resolves any [`EndpointTarget`] to a concrete endpoint.
    fn resolve_device(
        enumerator: &IMMDeviceEnumerator,
        target: &EndpointTarget,
    ) -> Result<IMMDevice> {
        match target {
            EndpointTarget::DefaultRender => default_endpoint(enumerator, eRender, eConsole),
            EndpointTarget::DefaultCapture => default_endpoint(enumerator, eCapture, eConsole),
            EndpointTarget::DefaultCommunicationsRender => {
                default_endpoint(enumerator, eRender, eCommunications)
            }
            EndpointTarget::DefaultCommunicationsCapture => {
                default_endpoint(enumerator, eCapture, eCommunications)
            }
            EndpointTarget::ById { id } => device_by_id(enumerator, id.as_str()),
            EndpointTarget::ByName { name } => {
                let devices = list_devices(enumerator)?;
                let device = resolve_device_by_name(&devices, name)?;
                device_by_id(enumerator, device.id.as_str())
            }
        }
    }

    /// Resolves any [`EndpointTarget`] to its canonical endpoint id, or `None`
    /// when the target does not currently point to an active device.
    fn resolve_id(
        enumerator: &IMMDeviceEnumerator,
        target: &EndpointTarget,
    ) -> Result<Option<DeviceId>> {
        if let EndpointTarget::ById { id } = target {
            return Ok(Some(id.clone()));
        }
        match resolve_device(enumerator, target) {
            Ok(device) => Ok(Some(DeviceId::new(device_id(&device)?)?)),
            Err(Error::DeviceNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Activates `IAudioEndpointVolume` on the resolved endpoint.
    fn endpoint_volume(
        enumerator: &IMMDeviceEnumerator,
        target: &EndpointTarget,
    ) -> Result<IAudioEndpointVolume> {
        let device = resolve_device(enumerator, target)?;

        // SAFETY: `device` is a live `IMMDevice`; `Activate` returns an owned interface for
        // the requested `IAudioEndpointVolume` IID. No activation parameters are needed for
        // this interface, so `None` is the documented value.
        unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }.map_err(|error| {
            backend_error("failed to activate the endpoint volume interface", &error)
        })
    }

    /// Reads the master volume scalar in `[0.0, 1.0]`.
    fn get_volume(enumerator: &IMMDeviceEnumerator, target: &EndpointTarget) -> Result<Volume> {
        let endpoint = endpoint_volume(enumerator, target)?;
        // SAFETY: `endpoint` is a live `IAudioEndpointVolume`; the method returns a
        // documented scalar value and does not retain the interface.
        let scalar = unsafe { endpoint.GetMasterVolumeLevelScalar() }
            .map_err(|error| backend_error("failed to read the master volume", &error))?;
        Ok(Volume::clamped(scalar))
    }

    /// Writes the master volume scalar.
    fn set_volume(
        enumerator: &IMMDeviceEnumerator,
        target: &EndpointTarget,
        volume: Volume,
    ) -> Result<()> {
        let endpoint = endpoint_volume(enumerator, target)?;
        // SAFETY: `endpoint` is a live `IAudioEndpointVolume`; passing a pointer
        // to our static `KEY_COMPANION_EVENT_CONTEXT` GUID tags self-originated
        // changes so `IAudioEndpointVolumeCallback` ignores them, and `Volume`
        // guarantees the scalar is finite and within `[0.0, 1.0]`.
        unsafe {
            endpoint
                .SetMasterVolumeLevelScalar(volume.as_f32(), &raw const KEY_COMPANION_EVENT_CONTEXT)
        }
        .map_err(|error| backend_error("failed to set the master volume", &error))
    }

    /// Reads the endpoint's mute flag.
    fn get_mute(enumerator: &IMMDeviceEnumerator, target: &EndpointTarget) -> Result<bool> {
        let endpoint = endpoint_volume(enumerator, target)?;
        // SAFETY: `endpoint` is a live `IAudioEndpointVolume`; `GetMute` writes a `BOOL`
        // into the returned value and does not retain the interface.
        let muted = unsafe { endpoint.GetMute() }
            .map_err(|error| backend_error("failed to read the mute state", &error))?;
        Ok(muted.as_bool())
    }

    /// Writes the endpoint's mute flag.
    fn set_mute(
        enumerator: &IMMDeviceEnumerator,
        target: &EndpointTarget,
        muted: bool,
    ) -> Result<()> {
        let endpoint = endpoint_volume(enumerator, target)?;
        // SAFETY: `endpoint` is a live `IAudioEndpointVolume`; passing a pointer
        // to our static `KEY_COMPANION_EVENT_CONTEXT` GUID tags self-originated
        // changes so `IAudioEndpointVolumeCallback` ignores them.
        unsafe { endpoint.SetMute(muted, &raw const KEY_COMPANION_EVENT_CONTEXT) }
            .map_err(|error| backend_error("failed to set the mute state", &error))
    }

    #[allow(clippy::inline_always, clippy::ref_as_ptr)]
    mod callbacks {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::sync::Arc;

        use windows::Win32::Foundation::PROPERTYKEY;
        use windows::Win32::Media::Audio::Endpoints::{
            IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
        };
        use windows::Win32::Media::Audio::{
            AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMNotificationClient,
            IMMNotificationClient_Impl,
        };
        use windows::core::{PCWSTR, implement};

        use super::{AudioChangeEvent, KEY_COMPANION_EVENT_CONTEXT};

        /// Invokes a user callback inside `catch_unwind` so a panic can never
        /// unwind across a COM `extern "system"` boundary.
        fn invoke_callback(
            on_change: &Arc<dyn Fn(AudioChangeEvent) + Send + Sync>,
            event: AudioChangeEvent,
        ) {
            let _ = catch_unwind(AssertUnwindSafe(|| on_change(event)));
        }

        /// COM callback for device hotplug, state changes, and default-device switches.
        #[implement(IMMNotificationClient)]
        pub(super) struct DeviceNotificationClient {
            pub(super) on_change: Arc<dyn Fn(AudioChangeEvent) + Send + Sync>,
        }

        impl IMMNotificationClient_Impl for DeviceNotificationClient_Impl {
            fn OnDeviceStateChanged(
                &self,
                _pwstrdeviceid: &PCWSTR,
                _dwnewstate: DEVICE_STATE,
            ) -> windows::core::Result<()> {
                invoke_callback(&self.on_change, AudioChangeEvent::DevicesChanged);
                Ok(())
            }

            fn OnDeviceAdded(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
                invoke_callback(&self.on_change, AudioChangeEvent::DevicesChanged);
                Ok(())
            }

            fn OnDeviceRemoved(&self, _pwstrdeviceid: &PCWSTR) -> windows::core::Result<()> {
                invoke_callback(&self.on_change, AudioChangeEvent::DevicesChanged);
                Ok(())
            }

            fn OnDefaultDeviceChanged(
                &self,
                _flow: EDataFlow,
                _role: ERole,
                _pwstrdefaultdeviceid: &PCWSTR,
            ) -> windows::core::Result<()> {
                invoke_callback(&self.on_change, AudioChangeEvent::DevicesChanged);
                Ok(())
            }

            fn OnPropertyValueChanged(
                &self,
                _pwstrdeviceid: &PCWSTR,
                _key: &PROPERTYKEY,
            ) -> windows::core::Result<()> {
                Ok(())
            }
        }

        /// COM callback for external volume/mute changes on one audio endpoint.
        #[implement(IAudioEndpointVolumeCallback)]
        pub(super) struct VolumeNotificationClient {
            pub(super) on_change: Arc<dyn Fn(AudioChangeEvent) + Send + Sync>,
        }

        impl IAudioEndpointVolumeCallback_Impl for VolumeNotificationClient_Impl {
            fn OnNotify(
                &self,
                pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA,
            ) -> windows::core::Result<()> {
                if pnotify.is_null() {
                    return Ok(());
                }
                // SAFETY: Windows guarantees `pnotify` points to a valid
                // `AUDIO_VOLUME_NOTIFICATION_DATA` struct for the duration of
                // `OnNotify`. We only read the `guidEventContext` field.
                let context = unsafe { (*pnotify).guidEventContext };
                if context != KEY_COMPANION_EVENT_CONTEXT {
                    invoke_callback(&self.on_change, AudioChangeEvent::VolumeOrMuteChanged);
                }
                Ok(())
            }
        }
    }

    use callbacks::{DeviceNotificationClient, VolumeNotificationClient};

    /// Manages COM notification registrations and unregisters them cleanly on drop.
    ///
    /// Field order is load-bearing: `watched`, `device_client`, and `enumerator`
    /// are unregistered in `Drop` and released *before* `_com` calls
    /// `CoUninitialize`.
    pub(super) struct AudioWatcherInner {
        watched: Vec<(IAudioEndpointVolume, IAudioEndpointVolumeCallback)>,
        device_client: IMMNotificationClient,
        enumerator: IMMDeviceEnumerator,
        on_change: Arc<dyn Fn(AudioChangeEvent) + Send + Sync>,
        _com: ComGuard,
    }

    impl AudioWatcherInner {
        pub(super) fn new(on_change: Arc<dyn Fn(AudioChangeEvent) + Send + Sync>) -> Result<Self> {
            let com = ComGuard::new()?;
            let enumerator = create_enumerator()?;
            let device_client: IMMNotificationClient = DeviceNotificationClient {
                on_change: Arc::clone(&on_change),
            }
            .into();

            // SAFETY: `enumerator` and `device_client` are live COM interfaces;
            // the client stays registered until `Drop` calls
            // `UnregisterEndpointNotificationCallback`.
            unsafe { enumerator.RegisterEndpointNotificationCallback(&device_client) }.map_err(
                |error| backend_error("failed to register audio device notifications", &error),
            )?;

            Ok(Self {
                watched: Vec::new(),
                device_client,
                enumerator,
                on_change,
                _com: com,
            })
        }

        pub(super) fn watch_targets(&mut self, targets: &[EndpointTarget]) {
            self.clear_volume_callbacks();

            let mut seen_ids = HashSet::new();
            for target in targets {
                let Ok(device) = resolve_device(&self.enumerator, target) else {
                    continue;
                };
                let Ok(id) = device_id(&device) else {
                    continue;
                };
                if !seen_ids.insert(id) {
                    continue;
                }
                // SAFETY: `device` is a live `IMMDevice`; `Activate` returns an
                // owned `IAudioEndpointVolume` interface.
                let Ok(endpoint) =
                    (unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) })
                else {
                    continue;
                };
                let callback: IAudioEndpointVolumeCallback = VolumeNotificationClient {
                    on_change: Arc::clone(&self.on_change),
                }
                .into();
                // SAFETY: `endpoint` and `callback` are live COM interfaces;
                // both are stored together in `self.watched` and unregistered in
                // `clear_volume_callbacks` / `Drop`.
                if unsafe { endpoint.RegisterControlChangeNotify(&callback) }.is_ok() {
                    self.watched.push((endpoint, callback));
                }
            }
        }

        fn clear_volume_callbacks(&mut self) {
            for (endpoint, callback) in self.watched.drain(..) {
                // SAFETY: `callback` was registered on `endpoint` via
                // `RegisterControlChangeNotify` and both interfaces are live.
                let _ = unsafe { endpoint.UnregisterControlChangeNotify(&callback) };
            }
        }
    }

    impl Drop for AudioWatcherInner {
        fn drop(&mut self) {
            self.clear_volume_callbacks();
            // SAFETY: `device_client` was registered on `enumerator` in `new`
            // and both COM interfaces remain live until this `Drop` completes.
            let _ = unsafe {
                self.enumerator
                    .UnregisterEndpointNotificationCallback(&self.device_client)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use key_companion_core::audio::AudioBackend;
    use key_companion_core::model::{AudioDeviceInfo, DeviceDirection, DeviceId, EndpointTarget};

    use super::{WasapiBackend, device_display_name, is_device_not_found, resolve_device_by_name};

    fn device(
        id: &str,
        name: &str,
        direction: DeviceDirection,
        is_default: bool,
    ) -> AudioDeviceInfo {
        AudioDeviceInfo {
            id: DeviceId::new(id).unwrap(),
            name: name.to_owned(),
            direction,
            is_default,
            is_default_communications: false,
        }
    }

    #[test]
    fn display_name_prefers_a_non_empty_friendly_name() {
        assert_eq!(
            device_display_name(Some("Speakers (Realtek)"), "id-1"),
            "Speakers (Realtek)"
        );
        assert_eq!(
            device_display_name(Some("  Microphone  "), "id-2"),
            "Microphone"
        );
    }

    #[test]
    fn display_name_falls_back_to_the_device_id() {
        assert_eq!(device_display_name(None, "id-3"), "id-3");
        assert_eq!(device_display_name(Some("   "), "id-4"), "id-4");
    }

    #[test]
    fn resolve_by_name_trims_and_rejects_empty_queries() {
        let devices = [device("a", "Speakers", DeviceDirection::Render, true)];
        assert!(matches!(
            resolve_device_by_name(&devices, "   "),
            Err(key_companion_core::Error::DeviceNotFound(_))
        ));
    }

    #[test]
    fn resolve_by_name_matches_exact_names_case_insensitively() {
        let devices = [
            device("a", "Speakers", DeviceDirection::Render, true),
            device("b", "Headphones", DeviceDirection::Render, false),
        ];
        let resolved = resolve_device_by_name(&devices, "  sPeAkErS ").unwrap();
        assert_eq!(resolved.id.as_str(), "a");
    }

    #[test]
    fn resolve_by_name_prefers_an_exact_match_over_a_substring_match() {
        let devices = [
            device("a", "Speakers (Realtek)", DeviceDirection::Render, true),
            device("b", "Speakers", DeviceDirection::Render, false),
        ];
        let resolved = resolve_device_by_name(&devices, "speakers").unwrap();
        assert_eq!(resolved.id.as_str(), "b");
    }

    #[test]
    fn resolve_by_name_reports_ambiguous_exact_matches() {
        let devices = [
            device("a", "Speakers", DeviceDirection::Render, true),
            device("b", "Speakers", DeviceDirection::Capture, false),
        ];
        let error = resolve_device_by_name(&devices, "Speakers").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("ambiguous"), "{message}");
        assert!(message.contains("by_id"), "{message}");
    }

    #[test]
    fn resolve_by_name_falls_back_to_a_unique_substring_match() {
        let devices = [
            device(
                "a",
                "Headphones (2- USB Audio)",
                DeviceDirection::Render,
                false,
            ),
            device(
                "b",
                "Microphone (USB Audio)",
                DeviceDirection::Capture,
                true,
            ),
        ];
        let resolved = resolve_device_by_name(&devices, "2- usb").unwrap();
        assert_eq!(resolved.id.as_str(), "a");
    }

    #[test]
    fn resolve_by_name_lists_ambiguous_substring_matches() {
        let devices = [
            device(
                "a",
                "Headphones (USB Audio)",
                DeviceDirection::Render,
                false,
            ),
            device(
                "b",
                "Microphone (USB Audio)",
                DeviceDirection::Capture,
                true,
            ),
        ];
        let error = resolve_device_by_name(&devices, "usb").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("2 matches"), "{message}");
        assert!(message.contains("Headphones"), "{message}");
        assert!(message.contains("Microphone"), "{message}");
    }

    #[test]
    fn resolve_by_name_returns_not_found_for_unknown_names() {
        let devices = [device("a", "Speakers", DeviceDirection::Render, true)];
        assert!(matches!(
            resolve_device_by_name(&devices, "webcam"),
            Err(key_companion_core::Error::DeviceNotFound(_))
        ));
    }

    #[test]
    fn not_found_hresult_is_recognised() {
        let not_found = windows::core::Error::from(super::ENDPOINT_NOT_FOUND);
        assert!(is_device_not_found(&not_found));

        let other = windows::core::Error::from(windows::Win32::Foundation::E_ACCESSDENIED);
        assert!(!is_device_not_found(&other));
    }

    /// Read-only smoke test, opt-in via `KEY_COMPANION_WASAPI_SMOKE=1`.
    ///
    /// This test never calls `set_volume` or `set_mute`; it exists so a developer
    /// on a real Windows machine can confirm COM initialization and endpoint
    /// enumeration work without touching the machine's audio state.
    #[test]
    fn lists_real_devices_read_only_when_opted_in() {
        if std::env::var_os("KEY_COMPANION_WASAPI_SMOKE").is_none() {
            return;
        }

        let backend = WasapiBackend::new().expect("COM initialization should succeed");
        let devices = backend
            .list_devices()
            .expect("listing audio devices should succeed");

        for device in &devices {
            println!(
                "{:?} default={} id={}",
                device.direction,
                device.is_default,
                device.id.as_str()
            );
        }

        if let Some(default_render) = devices
            .iter()
            .find(|d| d.direction == DeviceDirection::Render && d.is_default)
        {
            let volume = backend
                .get_volume(&EndpointTarget::DefaultRender)
                .expect("reading the default render volume should succeed");
            let muted = backend
                .get_mute(&EndpointTarget::DefaultRender)
                .expect("reading the default render mute state should succeed");
            let by_id = backend
                .get_volume(&EndpointTarget::ById {
                    id: default_render.id.clone(),
                })
                .expect("reading a render volume by id should succeed");
            println!(
                "default render: {}% muted={muted} (by_id: {}%)",
                volume.percent(),
                by_id.percent()
            );
        }

        let mut watcher = super::AudioWatcher::new(std::sync::Arc::new(|_| {}))
            .expect("registering WASAPI audio notifications should succeed");
        watcher.watch_targets(&[
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
            EndpointTarget::DefaultCapture,
        ]);
        drop(watcher);
    }
}
