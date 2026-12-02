//! Safe input backend boundary.
//!
//! An [`InputSource`] turns hardware activity into [`KnobEvent`]s and pushes
//! them through a channel. The engine only ever sees the channel, so the
//! keyboard-hook backend (Milestone 2) and a future Raw HID backend are
//! interchangeable.

use std::sync::mpsc::Sender;

use crate::error::Result;
use crate::model::KnobEvent;

/// A source of knob events.
///
/// `start` hands the source a channel to emit on and returns a handle that can
/// stop the source. Implementations are expected to own any background thread
/// or OS hook they install.
pub trait InputSource: Send {
    /// Human-readable backend name, for diagnostics.
    fn name(&self) -> &'static str;

    /// Starts capturing events into the given channel.
    fn start(self: Box<Self>, events: Sender<KnobEvent>) -> Result<Box<dyn InputHandle>>;
}

/// A running input source that can be stopped.
pub trait InputHandle: Send {
    /// Stops capturing events and releases any OS resources.
    fn stop(self: Box<Self>) -> Result<()>;
}

/// Test double that emits a fixed script of events when started.
///
/// The sender is dropped once the script is sent; receivers can still drain the
/// buffered events afterwards.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct ScriptedInputSource {
    name: &'static str,
    events: Vec<KnobEvent>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScriptedInputSource {
    /// Creates a scripted source with the given diagnostic name and events.
    #[must_use]
    pub fn new(name: &'static str, events: Vec<KnobEvent>) -> Self {
        Self { name, events }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl InputSource for ScriptedInputSource {
    fn name(&self) -> &'static str {
        self.name
    }

    fn start(self: Box<Self>, events: Sender<KnobEvent>) -> Result<Box<dyn InputHandle>> {
        for event in self.events {
            events.send(event).map_err(|_| {
                crate::error::Error::InputBackend("event receiver dropped".to_owned())
            })?;
        }
        Ok(Box::new(ScriptedInputHandle))
    }
}

/// Handle for a [`ScriptedInputSource`].
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct ScriptedInputHandle;

#[cfg(any(test, feature = "test-support"))]
impl InputHandle for ScriptedInputHandle {
    fn stop(self: Box<Self>) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::mpsc;

    use super::{InputSource, ScriptedInputSource};
    use crate::error::Error;
    use crate::model::{KnobAction, KnobEvent, KnobId};

    fn sample_events() -> Vec<KnobEvent> {
        vec![
            KnobEvent {
                knob: KnobId::Q11Left,
                action: KnobAction::Turn(1),
            },
            KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Press,
            },
        ]
    }

    #[test]
    fn reports_its_name() {
        let source = ScriptedInputSource::new("scripted", Vec::new());
        assert_eq!(source.name(), "scripted");
    }

    #[test]
    fn streams_events_through_the_channel() {
        let (sender, receiver) = mpsc::channel();
        let expected = sample_events();

        let handle = Box::new(ScriptedInputSource::new("scripted", expected.clone()))
            .start(sender)
            .unwrap();

        let drained: Vec<KnobEvent> = receiver.iter().collect();
        assert_eq!(drained, expected);

        handle.stop().unwrap();
    }

    #[test]
    fn start_fails_when_the_receiver_is_gone() {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);

        let result = Box::new(ScriptedInputSource::new("scripted", sample_events())).start(sender);

        assert!(matches!(result, Err(Error::InputBackend(_))));
    }
}
