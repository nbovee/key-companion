//! `WH_KEYBOARD_LL` input backend.
//!
//! The fun part of this module is a pure, safe state machine ([`KeymapTable`],
//! [`HookState`]) that turns Windows virtual-key messages into [`KnobEvent`]s.
//! It can therefore be unit-tested exhaustively without installing a real hook.
//!
//! Everything that must touch the Win32 API is confined to the private
//! [`ffi`] module, which carries a `#[allow(unsafe_code)]` and a `// SAFETY:`
//! justification on every `unsafe` block. In particular there is **no**
//! `static mut` and **no** global mutex: the hook state lives in a
//! `thread_local!` on the dedicated hook thread and nowhere else.

use std::sync::mpsc::Sender;

use key_companion_core::config::{EncoderKeymap, InputConfig};
use key_companion_core::error::{Error, Result};
use key_companion_core::input::{InputHandle, InputSource};
use key_companion_core::model::{KnobAction, KnobEvent, KnobId};
use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP};

/// First Windows virtual-key code we care about (`VK_F13`).
const VK_F13: u16 = 0x7C;

/// Number of function keys in the supported `VK_F13..=VK_F24` range.
const KEY_COUNT: usize = 12;

/// Whether the low-level hook should consume a key or let it reach the rest of
/// the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    /// The key is not ours; let Windows continue normal processing.
    PassThrough,
    /// The key belongs to a knob; swallow it so no focused app sees it.
    Swallow,
}

/// Maps `VK_F13..=VK_F24` to the knob event each key represents.
///
/// The table is a fixed array indexed by `vk_code - VK_F13`, so lookups never
/// allocate and can never go out of bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapTable {
    entries: [Option<KnobEvent>; KEY_COUNT],
}

impl KeymapTable {
    /// Builds a keymap from the three encoder keymaps.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] if the same function key is bound to
    /// more than one knob action.
    pub fn from_keymaps(
        q11_left: EncoderKeymap,
        q11_right: EncoderKeymap,
        q0: EncoderKeymap,
    ) -> Result<Self> {
        let mut entries = [None; KEY_COUNT];
        for (knob, keymap) in [
            (KnobId::Q11Left, q11_left),
            (KnobId::Q11Right, q11_right),
            (KnobId::Q0, q0),
        ] {
            for (key, action) in [
                (keymap.ccw, KnobAction::Turn(-1)),
                (keymap.cw, KnobAction::Turn(1)),
                (keymap.press, KnobAction::Press),
            ] {
                let Some(index) = key
                    .vk_code()
                    .checked_sub(VK_F13)
                    .map(usize::from)
                    .filter(|&index| index < KEY_COUNT)
                else {
                    return Err(Error::InvalidConfig(format!(
                        "function key `{key}` is outside the supported F13..=F24 range"
                    )));
                };
                if entries[index].is_some() {
                    return Err(Error::InvalidConfig(format!(
                        "function key `{key}` is bound to more than one knob action"
                    )));
                }
                entries[index] = Some(KnobEvent { knob, action });
            }
        }
        Ok(Self { entries })
    }

    /// Looks up a virtual-key code, returning its table index and event.
    fn entry(&self, vk_code: u16) -> Option<(usize, KnobEvent)> {
        let index = usize::from(vk_code.checked_sub(VK_F13)?);
        let event = self.entries.get(index).copied().flatten()?;
        Some((index, event))
    }
}

/// Mutable state owned by the dedicated hook thread.
///
/// Holds the keymap, the per-key "is currently held" flags used to suppress
/// auto-repeat on knob presses, and the channel that carries events to the
/// engine.
#[derive(Debug)]
pub struct HookState {
    keymap: KeymapTable,
    pressed: [bool; KEY_COUNT],
    events: Sender<KnobEvent>,
}

impl HookState {
    /// Creates a hook state that emits events on `events`.
    #[must_use]
    pub fn new(keymap: KeymapTable, events: Sender<KnobEvent>) -> Self {
        Self {
            keymap,
            pressed: [false; KEY_COUNT],
            events,
        }
    }

