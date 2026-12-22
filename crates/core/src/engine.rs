//! Synchronous engine that turns knob events into backend calls.
//!
//! The engine owns no threads and performs no I/O of its own: it accepts a
//! [`KnobEvent`], drives an [`AudioBackend`], and returns the resulting
//! [`KnobState`]. Keeping it synchronous makes it trivially testable and lets a
//! future UI layer drive it from whichever event loop it prefers.

use crate::audio::AudioBackend;
use crate::config::{AppConfig, KnobConfig, KnobRole, MixCeiling};
use crate::error::{Error, Result};
use crate::mixer::chat_mix_gains;
use crate::model::{Balance, EndpointTarget, KnobAction, KnobEvent, KnobId, Volume};

/// Tolerance for comparing live WASAPI scalars against stored gains.
const VOLUME_SYNC_EPSILON: f32 = 0.005;

const SAME_MIX_ENDPOINT_ERROR: &str = "left and right mix endpoints currently resolve to the \
    same audio device; assign separate Default and Default Communications devices or pick two \
    different endpoints";

/// The observable state of a single knob after an event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KnobState {
    /// A volume knob, with the endpoint's current volume and mute state.
    Volume {
        /// Current endpoint volume.
        volume: Volume,
        /// Current endpoint mute state.
        muted: bool,
    },
    /// A `ChatMix` knob, with the balance and the gains last applied.
    DeviceMix {
        /// Current balance.
        balance: Balance,
        /// Gain currently applied to the left endpoint.
        left_gain: Volume,
        /// Gain currently applied to the right endpoint.
        right_gain: Volume,
    },
    /// A knob that is not bound to anything.
    Unassigned,
}

/// An immutable view of every knob, suitable for rendering in a UI.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineSnapshot {
    /// State of each knob, in [`KnobId::ALL`] order.
    pub knobs: Vec<(KnobId, KnobState)>,
}

impl EngineSnapshot {
    /// Returns the state recorded for a knob, if any.
    #[must_use]
    pub fn knob(&self, id: KnobId) -> Option<&KnobState> {
        self.knobs
            .iter()
            .find(|(knob, _)| *knob == id)
            .map(|(_, state)| state)
    }
}

/// Runtime state and configuration for one configured knob.
#[derive(Debug, Clone, PartialEq)]
enum KnobEntry {
    Volume {
        id: KnobId,
        target: EndpointTarget,
        step: f32,
        press_mutes: bool,
        /// Last master level observed or written by this engine.
        ///
        /// Only populated when this volume knob is linked as the ceiling of one
        /// or more [`KnobRole::DeviceMix`] knobs. A linked master cannot read its
        /// live endpoint volume back on every turn, because mix attenuation may
        /// have lowered that endpoint below the true master level.
        cached_volume: Option<Volume>,
    },
    DeviceMix {
        id: KnobId,
        left: EndpointTarget,
        right: EndpointTarget,
        step: f32,
        ceiling: MixCeiling,
        press_resets: bool,
        balance: Balance,
        left_gain: Volume,
        right_gain: Volume,
    },
    Unassigned {
        id: KnobId,
    },
}

impl KnobEntry {
    fn from_config(config: KnobConfig) -> Self {
        let id = config.id;
        match config.role {
            KnobRole::Volume {
                target,
                step,
                press_mutes,
            } => Self::Volume {
                id,
                target,
                step,
                press_mutes,
                cached_volume: None,
            },
            KnobRole::DeviceMix {
                left,
                right,
                step,
                ceiling,
                press_resets,
            } => {
                let initial_ceiling = match ceiling {
                    MixCeiling::Fixed { volume } => volume,
                    MixCeiling::Knob { .. } => Volume::MAX,
                };
                let gains = chat_mix_gains(Balance::CENTER, initial_ceiling);
                Self::DeviceMix {
                    id,
                    left,
                    right,
                    step,
                    ceiling,
                    press_resets,
                    balance: Balance::CENTER,
                    left_gain: gains.left,
                    right_gain: gains.right,
                }
            }
            KnobRole::Unassigned => Self::Unassigned { id },
        }
    }

    /// Rebuilds a knob entry from new configuration, preserving live state that
    /// is still meaningful for the new role.
    ///
    /// A volume knob keeps its cached master level when it still targets the same
    /// endpoint. A device-mix knob keeps its balance when it still crossfades the
    /// same pair of endpoints; its gains are recomputed from the (possibly new)
    /// ceiling. Everything else starts fresh.
    fn rebuilt_from(config: &KnobConfig, old: Option<&Self>) -> Self {
        let id = config.id;
        match &config.role {
            KnobRole::Volume {
                target,
                step,
                press_mutes,
            } => {
                let cached_volume = match old {
                    Some(Self::Volume {
                        target: old_target,
                        cached_volume,
                        ..
                    }) if old_target == target => *cached_volume,
                    _ => None,
                };
                Self::Volume {
                    id,
                    target: target.clone(),
                    step: *step,
                    press_mutes: *press_mutes,
                    cached_volume,
                }
            }
            KnobRole::DeviceMix {
                left,
                right,
                step,
                ceiling,
                press_resets,
            } => {
                let balance = match old {
                    Some(Self::DeviceMix {
                        left: old_left,
                        right: old_right,
                        balance,
                        ..
                    }) if old_left == left && old_right == right => *balance,
                    _ => Balance::CENTER,
                };
                let initial_ceiling = match ceiling {
                    MixCeiling::Fixed { volume } => *volume,
                    MixCeiling::Knob { .. } => Volume::MAX,
                };
                let gains = chat_mix_gains(balance, initial_ceiling);
                Self::DeviceMix {
                    id,
                    left: left.clone(),
                    right: right.clone(),
                    step: *step,
                    ceiling: *ceiling,
                    press_resets: *press_resets,
                    balance,
                    left_gain: gains.left,
                    right_gain: gains.right,
                }
            }
            KnobRole::Unassigned => Self::Unassigned { id },
        }
    }

    const fn id(&self) -> KnobId {
        match self {
            Self::Volume { id, .. } | Self::DeviceMix { id, .. } | Self::Unassigned { id } => *id,
        }
    }
}

/// Synchronous event-driven engine.
///
/// Construct one from a validated [`AppConfig`] and an [`AudioBackend`], then
/// feed it [`KnobEvent`]s. All state is kept in memory; the backend is the only
/// side effect.
#[derive(Debug)]
pub struct Engine<A: AudioBackend> {
    backend: A,
    knobs: Vec<KnobEntry>,
    config: AppConfig,
}

impl<A: AudioBackend> Engine<A> {
    /// Creates an engine, validating the configuration first.
    ///
    /// Configurations that fail [`AppConfig::validate`] are rejected before any
    /// backend call is made.
    pub fn new(config: AppConfig, backend: A) -> Result<Self> {
        config.validate()?;
        let knobs: Vec<KnobEntry> = config
            .knobs
            .iter()
            .cloned()
            .map(KnobEntry::from_config)
            .collect();
        Ok(Self {
            backend,
            knobs,
            config,
        })
    }

    /// Borrows the active, validated configuration.
    #[must_use]
    pub const fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Applies a single knob event and returns the knob's new state.
    ///
    /// Events for knobs that are absent from the configuration are ignored and
    /// reported as [`KnobState::Unassigned`].
    pub fn handle_event(&mut self, event: KnobEvent) -> Result<KnobState> {
        let Some(index) = self.knobs.iter().position(|entry| entry.id() == event.knob) else {
            return Ok(KnobState::Unassigned);
        };
        match self.knobs[index] {
            KnobEntry::Volume { .. } => {
                if self.is_mix_ceiling(event.knob) {
                    self.handle_linked_volume(index, event.action)
                } else {
                    self.handle_plain_volume(index, event.action)
                }
            }
            KnobEntry::DeviceMix { .. } => self.handle_device_mix(index, event.action),
            KnobEntry::Unassigned { .. } => Ok(KnobState::Unassigned),
        }
    }