    /// Handles one low-level keyboard message.
    ///
    /// Returns [`HookDecision::Swallow`] when the key belongs to a configured
    /// knob, and [`HookDecision::PassThrough`] otherwise. Turn events fire on
    /// every key-down; press events fire once per physical hold, because the
    /// OS key-repeat is swallowed until the matching key-up.
    pub fn handle_key_message(&mut self, msg: u32, vk_code: u16) -> HookDecision {
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => match self.keymap.entry(vk_code) {
                None => HookDecision::PassThrough,
                Some((index, event)) => {
                    if event.action == KnobAction::Press && self.pressed[index] {
                        // A held knob button repeats `WM_KEYDOWN`; only report the
                        // initial physical press.
                        return HookDecision::Swallow;
                    }
                    self.pressed[index] = true;
                    // A dropped receiver just means the engine has shut down; the
                    // hook is about to be torn down too, so the error is harmless.
                    let _ = self.events.send(event);
                    HookDecision::Swallow
                }
            },
            WM_KEYUP | WM_SYSKEYUP => match self.keymap.entry(vk_code) {
                None => HookDecision::PassThrough,
                Some((index, _)) => {
                    // Always swallow key-ups for bound keys so no orphan key-up
                    // leaks into the focused application.
                    self.pressed[index] = false;
                    HookDecision::Swallow
                }
            },
            _ => HookDecision::PassThrough,
        }
    }
}

/// [`InputSource`] that installs a Windows low-level keyboard hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardHookSource {
    keymap: KeymapTable,
}

impl KeyboardHookSource {
    /// Builds a keyboard-hook source from the configured input backend.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InputBackend`] when `input` selects the `raw_hid`
    /// backend, and [`Error::InvalidConfig`] when two actions share a function
    /// key.
    pub fn from_input_config(input: &InputConfig) -> Result<Self> {
        match input {
            InputConfig::KeyboardHook {
                q11_left,
                q11_right,
                q0,
            } => Ok(Self {
                keymap: KeymapTable::from_keymaps(*q11_left, *q11_right, *q0)?,
            }),
            InputConfig::RawHid => Err(Error::InputBackend(
                "the keyboard hook backend requires the `keyboard_hook` input configuration"
                    .to_owned(),
            )),
        }
    }
}

impl InputSource for KeyboardHookSource {
    fn name(&self) -> &'static str {
        "keyboard-hook"
    }

    fn start(self: Box<Self>, events: Sender<KnobEvent>) -> Result<Box<dyn InputHandle>> {
        let state = HookState::new(self.keymap, events);
        let (thread_id, join_handle) = ffi::spawn_hook_thread(state)?;
        Ok(Box::new(KeyboardHookHandle {
            thread_id,
            join_handle: Some(join_handle),
        }))
    }
}

/// Handle to a running [`KeyboardHookSource`].
///
/// Dropping the handle always shuts the hook thread down, so the OS hook and
/// its thread can never outlive the source.
#[derive(Debug)]
pub struct KeyboardHookHandle {
    thread_id: u32,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl KeyboardHookHandle {
    /// Posts `WM_QUIT` to the hook thread and joins it.
    ///
    /// Idempotent: the join handle is taken, so a second call is a no-op.
    fn shutdown(&mut self) {
        let Some(join_handle) = self.join_handle.take() else {
            return;
        };
        ffi::post_quit(self.thread_id);
        let _ = join_handle.join();
    }
}

impl InputHandle for KeyboardHookHandle {
    fn stop(mut self: Box<Self>) -> Result<()> {
        self.shutdown();
        Ok(())
    }
}

impl Drop for KeyboardHookHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// All raw `Win32` interop for the low-level keyboard hook.
///
/// The hook state is kept in a thread-local on the dedicated hook thread, so
/// there is no `static mut` and no global lock shared with the engine.
#[allow(unsafe_code)]
mod ffi {
    use std::cell::RefCell;
    use std::sync::mpsc::{self, SyncSender};
    use std::thread::JoinHandle;

    use key_companion_core::error::{Error, Result};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG,
        PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT,
    };