    /// Sets an explicit volume level on a knob, without a rotation delta.
    ///
    /// Behaves like a [`KnobAction::Turn`] once the target level is known: a
    /// plain volume knob writes its endpoint directly, while a knob linked as a
    /// device-mix ceiling rescales every linked mix proportionally. All backend
    /// writes complete before any in-memory state changes, so a failed write
    /// leaves the engine untouched.
    ///
    /// Returns [`KnobState::Unassigned`] as a no-op if `knob` is unconfigured
    /// or is not a volume knob.
    pub fn set_knob_volume(&mut self, knob: KnobId, volume: Volume) -> Result<KnobState> {
        let Some(index) = self.knobs.iter().position(|entry| entry.id() == knob) else {
            return Ok(KnobState::Unassigned);
        };

        if self.is_mix_ceiling(knob) {
            let KnobEntry::Volume {
                target: master_target,
                ..
            } = &self.knobs[index]
            else {
                return Ok(KnobState::Unassigned);
            };
            let master_target = master_target.clone();
            self.commit_master_volume(index, &master_target, volume)?;
            let muted = self.backend.get_mute(&master_target)?;
            Ok(KnobState::Volume { volume, muted })
        } else {
            let KnobEntry::Volume { target, .. } = &self.knobs[index] else {
                return Ok(KnobState::Unassigned);
            };
            let target = target.clone();
            self.backend.set_volume(&target, volume)?;
            let muted = self.backend.get_mute(&target)?;
            Ok(KnobState::Volume { volume, muted })
        }
    }

    /// Toggles mute for a knob directly (for UI and tray actions).
    ///
    /// - A plain volume knob toggles its endpoint's mute state.
    /// - A volume knob linked as a device-mix ceiling toggles its own endpoint
    ///   and both sides of every linked mix together (matching a physical press).
    /// - A device-mix knob toggles mute across both of its endpoints.
    /// - An unassigned knob is a no-op returning `Ok(false)`.
    pub fn toggle_knob_mute(&mut self, knob: KnobId) -> Result<bool> {
        let Some(index) = self.knobs.iter().position(|entry| entry.id() == knob) else {
            return Ok(false);
        };
        match &self.knobs[index] {
            KnobEntry::Volume { target, .. } => {
                let target = target.clone();
                if self.is_mix_ceiling(knob) {
                    self.toggle_linked_mute(knob, &target)
                } else {
                    let next_muted = !self.backend.get_mute(&target)?;
                    self.backend.set_mute(&target, next_muted)?;
                    Ok(next_muted)
                }
            }
            KnobEntry::DeviceMix { left, right, .. } => {
                let left = left.clone();
                let right = right.clone();
                let both_muted = self.backend.get_mute(&left)? && self.backend.get_mute(&right)?;
                let next_muted = !both_muted;
                self.backend.set_mute(&left, next_muted)?;
                self.backend.set_mute(&right, next_muted)?;
                Ok(next_muted)
            }
            KnobEntry::Unassigned { .. } => Ok(false),
        }
    }

    /// Toggles mute on a linked master endpoint and every endpoint in its linked mixes.
    fn toggle_linked_mute(
        &self,
        master_id: KnobId,
        master_target: &EndpointTarget,
    ) -> Result<bool> {
        let next_muted = !self.backend.get_mute(master_target)?;
        let mut endpoints = vec![master_target.clone()];
        for (_, left, right) in self.linked_mixes(master_id) {
            if !endpoints
                .iter()
                .any(|existing| self.targets_same_endpoint(existing, &left))
            {
                endpoints.push(left);
            }
            if !endpoints
                .iter()
                .any(|existing| self.targets_same_endpoint(existing, &right))
            {
                endpoints.push(right);
            }
        }
        for endpoint in &endpoints {
            self.backend.set_mute(endpoint, next_muted)?;
        }
        Ok(next_muted)
    }

    /// Sets an explicit balance on a device-mix knob, within its current ceiling.
    ///
    /// The new gains are written to both endpoints before the balance is
    /// committed in memory, so a failed write cannot desynchronize the engine.
    /// Returns [`KnobState::Unassigned`] as a no-op if `knob` is unconfigured
    /// or is not a device-mix knob.
    pub fn set_knob_balance(&mut self, knob: KnobId, balance: Balance) -> Result<KnobState> {
        let Some(index) = self.knobs.iter().position(|entry| entry.id() == knob) else {
            return Ok(KnobState::Unassigned);
        };
        self.apply_mix_balance(index, balance)
    }

    /// Writes `balance` (within the mix's current ceiling) to both endpoints,
    /// commits in-memory state, and primes an uncached linked master.
    fn apply_mix_balance(&mut self, index: usize, balance: Balance) -> Result<KnobState> {
        let KnobEntry::DeviceMix {
            left,
            right,
            ceiling,
            ..
        } = &self.knobs[index]
        else {
            return Ok(KnobState::Unassigned);
        };
        let left = left.clone();
        let right = right.clone();
        let ceiling = *ceiling;

        if self.targets_same_endpoint(&left, &right) {
            return Err(Error::AudioBackend(SAME_MIX_ENDPOINT_ERROR.to_owned()));
        }

        let (ceiling_volume, linked_master) = match ceiling {
            MixCeiling::Fixed { volume } => (volume, None),
            MixCeiling::Knob { knob: master } => {
                let Some((target, cached)) = self.volume_master(master) else {
                    return Ok(KnobState::Unassigned);
                };
                let volume = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&target)?,
                };
                (volume, Some((master, cached.is_none())))
            }
        };

        let gains = chat_mix_gains(balance, ceiling_volume);
        self.backend.set_volume(&left, gains.left)?;
        self.backend.set_volume(&right, gains.right)?;

        if let KnobEntry::DeviceMix {
            balance: stored,
            left_gain,
            right_gain,
            ..
        } = &mut self.knobs[index]
        {
            *stored = balance;
            *left_gain = gains.left;
            *right_gain = gains.right;
        }
        if let Some((master_id, should_prime)) = linked_master
            && should_prime
        {
            self.prime_master_cache(master_id, ceiling_volume);
        }

        Ok(self.device_mix_state(index))
    }

    /// Replaces the active configuration and returns a fresh snapshot.
    ///
    /// The configuration is validated before anything changes. Live state is
    /// preserved where it still makes sense (see [`KnobEntry::rebuilt_from`]),
    /// and knobs omitted from the new configuration report
    /// [`KnobState::Unassigned`].
    pub fn apply_config(&mut self, config: AppConfig) -> Result<EngineSnapshot> {
        config.validate()?;

        let linked_masters: Vec<KnobId> = config
            .knobs
            .iter()
            .filter_map(|knob_config| match &knob_config.role {
                KnobRole::DeviceMix {
                    ceiling: MixCeiling::Knob { knob },
                    ..
                } => Some(*knob),
                _ => None,
            })
            .collect();

        let mut ceiling_changed = Vec::new();
        let mut new_knobs: Vec<KnobEntry> = config
            .knobs
            .iter()
            .enumerate()
            .map(|(index, knob_config)| {
                let old = self.knobs.iter().find(|entry| entry.id() == knob_config.id);
                let rebuilt = KnobEntry::rebuilt_from(knob_config, old);
                if let (
                    Some(KnobEntry::DeviceMix {
                        left: old_left,
                        right: old_right,
                        ceiling: old_ceiling,
                        ..
                    }),
                    KnobEntry::DeviceMix {
                        left,
                        right,
                        ceiling,
                        balance,
                        ..
                    },
                ) = (old, &rebuilt)
                    && old_left == left
                    && old_right == right
                    && old_ceiling != ceiling
                    && !self.targets_same_endpoint(left, right)
                {
                    ceiling_changed.push((index, *balance));
                }
                rebuilt
            })
            .collect();

        // A cached master level is only meaningful while the knob is still a
        // mix ceiling; otherwise snapshots must read the endpoint again.
        for entry in &mut new_knobs {
            if let KnobEntry::Volume {
                id, cached_volume, ..
            } = entry
                && !linked_masters.contains(id)
            {
                *cached_volume = None;
            }
        }

        let old_knobs = std::mem::replace(&mut self.knobs, new_knobs);
        for (index, balance) in ceiling_changed {
            if let Err(error) = self.apply_mix_balance(index, balance) {
                self.knobs = old_knobs;
                return Err(error);
            }
        }

        self.config = config;
        self.snapshot()
    }

    /// Returns whether two endpoint targets resolve to the same physical device.
    fn targets_same_endpoint(&self, a: &EndpointTarget, b: &EndpointTarget) -> bool {
        if a == b {
            return true;
        }
        matches!(
            (self.backend.resolve_id(a), self.backend.resolve_id(b)),
            (Ok(Some(id_a)), Ok(Some(id_b))) if id_a == id_b
        )
    }

    /// Returns whether `id` is the master ceiling of any device-mix knob.
    fn is_mix_ceiling(&self, id: KnobId) -> bool {
        self.knobs.iter().any(|entry| {
            matches!(
                entry,
                KnobEntry::DeviceMix {
                    ceiling: MixCeiling::Knob { knob },
                    ..
                } if *knob == id
            )
        })
    }

    /// Every device-mix knob linked to `master_id`, as `(index, left, right)`.
    fn linked_mixes(&self, master_id: KnobId) -> Vec<(usize, EndpointTarget, EndpointTarget)> {
        self.knobs
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                KnobEntry::DeviceMix {
                    left,
                    right,
                    ceiling: MixCeiling::Knob { knob },
                    ..
                } if *knob == master_id => Some((index, left.clone(), right.clone())),
                _ => None,
            })
            .collect()
    }

    /// Returns the target and cached level for a volume knob, if `id` is one.
    fn volume_master(&self, id: KnobId) -> Option<(EndpointTarget, Option<Volume>)> {
        self.knobs
            .iter()
            .find(|entry| entry.id() == id)
            .and_then(|entry| match entry {
                KnobEntry::Volume {
                    target,
                    cached_volume,
                    ..
                } => Some((target.clone(), *cached_volume)),
                _ => None,
            })
    }

    /// Handles a volume knob that is not linked as any mix ceiling.
    fn handle_plain_volume(&mut self, index: usize, action: KnobAction) -> Result<KnobState> {
        let KnobEntry::Volume {
            target,
            step,
            press_mutes,
            ..
        } = &self.knobs[index]
        else {
            return Ok(KnobState::Unassigned);
        };
        let target = target.clone();
        let step = *step;
        let press_mutes = *press_mutes;

        let mut volume = self.backend.get_volume(&target)?;
        let mut muted = self.backend.get_mute(&target)?;
        match action {
            KnobAction::Turn(0) => {}
            KnobAction::Turn(delta) => {
                volume = volume.adjust(f32::from(delta) * step);
                self.backend.set_volume(&target, volume)?;
            }
            KnobAction::Press if press_mutes => {
                muted = !muted;
                self.backend.set_mute(&target, muted)?;
            }
            KnobAction::Press => {}
        }
        Ok(KnobState::Volume { volume, muted })
    }

    /// Handles a volume knob that one or more device-mix knobs track as their ceiling.
    fn handle_linked_volume(&mut self, index: usize, action: KnobAction) -> Result<KnobState> {
        let KnobEntry::Volume {
            target: master_target,
            step,
            press_mutes,
            cached_volume,
            ..
        } = &self.knobs[index]
        else {
            return Ok(KnobState::Unassigned);
        };
        let master_target = master_target.clone();
        let step = *step;
        let press_mutes = *press_mutes;
        let cached = *cached_volume;

        match action {
            KnobAction::Turn(0) => {
                let volume = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&master_target)?,
                };
                let muted = self.backend.get_mute(&master_target)?;
                Ok(KnobState::Volume { volume, muted })
            }
            KnobAction::Turn(delta) => {
                let current = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&master_target)?,
                };
                let next_master = current.adjust(f32::from(delta) * step);
                self.commit_master_volume(index, &master_target, next_master)?;

                let muted = self.backend.get_mute(&master_target)?;
                Ok(KnobState::Volume {
                    volume: next_master,
                    muted,
                })
            }
            KnobAction::Press if press_mutes => {
                let master_id = self.knobs[index].id();
                let next_muted = self.toggle_linked_mute(master_id, &master_target)?;

                let volume = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&master_target)?,
                };
                Ok(KnobState::Volume {
                    volume,
                    muted: next_muted,
                })
            }
            KnobAction::Press => {
                let volume = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&master_target)?,
                };
                let muted = self.backend.get_mute(&master_target)?;
                Ok(KnobState::Volume { volume, muted })
            }
        }
    }

    /// Writes a new master level and every linked mix, then commits in memory.
    ///
    /// All backend writes happen before any in-memory state changes, so a
    /// failing endpoint cannot desynchronize `cached_volume` or the mix gains.
    fn commit_master_volume(
        &mut self,
        index: usize,
        master_target: &EndpointTarget,
        next_master: Volume,
    ) -> Result<()> {
        let master_id = self.knobs[index].id();
        let mixes = self.linked_mixes(master_id);

        let mut overlaps = false;
        let mut committed = Vec::with_capacity(mixes.len());
        for (mix_index, left, right) in &mixes {
            overlaps |= self.targets_same_endpoint(left, master_target)
                || self.targets_same_endpoint(right, master_target);

            if self.targets_same_endpoint(left, right) {
                self.backend.set_volume(left, next_master)?;
                committed.push((*mix_index, next_master, next_master));
            } else {
                let gains = chat_mix_gains(self.mix_balance(*mix_index), next_master);
                self.backend.set_volume(left, gains.left)?;
                self.backend.set_volume(right, gains.right)?;
                committed.push((*mix_index, gains.left, gains.right));
            }
        }

        // Avoid clobbering an attenuated mix endpoint with the unattenuated
        // master level.
        if !overlaps {
            self.backend.set_volume(master_target, next_master)?;
        }

        if let KnobEntry::Volume { cached_volume, .. } = &mut self.knobs[index] {
            *cached_volume = Some(next_master);
        }
        for (mix_index, left_gain, right_gain) in committed {
            if let KnobEntry::DeviceMix {
                left_gain: stored_left,
                right_gain: stored_right,
                ..
            } = &mut self.knobs[mix_index]
            {
                *stored_left = left_gain;
                *stored_right = right_gain;
            }
        }
        Ok(())
    }

    /// Handles a device-mix knob, optionally tracking a linked master volume.
    fn handle_device_mix(&mut self, index: usize, action: KnobAction) -> Result<KnobState> {
        let KnobEntry::DeviceMix {
            step,
            press_resets,
            balance,
            ..
        } = &self.knobs[index]
        else {
            return Ok(KnobState::Unassigned);
        };
        let next_balance = match action {
            KnobAction::Turn(0) => None,
            KnobAction::Turn(delta) => Some(balance.adjust(f32::from(delta) * *step)),
            KnobAction::Press if *press_resets => Some(Balance::CENTER),
            KnobAction::Press => None,
        };
        match next_balance {
            Some(balance) => self.apply_mix_balance(index, balance),
            None => Ok(self.device_mix_state(index)),
        }
    }

    /// Records `volume` as the cached master level for a linked volume knob.
    fn prime_master_cache(&mut self, master_id: KnobId, volume: Volume) {
        if let Some(entry) = self.knobs.iter_mut().find(|entry| entry.id() == master_id)
            && let KnobEntry::Volume { cached_volume, .. } = entry
        {
            *cached_volume = Some(volume);
        }
    }

    /// Reads the stored balance of a device-mix knob, defaulting to center.
    fn mix_balance(&self, index: usize) -> Balance {
        match &self.knobs[index] {
            KnobEntry::DeviceMix { balance, .. } => *balance,
            _ => Balance::CENTER,
        }
    }

    /// Returns the observable state of a device-mix entry.
    fn device_mix_state(&self, index: usize) -> KnobState {
        match &self.knobs[index] {
            KnobEntry::DeviceMix {
                balance,
                left_gain,
                right_gain,
                ..
            } => KnobState::DeviceMix {
                balance: *balance,
                left_gain: *left_gain,
                right_gain: *right_gain,
            },
            _ => KnobState::Unassigned,
        }
    }

    /// Captures the state of every knob, reading live values from the backend.
    pub fn snapshot(&self) -> Result<EngineSnapshot> {
        let mut knobs = Vec::with_capacity(KnobId::ALL.len());
        for id in KnobId::ALL {
            let state = match self.knobs.iter().find(|entry| entry.id() == id) {
                Some(entry) => self.snapshot_entry(entry)?,
                None => KnobState::Unassigned,
            };
            knobs.push((id, state));
        }
        Ok(EngineSnapshot { knobs })
    }

    fn snapshot_entry(&self, entry: &KnobEntry) -> Result<KnobState> {
        match entry {
            KnobEntry::Volume {
                target,
                cached_volume,
                ..
            } => {
                let volume = match cached_volume {
                    Some(volume) => *volume,
                    None => self.backend.get_volume(target)?,
                };
                Ok(KnobState::Volume {
                    volume,
                    muted: self.backend.get_mute(target)?,
                })
            }
            KnobEntry::DeviceMix {
                left,
                right,
                balance,
                left_gain,
                right_gain,
                ceiling: MixCeiling::Knob { knob },
                ..
            } => {
                // Before the first event, the master has not been cached yet; read
                // its real level so the snapshot shows the true starting ceiling
                // instead of the placeholder `1.0`.
                let Some((target, cached)) = self.volume_master(*knob) else {
                    return Ok(KnobState::DeviceMix {
                        balance: *balance,
                        left_gain: *left_gain,
                        right_gain: *right_gain,
                    });
                };
                let master_volume = match cached {
                    Some(volume) => volume,
                    None => self.backend.get_volume(&target)?,
                };
                let gains = if self.targets_same_endpoint(left, right) {
                    chat_mix_gains(Balance::CENTER, master_volume)
                } else {
                    chat_mix_gains(*balance, master_volume)
                };
                Ok(KnobState::DeviceMix {
                    balance: *balance,
                    left_gain: gains.left,
                    right_gain: gains.right,
                })
            }
            KnobEntry::DeviceMix {
                left,
                right,
                balance,
                left_gain,
                right_gain,
                ceiling: MixCeiling::Fixed { volume },
                ..
            } => {
                let (left_gain, right_gain) = if self.targets_same_endpoint(left, right) {
                    (*volume, *volume)
                } else {
                    (*left_gain, *right_gain)
                };
                Ok(KnobState::DeviceMix {
                    balance: *balance,
                    left_gain,
                    right_gain,
                })
            }
            KnobEntry::Unassigned { .. } => Ok(KnobState::Unassigned),
        }
    }

    /// Reconciles cached linked-master levels after an external audio or device
    /// change without collapsing the ceiling when mix attenuation is active.
    pub fn invalidate_external_cache(&mut self) {
        for index in 0..self.knobs.len() {
            self.reconcile_linked_master(index);
        }
    }

    /// Checks one knob entry: if it is a cached linked master whose backend
    /// endpoints drifted externally, either re-derives the ceiling/balance from
    /// live gains or clears the cache so the next read re-syncs from WASAPI.
    fn reconcile_linked_master(&mut self, index: usize) {
        let KnobEntry::Volume {
            id: master_id,
            target: master_target,
            cached_volume: Some(cached),
            ..
        } = &self.knobs[index]
        else {
            return;
        };
        let (master_id, master_target, cached) = (*master_id, master_target.clone(), *cached);
        let mixes = self.linked_mixes(master_id);

        let mut overlaps = false;
        let mut unchanged = true;
        let mut off_center_live: Option<(usize, Volume, Volume)> = None;

        for (mix_index, left, right) in &mixes {
            overlaps |= self.targets_same_endpoint(left, &master_target)
                || self.targets_same_endpoint(right, &master_target);

            let KnobEntry::DeviceMix {
                balance,
                left_gain,
                right_gain,
                ..
            } = &self.knobs[*mix_index]
            else {
                continue;
            };
            let (balance, left_gain, right_gain) = (*balance, *left_gain, *right_gain);

            if self.targets_same_endpoint(left, right) {
                unchanged &= self
                    .backend
                    .get_volume(left)
                    .is_ok_and(|level| volumes_close(level, cached));
                continue;
            }

            let actual_left = self.backend.get_volume(left).ok();
            let actual_right = self.backend.get_volume(right).ok();
            unchanged &= actual_left.is_some_and(|level| volumes_close(level, left_gain))
                && actual_right.is_some_and(|level| volumes_close(level, right_gain));

            if mixes.len() == 1
                && balance != Balance::CENTER
                && let (Some(al), Some(ar)) = (actual_left, actual_right)
            {
                off_center_live = Some((*mix_index, al, ar));
            }
        }

        if !overlaps {
            unchanged &= self
                .backend
                .get_volume(&master_target)
                .is_ok_and(|level| volumes_close(level, cached));
        }
        if unchanged {
            return;
        }

        if let Some((mix_index, actual_left, actual_right)) = off_center_live {
            let ceiling = Volume::clamped(actual_left.as_f32().max(actual_right.as_f32()));
            if let KnobEntry::Volume { cached_volume, .. } = &mut self.knobs[index] {
                *cached_volume = Some(ceiling);
            }
            if let KnobEntry::DeviceMix {
                balance,
                left_gain,
                right_gain,
                ..
            } = &mut self.knobs[mix_index]
            {
                if let Some(inferred) = infer_mix_balance(actual_left, actual_right) {
                    *balance = inferred;
                }
                *left_gain = actual_left;
                *right_gain = actual_right;
            }
        } else if let KnobEntry::Volume { cached_volume, .. } = &mut self.knobs[index] {
            *cached_volume = None;
        }
    }

    /// Borrows the underlying audio backend.
    #[must_use]
    pub fn backend(&self) -> &A {
        &self.backend
    }
}