    use super::{HookDecision, HookState};

    thread_local! {
        /// Hook state owned exclusively by the dedicated hook thread.
        static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
    }

    /// RAII owner of an installed `HHOOK`; unhooks on drop, including on panics.
    struct HookGuard(HHOOK);

    impl Drop for HookGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the handle returned by the matching
            // `SetWindowsHookExW` call. This guard is its unique owner and is dropped
            // on the hook thread, and `UnhookWindowsHookEx` is documented to release
            // exactly that hook. A failure here cannot be recovered from during drop,
            // so the result is intentionally ignored.
            unsafe {
                let _ = UnhookWindowsHookEx(self.0);
            }
        }
    }

    /// The low-level keyboard hook procedure.
    ///
    /// Wraps the body in `catch_unwind` so a panic can never unwind across the
    /// Win32 FFI boundary.
    unsafe extern "system" fn low_level_keyboard_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if u32::try_from(code) == Ok(HC_ACTION) && lparam.0 != 0 {
                // SAFETY: `WH_KEYBOARD_LL` calls this procedure with a non-null
                // `lparam` pointing at a live `KBDLLHOOKSTRUCT` for the duration of the
                // call. The reference is confined to this block and never escapes.
                let keyboard = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
                if let (Ok(message), Ok(vk_code)) =
                    (u32::try_from(wparam.0), u16::try_from(keyboard.vkCode))
                {
                    let decision = HOOK_STATE.with(|cell| {
                        cell.try_borrow_mut()
                            .ok()
                            .and_then(|mut guard| {
                                guard
                                    .as_mut()
                                    .map(|state| state.handle_key_message(message, vk_code))
                            })
                            .unwrap_or(HookDecision::PassThrough)
                    });
                    if decision == HookDecision::Swallow {
                        return LRESULT(1);
                    }
                }
            }

            // SAFETY: no earlier hook is installed by this process, so `None` is the
            // documented first argument, and `code`/`wparam`/`lparam` are forwarded
            // unchanged from the hook invocation.
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }));

        // A panic already ran the hook's cleanup; deferring to the OS keeps the
        // keyboard usable rather than silently swallowing the key.
        result.unwrap_or_else(|_| {
            // SAFETY: identical contract to the `CallNextHookEx` call above; it is
            // safe to invoke from this thread with the original arguments.
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        })
    }

    /// Runs the dedicated hook thread: installs the hook, then pumps messages.
    fn hook_thread(state: HookState, ready: &SyncSender<Result<u32>>) {
        HOOK_STATE.with(|cell| *cell.borrow_mut() = Some(state));

        let mut message = MSG::default();
        // SAFETY: `message` is a valid, writable `MSG`, and `PM_NOREMOVE` leaves the
        // queue untouched. This call only forces the Win32 thread message queue to
        // exist *before* readiness is signalled, so a later `PostThreadMessageW`
        // from `start` can never race the queue's creation.
        unsafe {
            let _ = PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE);
        }

        // SAFETY: `WH_KEYBOARD_LL` is a valid global hook id; the procedure is a live
        // `extern "system"` function, `None` requests the current module, and thread id
        // `0` installs a global hook. The returned handle is owned by `HookGuard`.
        let hook = match unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0)
        } {
            Ok(hook) => hook,
            Err(error) => {
                let _ = ready.send(Err(Error::InputBackend(format!(
                    "failed to install the low-level keyboard hook: {error}"
                ))));
                clear_state();
                return;
            }
        };
        let _guard = HookGuard(hook);

        // SAFETY: `GetCurrentThreadId` takes no arguments and has no preconditions.
        let thread_id = unsafe { GetCurrentThreadId() };
        if ready.send(Ok(thread_id)).is_err() {
            // `start` was dropped before reading the id; the guard unhooks on return.
            clear_state();
            return;
        }

        loop {
            // SAFETY: `message` is a valid writable `MSG`; the retrieved message is only
            // dispatched below, before the next iteration overwrites it.
            let received = unsafe { GetMessageW(&raw mut message, None, 0, 0) };
            if received.0 <= 0 {
                // `0` is `WM_QUIT` and `-1` is an error; either way the thread exits.
                break;
            }
            // SAFETY: `message` holds a freshly retrieved message, so both translation
            // and dispatch operate on initialized data for the correct thread.
            unsafe {
                let _ = TranslateMessage(&raw const message);
                DispatchMessageW(&raw const message);
            }
        }

        clear_state();
    }

    /// Clears the thread-local hook state, dropping the event sender so the
    /// engine's receiver observes EOF.
    fn clear_state() {
        HOOK_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }

    /// Spawns the hook thread and waits until it is ready to receive messages.
    pub(super) fn spawn_hook_thread(state: HookState) -> Result<(u32, JoinHandle<()>)> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32>>(1);
        let join_handle = std::thread::Builder::new()
            .name("key-companion-hook".to_owned())
            .spawn(move || hook_thread(state, &ready_tx))
            .map_err(|error| {
                Error::InputBackend(format!("failed to spawn the keyboard hook thread: {error}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok((thread_id, join_handle)),
            Ok(Err(error)) => {
                let _ = join_handle.join();
                Err(error)
            }
            Err(_) => {
                let _ = join_handle.join();
                Err(Error::InputBackend(
                    "the keyboard hook thread exited before signalling readiness".to_owned(),
                ))
            }
        }
    }

    /// Asks the hook thread's message loop to quit.
    pub(super) fn post_quit(thread_id: u32) {
        // SAFETY: `thread_id` came from `GetCurrentThreadId` on the hook thread, whose
        // message queue was created before readiness was signalled. `WM_QUIT`,
        // `WPARAM(0)`, and `LPARAM(0)` are the documented values for a shutdown post;
        // a failure simply means the thread already exited, which is handled by the
        // subsequent join.
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::mpsc;

    use key_companion_core::config::{EncoderKeymap, FunctionKey, InputConfig};
    use key_companion_core::error::Error;
    use key_companion_core::model::{KnobAction, KnobEvent, KnobId};
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use super::{HookDecision, HookState, KeyboardHookSource, KeymapTable};

    fn keymaps() -> (EncoderKeymap, EncoderKeymap, EncoderKeymap) {
        (
            EncoderKeymap {
                ccw: FunctionKey::F13,
                cw: FunctionKey::F14,
                press: FunctionKey::F15,
            },
            EncoderKeymap {
                ccw: FunctionKey::F16,
                cw: FunctionKey::F17,
                press: FunctionKey::F18,
            },
            EncoderKeymap {
                ccw: FunctionKey::F19,
                cw: FunctionKey::F20,
                press: FunctionKey::F21,
            },
        )
    }

    fn table() -> KeymapTable {
        let (left, right, q0) = keymaps();
        KeymapTable::from_keymaps(left, right, q0).unwrap()
    }

    fn state() -> (HookState, mpsc::Receiver<KnobEvent>) {
        let (sender, receiver) = mpsc::channel();
        (HookState::new(table(), sender), receiver)
    }

    fn vk(key: FunctionKey) -> u16 {
        key.vk_code()
    }

    fn event(knob: KnobId, action: KnobAction) -> KnobEvent {
        KnobEvent { knob, action }
    }

    #[test]
    fn maps_cw_ccw_and_press_for_every_knob() {
        let table = table();
        let cases = [
            (FunctionKey::F13, KnobId::Q11Left, KnobAction::Turn(-1)),
            (FunctionKey::F14, KnobId::Q11Left, KnobAction::Turn(1)),
            (FunctionKey::F15, KnobId::Q11Left, KnobAction::Press),
            (FunctionKey::F16, KnobId::Q11Right, KnobAction::Turn(-1)),
            (FunctionKey::F17, KnobId::Q11Right, KnobAction::Turn(1)),
            (FunctionKey::F18, KnobId::Q11Right, KnobAction::Press),
            (FunctionKey::F19, KnobId::Q0, KnobAction::Turn(-1)),
            (FunctionKey::F20, KnobId::Q0, KnobAction::Turn(1)),
            (FunctionKey::F21, KnobId::Q0, KnobAction::Press),
        ];
        for (key, knob, action) in cases {
            let (_, mapped) = table.entry(vk(key)).expect("key should be mapped");
            assert_eq!(mapped, event(knob, action));
        }
    }

    #[test]
    fn unknown_keys_pass_through_without_emitting_events() {
        let (mut state, receiver) = state();

        // 'A' and `VK_F12` are outside the `F13..=F24` window.
        assert_eq!(
            state.handle_key_message(WM_KEYDOWN, 0x41),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.handle_key_message(WM_KEYDOWN, 0x7B),
            HookDecision::PassThrough
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn turn_keys_emit_on_every_keydown() {
        let (mut state, receiver) = state();

        for _ in 0..3 {
            assert_eq!(
                state.handle_key_message(WM_KEYDOWN, vk(FunctionKey::F14)),
                HookDecision::Swallow
            );
        }

        for _ in 0..3 {
            assert_eq!(
                receiver.try_recv().unwrap(),
                event(KnobId::Q11Left, KnobAction::Turn(1))
            );
        }
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn holding_press_deduplicates_repeat_keydowns() {
        let (mut state, receiver) = state();

        assert_eq!(
            state.handle_key_message(WM_KEYDOWN, vk(FunctionKey::F18)),
            HookDecision::Swallow
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            event(KnobId::Q11Right, KnobAction::Press)
        );

        // OS key-repeat while the button is held must be swallowed silently.
        for _ in 0..4 {
            assert_eq!(
                state.handle_key_message(WM_SYSKEYDOWN, vk(FunctionKey::F18)),
                HookDecision::Swallow
            );
        }
        assert!(receiver.try_recv().is_err());

        // The key-up resets the latch, so the next press is reported again.
        assert_eq!(
            state.handle_key_message(WM_KEYUP, vk(FunctionKey::F18)),
            HookDecision::Swallow
        );
        assert_eq!(
            state.handle_key_message(WM_KEYDOWN, vk(FunctionKey::F18)),
            HookDecision::Swallow
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            event(KnobId::Q11Right, KnobAction::Press)
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn bound_keyups_are_swallowed_without_emitting_events() {
        let (mut state, receiver) = state();

        assert_eq!(
            state.handle_key_message(WM_KEYUP, vk(FunctionKey::F13)),
            HookDecision::Swallow
        );
        assert_eq!(
            state.handle_key_message(WM_SYSKEYUP, vk(FunctionKey::F20)),
            HookDecision::Swallow
        );
        assert!(receiver.try_recv().is_err());

        // Unbound key-ups are not ours and must pass through.
        assert_eq!(
            state.handle_key_message(WM_KEYUP, 0x41),
            HookDecision::PassThrough
        );
    }

    #[test]
    fn unrelated_messages_pass_through() {
        let (mut state, receiver) = state();
        assert_eq!(
            state.handle_key_message(WM_CHAR, vk(FunctionKey::F15)),
            HookDecision::PassThrough
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn from_input_config_rejects_raw_hid() {
        let error = KeyboardHookSource::from_input_config(&InputConfig::RawHid).unwrap_err();
        assert!(matches!(error, Error::InputBackend(_)), "{error}");
    }

    #[test]
    fn from_input_config_accepts_the_keyboard_hook_backend() {
        let (left, right, q0) = keymaps();
        let source = KeyboardHookSource::from_input_config(&InputConfig::KeyboardHook {
            q11_left: left,
            q11_right: right,
            q0,
        })
        .unwrap();
        assert_eq!(source.keymap, table());
    }

    #[test]
    fn from_input_config_rejects_duplicate_keymaps() {
        let (mut left, right, q0) = keymaps();
        left.press = FunctionKey::F13;

        let error = KeyboardHookSource::from_input_config(&InputConfig::KeyboardHook {
            q11_left: left,
            q11_right: right,
            q0,
        })
        .unwrap_err();

        assert!(matches!(error, Error::InvalidConfig(_)), "{error}");
    }
}