fn volumes_close(a: Volume, b: Volume) -> bool {
    (a.as_f32() - b.as_f32()).abs() <= VOLUME_SYNC_EPSILON
}

/// Infers a `ChatMix` balance from a pair of live endpoint volumes.
///
/// Returns `None` when both endpoints are silenced (`0.0`), because balance is
/// indeterminate at zero ceiling and the prior balance should be preserved.
fn infer_mix_balance(left: Volume, right: Volume) -> Option<Balance> {
    let l = left.as_f32();
    let r = right.as_f32();
    if l.max(r) <= 0.0 {
        return None;
    }
    let raw = if l >= r { r / l - 1.0 } else { 1.0 - l / r };
    Some(Balance::CENTER.adjust(raw))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{Engine, EngineSnapshot, KnobState};
    use crate::assert_close;
    use crate::audio::{AudioBackend, MockAudioBackend};
    use crate::config::{AppConfig, InputConfig, KnobConfig, KnobRole, MixCeiling};
    use crate::error::{Error, Result};
    use crate::model::{
        AudioDeviceInfo, Balance, DeviceDirection, DeviceId, EndpointTarget, KnobAction, KnobEvent,
        KnobId, Volume,
    };

    fn event(knob: KnobId, action: KnobAction) -> KnobEvent {
        KnobEvent { knob, action }
    }

    fn single_knob_config(id: KnobId, role: KnobRole) -> AppConfig {
        AppConfig {
            input: InputConfig::RawHid,
            knobs: vec![KnobConfig { id, role }],
            selected_hid_devices: Vec::new(),
        }
    }

    fn volume_role(target: EndpointTarget, step: f32, press_mutes: bool) -> KnobRole {
        KnobRole::Volume {
            target,
            step,
            press_mutes,
        }
    }

    fn mix_role(left: EndpointTarget, right: EndpointTarget, press_resets: bool) -> KnobRole {
        KnobRole::DeviceMix {
            left,
            right,
            step: 0.05,
            ceiling: MixCeiling::Fixed {
                volume: Volume::MAX,
            },
            press_resets,
        }
    }

    fn fixed_ceiling_mix_role(
        left: EndpointTarget,
        right: EndpointTarget,
        ceiling: Volume,
    ) -> KnobRole {
        KnobRole::DeviceMix {
            left,
            right,
            step: 0.05,
            ceiling: MixCeiling::Fixed { volume: ceiling },
            press_resets: true,
        }
    }

    fn linked_mix_role(left: EndpointTarget, right: EndpointTarget, master: KnobId) -> KnobRole {
        KnobRole::DeviceMix {
            left,
            right,
            step: 0.05,
            ceiling: MixCeiling::Knob { knob: master },
            press_resets: true,
        }
    }

    fn linked_config(
        master_target: EndpointTarget,
        mix_left: EndpointTarget,
        mix_right: EndpointTarget,
    ) -> AppConfig {
        AppConfig {
            input: InputConfig::RawHid,
            knobs: vec![
                KnobConfig {
                    id: KnobId::Q11Left,
                    role: volume_role(master_target, 0.02, true),
                },
                KnobConfig {
                    id: KnobId::Q11Right,
                    role: linked_mix_role(mix_left, mix_right, KnobId::Q11Left),
                },
            ],
            selected_hid_devices: Vec::new(),
        }
    }

    fn expect_volume(state: KnobState) -> (Volume, bool) {
        match state {
            KnobState::Volume { volume, muted } => (volume, muted),
            other => panic!("expected volume state, got {other:?}"),
        }
    }

    fn expect_mix(state: KnobState) -> (Balance, Volume, Volume) {
        match state {
            KnobState::DeviceMix {
                balance,
                left_gain,
                right_gain,
            } => (balance, left_gain, right_gain),
            other => panic!("expected device mix state, got {other:?}"),
        }
    }

    fn snapshot_knob(snapshot: &EngineSnapshot, id: KnobId) -> KnobState {
        *snapshot.knob(id).expect("knob should be present")
    }

    fn secondary_device() -> EndpointTarget {
        EndpointTarget::ByName {
            name: "Secondary Device".to_owned(),
        }
    }

    /// Backend that fails every call, used to verify error propagation.
    #[derive(Debug)]
    struct FailingBackend;

    impl AudioBackend for FailingBackend {
        fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
            Err(Error::AudioBackend("unavailable".to_owned()))
        }

        fn get_volume(&self, _target: &EndpointTarget) -> Result<Volume> {
            Err(Error::AudioBackend("unavailable".to_owned()))
        }

        fn set_volume(&self, _target: &EndpointTarget, _volume: Volume) -> Result<()> {
            Err(Error::AudioBackend("unavailable".to_owned()))
        }

        fn get_mute(&self, _target: &EndpointTarget) -> Result<bool> {
            Err(Error::AudioBackend("unavailable".to_owned()))
        }

        fn set_mute(&self, _target: &EndpointTarget, _muted: bool) -> Result<()> {
            Err(Error::AudioBackend("unavailable".to_owned()))
        }
    }

    /// Backend whose reads always succeed but whose writes can be toggled to fail,
    /// used to verify that failed writes never corrupt in-memory engine state.
    #[derive(Debug)]
    struct TogglingWriteBackend {
        inner: MockAudioBackend,
        fail_writes: std::cell::Cell<bool>,
    }

    impl TogglingWriteBackend {
        fn new() -> Self {
            Self {
                inner: MockAudioBackend::new(),
                fail_writes: std::cell::Cell::new(false),
            }
        }

        fn set_fail_writes(&self, fail: bool) {
            self.fail_writes.set(fail);
        }
    }

    impl AudioBackend for TogglingWriteBackend {
        fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
            self.inner.list_devices()
        }

        fn get_volume(&self, target: &EndpointTarget) -> Result<Volume> {
            self.inner.get_volume(target)
        }

        fn set_volume(&self, target: &EndpointTarget, volume: Volume) -> Result<()> {
            if self.fail_writes.get() {
                return Err(Error::AudioBackend("write failed".to_owned()));
            }
            self.inner.set_volume(target, volume)
        }

        fn get_mute(&self, target: &EndpointTarget) -> Result<bool> {
            self.inner.get_mute(target)
        }

        fn set_mute(&self, target: &EndpointTarget, muted: bool) -> Result<()> {
            if self.fail_writes.get() {
                return Err(Error::AudioBackend("write failed".to_owned()));
            }
            self.inner.set_mute(target, muted)
        }
    }

    #[test]
    fn new_rejects_invalid_configuration() {
        let mut config = AppConfig::default();
        let duplicate = config.knobs[0].clone();
        config.knobs.push(duplicate);

        assert!(matches!(
            Engine::new(config, MockAudioBackend::new()),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn volume_turn_updates_backend_and_returns_new_state() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (volume, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
                .unwrap(),
        );

        assert_close(volume.as_f32(), 0.52);
        assert!(!muted);
        assert_eq!(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap(),
            volume
        );
    }

    #[test]
    fn volume_turn_accumulates_and_clamps() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(5)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.6);

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(127)))
                .unwrap(),
        );
        assert_eq!(volume, Volume::MAX);

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(-127)))
                .unwrap(),
        );
        assert_eq!(volume, Volume::MIN);
    }

    #[test]
    fn volume_turn_zero_is_a_no_op() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.3));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(0)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.3);
    }

    #[test]
    fn volume_press_toggles_mute() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        let (_, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Press))
                .unwrap(),
        );
        assert!(muted);
        assert!(
            engine
                .backend()
                .get_mute(&EndpointTarget::DefaultRender)
                .unwrap()
        );

        let (_, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Press))
                .unwrap(),
        );
        assert!(!muted);
    }

    #[test]
    fn volume_press_is_ignored_when_press_mutes_is_false() {
        let config = AppConfig {
            input: InputConfig::RawHid,
            knobs: vec![
                KnobConfig {
                    id: KnobId::Q11Left,
                    role: volume_role(EndpointTarget::DefaultRender, 0.02, false),
                },
                KnobConfig {
                    id: KnobId::Q0,
                    role: volume_role(EndpointTarget::DefaultCapture, 0.02, true),
                },
            ],
            selected_hid_devices: Vec::new(),
        };
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        let (_, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Press))
                .unwrap(),
        );
        assert!(!muted);
        assert!(
            !engine
                .backend()
                .get_mute(&EndpointTarget::DefaultRender)
                .unwrap()
        );
    }

    #[test]
    fn device_mix_turn_applies_gains_to_both_endpoints() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(1)))
                .unwrap(),
        );

        assert_close(balance.as_f32(), 0.05);
        assert_close(left_gain.as_f32(), 0.95);
        assert_close(right_gain.as_f32(), 1.0);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.95,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            1.0,
        );
    }

    #[test]
    fn device_mix_turn_left_attenuates_the_right_device() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(-4)))
                .unwrap(),
        );

        assert_close(balance.as_f32(), -0.2);
        assert_close(left_gain.as_f32(), 1.0);
        assert_close(right_gain.as_f32(), 0.8);
    }

    #[test]
    fn device_mix_balance_clamps_at_the_extremes() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(127)))
                .unwrap(),
        );
        assert_eq!(balance, Balance::RIGHT);
        assert_close(left_gain.as_f32(), 0.0);
        assert_close(right_gain.as_f32(), 1.0);

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(-127)))
                .unwrap(),
        );
        assert_eq!(balance, Balance::LEFT);
        assert_close(left_gain.as_f32(), 1.0);
        assert_close(right_gain.as_f32(), 0.0);
    }

    #[test]
    fn device_mix_press_recenters_the_mix() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
            .unwrap();
        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Press))
                .unwrap(),
        );

        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 1.0);
        assert_close(right_gain.as_f32(), 1.0);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            1.0,
        );
    }

    #[test]
    fn device_mix_press_is_ignored_when_press_resets_is_false() {
        let config = single_knob_config(
            KnobId::Q11Right,
            mix_role(EndpointTarget::DefaultRender, secondary_device(), false),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(2)))
            .unwrap();
        let (balance, left_gain, _) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Press))
                .unwrap(),
        );

        assert_close(balance.as_f32(), 0.1);
        assert_close(left_gain.as_f32(), 0.9);
    }

    #[test]
    fn device_mix_turn_zero_does_not_write_to_the_backend() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.3));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(0)))
            .unwrap();

        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.3,
        );
    }

    #[test]
    fn events_for_unconfigured_knobs_are_ignored() {
        let config = single_knob_config(
            KnobId::Q11Left,
            volume_role(EndpointTarget::DefaultRender, 0.02, true),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        for knob in [KnobId::Q11Right, KnobId::Q0] {
            assert_eq!(
                engine
                    .handle_event(event(knob, KnobAction::Turn(1)))
                    .unwrap(),
                KnobState::Unassigned
            );
        }
    }

    #[test]
    fn unassigned_knob_ignores_events() {
        let config = single_knob_config(KnobId::Q0, KnobRole::Unassigned);
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        assert_eq!(
            engine
                .handle_event(event(KnobId::Q0, KnobAction::Press))
                .unwrap(),
            KnobState::Unassigned
        );
    }

    #[test]
    fn snapshot_lists_every_knob_in_stable_order() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();
        engine
            .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
            .unwrap();

        let snapshot = engine.snapshot().unwrap();
        let ids: Vec<KnobId> = snapshot.knobs.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, KnobId::ALL);

        let (volume, muted) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 1.0);
        assert!(!muted);

        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 1.0);
        assert_close(right_gain.as_f32(), 1.0);

        let (volume, muted) = expect_volume(snapshot_knob(&snapshot, KnobId::Q0));
        assert_eq!(volume, Volume::MAX);
        assert!(!muted);
    }

    #[test]
    fn snapshot_reports_unconfigured_knobs_as_unassigned() {
        let config = single_knob_config(
            KnobId::Q0,
            volume_role(EndpointTarget::DefaultCapture, 0.02, true),
        );
        let engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        let snapshot = engine.snapshot().unwrap();
        assert_eq!(
            snapshot_knob(&snapshot, KnobId::Q11Left),
            KnobState::Unassigned
        );
        assert_eq!(
            snapshot_knob(&snapshot, KnobId::Q11Right),
            KnobState::Unassigned
        );
        assert!(matches!(
            snapshot_knob(&snapshot, KnobId::Q0),
            KnobState::Volume { .. }
        ));
    }

    #[test]
    fn snapshot_reflects_backend_mute_changes() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();
        engine
            .handle_event(event(KnobId::Q11Left, KnobAction::Press))
            .unwrap();

        let snapshot = engine.snapshot().unwrap();
        let (_, muted) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert!(muted);
    }

    #[test]
    fn backend_errors_propagate_from_events_and_snapshots() {
        let mut engine = Engine::new(AppConfig::default(), FailingBackend).unwrap();

        assert!(matches!(
            engine.handle_event(event(KnobId::Q11Left, KnobAction::Turn(1))),
            Err(Error::AudioBackend(_))
        ));
        assert!(matches!(
            engine.handle_event(event(KnobId::Q11Right, KnobAction::Press)),
            Err(Error::AudioBackend(_))
        ));
        assert!(matches!(engine.snapshot(), Err(Error::AudioBackend(_))));
    }

    #[test]
    fn device_mix_preserves_state_when_backend_write_fails() {
        let config = single_knob_config(
            KnobId::Q11Right,
            mix_role(EndpointTarget::DefaultRender, secondary_device(), true),
        );
        let mut engine = Engine::new(config, FailingBackend).unwrap();

        assert!(matches!(
            engine.handle_event(event(KnobId::Q11Right, KnobAction::Turn(5))),
            Err(Error::AudioBackend(_))
        ));

        let snapshot = engine.snapshot().unwrap();
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
        assert_eq!(left_gain, Volume::MAX);
        assert_eq!(right_gain, Volume::MAX);
    }

    #[test]
    fn linked_mix_turn_uses_the_master_initial_volume_as_ceiling() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(1.0),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(-2)))
                .unwrap(),
        );

        assert_close(balance.as_f32(), -0.1);
        assert_close(left_gain.as_f32(), 0.6);
        assert_close(right_gain.as_f32(), 0.54);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.6,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.54,
        );
    }

    #[test]
    fn linked_master_turn_scales_the_mix_from_the_master_level() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
                .unwrap(),
        );
        assert_close(balance.as_f32(), 0.5);
        assert_close(left_gain.as_f32(), 0.3);
        assert_close(right_gain.as_f32(), 0.6);

        let (volume, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.62);
        assert!(!muted);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.31,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.62,
        );

        let snapshot = engine.snapshot().unwrap();
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(balance.as_f32(), 0.5);
        assert_close(left_gain.as_f32(), 0.31);
        assert_close(right_gain.as_f32(), 0.62);
    }

    #[test]
    fn linked_master_down_to_zero_and_back_preserves_mix_balance() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (balance, _, _) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(5)))
                .unwrap(),
        );
        assert_close(balance.as_f32(), 0.25);

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(-127)))
                .unwrap(),
        );
        assert_eq!(volume, Volume::MIN);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.0,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.0,
        );

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(25)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.5);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.375,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.5,
        );
    }

    #[test]
    fn linked_mix_press_resets_to_the_master_ceiling() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.6),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(-4)))
            .unwrap();
        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Press))
                .unwrap(),
        );

        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 0.6);
        assert_close(right_gain.as_f32(), 0.6);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.6,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.6,
        );
    }

    #[test]
    fn linked_master_press_mutes_both_mixed_endpoints() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        let (_, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Press))
                .unwrap(),
        );
        assert!(muted);
        for target in [
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        ] {
            assert!(engine.backend().get_mute(&target).unwrap(), "{target:?}");
        }

        let (_, muted) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Press))
                .unwrap(),
        );
        assert!(!muted);
        for target in [
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        ] {
            assert!(!engine.backend().get_mute(&target).unwrap(), "{target:?}");
        }
    }

    #[test]
    fn linked_mix_with_distinct_master_endpoint_updates_all_endpoints() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&secondary_device(), Volume::clamped(0.6));
        let config = linked_config(
            secondary_device(),
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        );
        let mut engine = Engine::new(config, backend).unwrap();

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.62);
        for target in [
            secondary_device(),
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        ] {
            assert_close(engine.backend().get_volume(&target).unwrap().as_f32(), 0.62);
        }

        engine
            .handle_event(event(KnobId::Q11Left, KnobAction::Press))
            .unwrap();
        for target in [
            secondary_device(),
            EndpointTarget::DefaultRender,
            EndpointTarget::DefaultCommunicationsRender,
        ] {
            assert!(engine.backend().get_mute(&target).unwrap(), "{target:?}");
        }
    }

    #[test]
    fn fixed_mix_ceiling_stays_independent_of_any_volume_knob() {
        let config = single_knob_config(
            KnobId::Q11Right,
            fixed_ceiling_mix_role(
                EndpointTarget::DefaultRender,
                EndpointTarget::DefaultCommunicationsRender,
                Volume::clamped(0.8),
            ),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(2)))
                .unwrap(),
        );
        assert_close(balance.as_f32(), 0.1);
        assert_close(left_gain.as_f32(), 0.72);
        assert_close(right_gain.as_f32(), 0.8);
    }

    #[test]
    fn linked_master_write_failure_does_not_corrupt_cached_volume_or_gains() {
        let backend = TogglingWriteBackend::new();
        backend
            .inner
            .set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.inner.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.6),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
            .unwrap();
        engine.backend().set_fail_writes(true);
        assert!(matches!(
            engine.handle_event(event(KnobId::Q11Left, KnobAction::Turn(1))),
            Err(Error::AudioBackend(_))
        ));
        engine.backend().set_fail_writes(false);

        let snapshot = engine.snapshot().unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.62);
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 0.62);
        assert_close(right_gain.as_f32(), 0.62);
    }

    #[test]
    fn linked_mix_write_failure_does_not_corrupt_balance_or_gains() {
        let backend = TogglingWriteBackend::new();
        backend
            .inner
            .set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.inner.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.6),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(2)))
            .unwrap();
        engine.backend().set_fail_writes(true);
        assert!(matches!(
            engine.handle_event(event(KnobId::Q11Right, KnobAction::Turn(2))),
            Err(Error::AudioBackend(_))
        ));
        engine.backend().set_fail_writes(false);

        let snapshot = engine.snapshot().unwrap();
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(balance.as_f32(), 0.1);
        assert_close(left_gain.as_f32(), 0.54);
        assert_close(right_gain.as_f32(), 0.6);
    }

    #[test]
    fn toggle_knob_mute_mutes_linked_mix_endpoints_together() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        assert!(engine.toggle_knob_mute(KnobId::Q11Left).unwrap());
        assert!(
            engine
                .backend()
                .get_mute(&EndpointTarget::DefaultRender)
                .unwrap()
        );
        assert!(
            engine
                .backend()
                .get_mute(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
        );

        assert!(!engine.toggle_knob_mute(KnobId::Q11Left).unwrap());
        assert!(
            !engine
                .backend()
                .get_mute(&EndpointTarget::DefaultRender)
                .unwrap()
        );
        assert!(
            !engine
                .backend()
                .get_mute(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
        );
    }

    #[test]
    fn snapshot_before_first_turn_uses_the_master_initial_volume() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        let engine = Engine::new(AppConfig::default(), backend).unwrap();

        let snapshot = engine.snapshot().unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.6);
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 0.6);
        assert_close(right_gain.as_f32(), 0.6);
    }

    #[test]
    fn set_knob_volume_updates_a_plain_endpoint() {
        let config = single_knob_config(
            KnobId::Q0,
            volume_role(EndpointTarget::DefaultCapture, 0.02, true),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        let (volume, muted) = expect_volume(
            engine
                .set_knob_volume(KnobId::Q0, Volume::clamped(0.42))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.42);
        assert!(!muted);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCapture)
                .unwrap()
                .as_f32(),
            0.42,
        );
    }

    #[test]
    fn set_knob_volume_scales_linked_mix_endpoints_from_the_master_level() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        backend.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.5),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
            .unwrap();

        let (volume, muted) = expect_volume(
            engine
                .set_knob_volume(KnobId::Q11Left, Volume::clamped(0.8))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.8);
        assert!(!muted);

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(0)))
                .unwrap(),
        );
        assert_close(balance.as_f32(), 0.5);
        assert_close(left_gain.as_f32(), 0.4);
        assert_close(right_gain.as_f32(), 0.8);

        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.4,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.8,
        );
    }

    #[test]
    fn set_knob_volume_for_an_unconfigured_knob_is_unassigned() {
        let config = single_knob_config(
            KnobId::Q11Left,
            volume_role(EndpointTarget::DefaultRender, 0.02, true),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        assert_eq!(
            engine
                .set_knob_volume(KnobId::Q0, Volume::clamped(0.5))
                .unwrap(),
            KnobState::Unassigned
        );
    }

    #[test]
    fn set_knob_volume_for_a_mix_knob_is_unassigned() {
        let config = single_knob_config(
            KnobId::Q11Right,
            mix_role(
                EndpointTarget::DefaultRender,
                EndpointTarget::DefaultCommunicationsRender,
                true,
            ),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        assert_eq!(
            engine
                .set_knob_volume(KnobId::Q11Right, Volume::clamped(0.5))
                .unwrap(),
            KnobState::Unassigned
        );
    }

    #[test]
    fn set_knob_volume_is_transactional_on_write_failure() {
        let backend = TogglingWriteBackend::new();
        backend
            .inner
            .set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.inner.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.6),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine.backend().set_fail_writes(true);
        assert!(matches!(
            engine.set_knob_volume(KnobId::Q11Left, Volume::clamped(0.9)),
            Err(Error::AudioBackend(_))
        ));
        engine.backend().set_fail_writes(false);

        let snapshot = engine.snapshot().unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.6);
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
        assert_close(left_gain.as_f32(), 0.6);
        assert_close(right_gain.as_f32(), 0.6);
    }

    #[test]
    fn set_knob_balance_applies_gains_within_a_fixed_ceiling() {
        let config = single_knob_config(
            KnobId::Q11Right,
            fixed_ceiling_mix_role(
                EndpointTarget::DefaultRender,
                EndpointTarget::DefaultCommunicationsRender,
                Volume::clamped(0.8),
            ),
        );
        let mut engine = Engine::new(config, MockAudioBackend::new()).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .set_knob_balance(KnobId::Q11Right, Balance::clamped(0.5))
                .unwrap(),
        );
        assert_close(balance.as_f32(), 0.5);
        assert_close(left_gain.as_f32(), 0.4);
        assert_close(right_gain.as_f32(), 0.8);
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.4,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.8,
        );
    }

    #[test]
    fn set_knob_balance_uses_the_linked_master_ceiling() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(1.0),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        let (balance, left_gain, right_gain) = expect_mix(
            engine
                .set_knob_balance(KnobId::Q11Right, Balance::clamped(-0.5))
                .unwrap(),
        );
        assert_close(balance.as_f32(), -0.5);
        assert_close(left_gain.as_f32(), 0.6);
        assert_close(right_gain.as_f32(), 0.3);

        let snapshot = engine.snapshot().unwrap();
        let (snapshot_balance, snapshot_left, snapshot_right) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(snapshot_balance.as_f32(), -0.5);
        assert_close(snapshot_left.as_f32(), 0.6);
        assert_close(snapshot_right.as_f32(), 0.3);
    }

    #[test]
    fn set_knob_balance_is_transactional_on_write_failure() {
        let backend = TogglingWriteBackend::new();
        backend
            .inner
            .set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        backend.inner.set_initial_volume(
            &EndpointTarget::DefaultCommunicationsRender,
            Volume::clamped(0.6),
        );
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(2)))
            .unwrap();
        engine.backend().set_fail_writes(true);
        assert!(matches!(
            engine.set_knob_balance(KnobId::Q11Right, Balance::clamped(0.8)),
            Err(Error::AudioBackend(_))
        ));
        engine.backend().set_fail_writes(false);

        let snapshot = engine.snapshot().unwrap();
        let (balance, left_gain, right_gain) =
            expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(balance.as_f32(), 0.1);
        assert_close(left_gain.as_f32(), 0.54);
        assert_close(right_gain.as_f32(), 0.6);
    }

    #[test]
    fn set_knob_balance_for_a_volume_knob_is_unassigned() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();

        assert_eq!(
            engine
                .set_knob_balance(KnobId::Q11Left, Balance::clamped(0.5))
                .unwrap(),
            KnobState::Unassigned
        );
    }

    #[test]
    fn config_returns_the_validated_starting_configuration() {
        let config = AppConfig::default();
        let engine = Engine::new(config.clone(), MockAudioBackend::new()).unwrap();
        assert_eq!(engine.config(), &config);
    }

    #[test]
    fn apply_config_preserves_mix_balance_for_unchanged_endpoints() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();
        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
            .unwrap();

        let snapshot = engine.apply_config(AppConfig::default()).unwrap();
        let (balance, _, _) = expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(balance.as_f32(), 0.5);
    }

    #[test]
    fn apply_config_resets_mix_balance_when_the_endpoints_change() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();
        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
            .unwrap();

        let mut config = AppConfig::default();
        let mix = config
            .knobs
            .iter_mut()
            .find(|knob| knob.id == KnobId::Q11Right)
            .expect("default config defines Q11 Right");
        let KnobRole::DeviceMix { right, .. } = &mut mix.role else {
            panic!("expected a device mix");
        };
        *right = secondary_device();

        let snapshot = engine.apply_config(config).unwrap();
        let (balance, _, _) = expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_eq!(balance, Balance::CENTER);
    }

    #[test]
    fn apply_config_preserves_the_cached_master_volume() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .set_knob_volume(KnobId::Q11Left, Volume::clamped(0.7))
            .unwrap();
        // Change the underlying endpoint behind the engine's back; the cached
        // master level must survive the reconfigure.
        engine
            .backend()
            .set_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.1))
            .unwrap();

        let snapshot = engine.apply_config(AppConfig::default()).unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.7);
    }

    #[test]
    fn apply_config_drops_a_cached_master_that_is_no_longer_a_ceiling() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .set_knob_volume(KnobId::Q11Left, Volume::clamped(0.7))
            .unwrap();
        engine
            .backend()
            .set_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.1))
            .unwrap();

        // Removing the mix knob leaves Q11 Left as a plain volume knob, so its
        // stale cache must be dropped in favour of the live endpoint value.
        let mut config = AppConfig::default();
        config.knobs.retain(|knob| knob.id != KnobId::Q11Right);
        assert!(config.validate().is_ok());

        let snapshot = engine.apply_config(config).unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.1);
    }

    #[test]
    fn apply_config_rejects_invalid_configuration_and_keeps_current_state() {
        let config = AppConfig::default();
        let mut engine = Engine::new(config.clone(), MockAudioBackend::new()).unwrap();

        let mut invalid = AppConfig::default();
        let duplicate = invalid.knobs[0].clone();
        invalid.knobs.push(duplicate);

        assert!(matches!(
            engine.apply_config(invalid),
            Err(Error::InvalidConfig(_))
        ));
        assert_eq!(engine.config(), &config);
    }

    #[test]
    fn apply_config_replaces_the_config_and_unassigns_omitted_knobs() {
        let mut engine = Engine::new(AppConfig::default(), MockAudioBackend::new()).unwrap();
        let config = single_knob_config(
            KnobId::Q0,
            volume_role(EndpointTarget::DefaultCapture, 0.02, true),
        );

        let snapshot = engine.apply_config(config.clone()).unwrap();
        assert_eq!(engine.config(), &config);
        assert_eq!(
            snapshot_knob(&snapshot, KnobId::Q11Left),
            KnobState::Unassigned
        );
        assert_eq!(
            snapshot_knob(&snapshot, KnobId::Q11Right),
            KnobState::Unassigned
        );
        assert!(matches!(
            snapshot_knob(&snapshot, KnobId::Q0),
            KnobState::Volume { .. }
        ));
    }

    #[test]
    fn invalidate_external_cache_resyncs_linked_master_from_backend() {
        let backend = MockAudioBackend::new();
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.5));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        engine
            .set_knob_volume(KnobId::Q11Left, Volume::clamped(0.7))
            .unwrap();
        // Simulate an external Windows volume change or default-device swap.
        engine
            .backend()
            .set_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.35))
            .unwrap();

        engine.invalidate_external_cache();

        let snapshot = engine.snapshot().unwrap();
        let (volume, _) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(volume.as_f32(), 0.35);
    }

    fn render_device(id: &str, is_default: bool, is_comms: bool) -> AudioDeviceInfo {
        AudioDeviceInfo {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            direction: DeviceDirection::Render,
            is_default,
            is_default_communications: is_comms,
        }
    }

    fn two_render_devices() -> Vec<AudioDeviceInfo> {
        vec![
            render_device("game", true, false),
            render_device("chat", false, true),
        ]
    }

    #[test]
    fn device_mix_rejects_aliased_endpoints_while_master_still_works() {
        let backend = MockAudioBackend::with_devices(vec![render_device("speakers", true, true)]);
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        assert!(
            engine
                .handle_event(event(KnobId::Q11Right, KnobAction::Turn(-2)))
                .is_err()
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.6,
        );

        let (volume, _) = expect_volume(
            engine
                .handle_event(event(KnobId::Q11Left, KnobAction::Turn(5)))
                .unwrap(),
        );
        assert_close(volume.as_f32(), 0.7);
    }

    #[test]
    fn linked_master_does_not_clobber_by_id_mix_endpoint() {
        let backend = MockAudioBackend::with_devices(two_render_devices());
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        let config = linked_config(
            EndpointTarget::DefaultRender,
            EndpointTarget::ById {
                id: DeviceId::new("game").unwrap(),
            },
            EndpointTarget::ById {
                id: DeviceId::new("chat").unwrap(),
            },
        );
        let mut engine = Engine::new(config, backend).unwrap();

        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(10)))
            .unwrap();
        engine
            .handle_event(event(KnobId::Q11Left, KnobAction::Turn(1)))
            .unwrap();

        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.31,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.62,
        );
    }

    #[test]
    fn invalidate_external_cache_preserves_ceiling_and_reconciles_external_changes() {
        let backend = MockAudioBackend::with_devices(two_render_devices());
        backend.set_initial_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.6));
        let mut engine = Engine::new(AppConfig::default(), backend).unwrap();

        // Full right: `DefaultRender` is 0%, `Comms` is 60%.
        engine
            .handle_event(event(KnobId::Q11Right, KnobAction::Turn(20)))
            .unwrap();

        // Unrelated mic change + mute toggle must not collapse ceiling to 0%.
        engine
            .backend()
            .set_volume(&EndpointTarget::DefaultCapture, Volume::clamped(0.4))
            .unwrap();
        engine
            .backend()
            .set_mute(&EndpointTarget::DefaultRender, true)
            .unwrap();
        engine.invalidate_external_cache();

        let snapshot = engine.snapshot().unwrap();
        let (master, muted) = expect_volume(snapshot_knob(&snapshot, KnobId::Q11Left));
        assert_close(master.as_f32(), 0.6);
        assert!(muted);

        // External Windows slider move on `DefaultRender` reconciles balance + gains.
        engine
            .backend()
            .set_volume(&EndpointTarget::DefaultRender, Volume::clamped(0.45))
            .unwrap();
        engine.invalidate_external_cache();

        let snapshot = engine.snapshot().unwrap();
        let (balance, left, right) = expect_mix(snapshot_knob(&snapshot, KnobId::Q11Right));
        assert_close(balance.as_f32(), 0.25);
        assert_close(left.as_f32(), 0.45);
        assert_close(right.as_f32(), 0.6);
    }

    #[test]
    fn apply_config_writes_updated_fixed_ceiling_to_backend() {
        let backend = MockAudioBackend::with_devices(two_render_devices());
        let mk = |vol| {
            single_knob_config(
                KnobId::Q11Right,
                fixed_ceiling_mix_role(
                    EndpointTarget::DefaultRender,
                    EndpointTarget::DefaultCommunicationsRender,
                    Volume::clamped(vol),
                ),
            )
        };
        let mut engine = Engine::new(mk(0.8), backend).unwrap();
        engine
            .set_knob_balance(KnobId::Q11Right, Balance::clamped(0.5))
            .unwrap();

        engine.apply_config(mk(0.6)).unwrap();
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultRender)
                .unwrap()
                .as_f32(),
            0.3,
        );
        assert_close(
            engine
                .backend()
                .get_volume(&EndpointTarget::DefaultCommunicationsRender)
                .unwrap()
                .as_f32(),
            0.6,
        );
    }
}
