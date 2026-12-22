//! QMK Raw HID wire protocol (`v1`) for `key-companion`.
//!
//! QMK exposes a single 32-byte Raw HID interface on `Usage Page 0xFF60`,
//! `Usage 0x0061` (`RAW_EPSIZE = 32`). Because keyboards with `VIA_ENABLE = yes`
//! share that same endpoint, every Key Companion report starts with a two-byte
//! `"KC"` magic header (`0x4B, 0x43`) that sits outside VIA (`0x00..=0x3F`),
//! Keychron Launcher (`0x90..=0xBF`), and Vial (`0xFE..=0xFF`) command ranges.
//!
//! ## Wire format (32 bytes, device → host)
//!
//! | Byte(s) | Field | Value |
//! | :--- | :--- | :--- |
//! | `0` | Magic 0 | `0x4B` (`'K'`) |
//! | `1` | Magic 1 | `0x43` (`'C'`) |
//! | `2` | Protocol version | `0x01` |
//! | `3` | Message type | `0x01` (knob event) |
//! | `4` | Knob ID | `0x01` = Q11 Left, `0x02` = Q11 Right, `0x03` = Q0 |
//! | `5` | Action | `0x01` = CCW, `0x02` = CW, `0x03` = Press |
//! | `6` | Delta | Step count for turns (`0` treated as `1`, clamped to `1..=16`) |
//! | `7..32` | Reserved | `0x00` |

use crate::model::{KnobAction, KnobEvent, KnobId};

/// QMK Raw HID usage page (`0xFF60`).
pub const RAW_HID_USAGE_PAGE: u16 = 0xFF60;

/// QMK Raw HID usage (`0x0061`).
pub const RAW_HID_USAGE: u16 = 0x0061;

/// Fixed QMK Raw HID report payload length in bytes (`RAW_EPSIZE`).
pub const REPORT_SIZE: usize = 32;

/// Minimum byte length required to decode a v1 knob-event packet.
const MIN_KNOB_EVENT_LEN: usize = 7;

/// Two-byte `"KC"` protocol magic prefix, outside VIA/Keychron/Vial ranges.
pub const MAGIC: [u8; 2] = [0x4B, 0x43];

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u8 = 0x01;

/// Message type: rotary encoder turn or press from keyboard to host.
pub const MSG_KNOB_EVENT: u8 = 0x01;

/// Wire knob identifier for [`KnobId::Q11Left`].
pub const KNOB_Q11_LEFT: u8 = 0x01;

/// Wire knob identifier for [`KnobId::Q11Right`].
pub const KNOB_Q11_RIGHT: u8 = 0x02;

/// Wire knob identifier for [`KnobId::Q0`].
pub const KNOB_Q0: u8 = 0x03;

/// Wire action code for a counter-clockwise turn.
pub const ACTION_TURN_CCW: u8 = 0x01;

/// Wire action code for a clockwise turn.
pub const ACTION_TURN_CW: u8 = 0x02;

/// Wire action code for an encoder press.
pub const ACTION_PRESS: u8 = 0x03;

/// Maximum per-packet turn magnitude accepted by [`decode_report`].
pub const MAX_TURN_DELTA: u8 = 16;

/// Maps a [`KnobId`] to its protocol v1 wire identifier.
#[must_use]
pub const fn knob_id_to_byte(knob: KnobId) -> u8 {
    match knob {
        KnobId::Q11Left => KNOB_Q11_LEFT,
        KnobId::Q11Right => KNOB_Q11_RIGHT,
        KnobId::Q0 => KNOB_Q0,
    }
}

/// Maps a protocol v1 wire knob identifier back to a [`KnobId`].
#[must_use]
pub const fn knob_id_from_byte(byte: u8) -> Option<KnobId> {
    match byte {
        KNOB_Q11_LEFT => Some(KnobId::Q11Left),
        KNOB_Q11_RIGHT => Some(KnobId::Q11Right),
        KNOB_Q0 => Some(KnobId::Q0),
        _ => None,
    }
}

/// Encodes a [`KnobEvent`] into a 32-byte protocol v1 Raw HID report.
///
/// Returns `None` for a zero-step turn (`KnobAction::Turn(0)`), which has no
/// direction and is not transmitted on the wire. Non-zero turn magnitudes are
/// clamped to `1..=MAX_TURN_DELTA`.
#[must_use]
pub fn encode_knob_event(event: KnobEvent) -> Option<[u8; REPORT_SIZE]> {
    let (action_byte, delta_byte) = match event.action {
        KnobAction::Turn(0) => return None,
        KnobAction::Turn(delta) if delta < 0 => (
            ACTION_TURN_CCW,
            delta.unsigned_abs().clamp(1, MAX_TURN_DELTA),
        ),
        KnobAction::Turn(delta) => (
            ACTION_TURN_CW,
            delta.unsigned_abs().clamp(1, MAX_TURN_DELTA),
        ),
        KnobAction::Press => (ACTION_PRESS, 0),
    };

    let mut report = [0_u8; REPORT_SIZE];
    report[0] = MAGIC[0];
    report[1] = MAGIC[1];
    report[2] = PROTOCOL_VERSION;
    report[3] = MSG_KNOB_EVENT;
    report[4] = knob_id_to_byte(event.knob);
    report[5] = action_byte;
    report[6] = delta_byte;
    Some(report)
}

/// Decodes a Raw HID report from a QMK keyboard into a [`KnobEvent`].
///
/// Returns `None` for non-Key-Companion packets (such as VIA or Keychron
/// Launcher replies), unsupported protocol versions, unknown knob/action codes,
/// or truncated buffers.
///
/// If a platform driver prepends an unnumbered report ID (`0x00`) to make a
/// 33-byte slice, the leading `0x00` byte is stripped automatically.
#[must_use]
pub fn decode_report(report: &[u8]) -> Option<KnobEvent> {
    let payload = if report.len() == REPORT_SIZE + 1 && report[0] == 0x00 {
        &report[1..]
    } else {
        report
    };

    if payload.len() < MIN_KNOB_EVENT_LEN {
        return None;
    }
    if payload[0] != MAGIC[0] || payload[1] != MAGIC[1] {
        return None;
    }
    if payload[2] != PROTOCOL_VERSION || payload[3] != MSG_KNOB_EVENT {
        return None;
    }

    let knob = knob_id_from_byte(payload[4])?;
    let action = match payload[5] {
        ACTION_TURN_CCW => {
            let delta = clamp_turn_delta(payload[6]);
            KnobAction::Turn(-delta)
        }
        ACTION_TURN_CW => {
            let delta = clamp_turn_delta(payload[6]);
            KnobAction::Turn(delta)
        }
        ACTION_PRESS => KnobAction::Press,
        _ => return None,
    };

    Some(KnobEvent { knob, action })
}

/// Normalizes a raw unsigned turn count into `1..=MAX_TURN_DELTA` as an `i8`.
///
/// `0` is treated as a single detent (`1`) so firmware can leave byte 6 zeroed
/// for single-step turns.
const fn clamp_turn_delta(raw: u8) -> i8 {
    let clamped = if raw == 0 {
        1
    } else if raw > MAX_TURN_DELTA {
        MAX_TURN_DELTA
    } else {
        raw
    };
    clamped.cast_signed()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use crate::model::{KnobAction, KnobEvent, KnobId};

    use super::{
        ACTION_PRESS, ACTION_TURN_CCW, ACTION_TURN_CW, KNOB_Q0, KNOB_Q11_LEFT, KNOB_Q11_RIGHT,
        MAGIC, MAX_TURN_DELTA, MSG_KNOB_EVENT, PROTOCOL_VERSION, REPORT_SIZE, decode_report,
        encode_knob_event, knob_id_from_byte, knob_id_to_byte,
    };

    #[test]
    fn round_trips_every_knob_and_action() {
        let events = [
            KnobEvent {
                knob: KnobId::Q11Left,
                action: KnobAction::Turn(-1),
            },
            KnobEvent {
                knob: KnobId::Q11Left,
                action: KnobAction::Turn(1),
            },
            KnobEvent {
                knob: KnobId::Q11Left,
                action: KnobAction::Press,
            },
            KnobEvent {
                knob: KnobId::Q11Right,
                action: KnobAction::Turn(-3),
            },
            KnobEvent {
                knob: KnobId::Q11Right,
                action: KnobAction::Turn(2),
            },
            KnobEvent {
                knob: KnobId::Q11Right,
                action: KnobAction::Press,
            },
            KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Turn(-1),
            },
            KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Turn(4),
            },
            KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Press,
            },
        ];

        for event in events {
            let report = encode_knob_event(event).expect("non-zero event encodes");
            assert_eq!(report.len(), REPORT_SIZE);
            assert_eq!(decode_report(&report), Some(event));
        }
    }

    #[test]
    fn encodes_exact_wire_bytes() {
        let report = encode_knob_event(KnobEvent {
            knob: KnobId::Q11Left,
            action: KnobAction::Turn(1),
        })
        .unwrap();

        assert_eq!(report[0..7], [0x4B, 0x43, 0x01, 0x01, 0x01, 0x02, 0x01]);
        assert!(report[7..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn encode_rejects_zero_turn() {
        let event = KnobEvent {
            knob: KnobId::Q0,
            action: KnobAction::Turn(0),
        };
        assert_eq!(encode_knob_event(event), None);
    }

    #[test]
    fn decode_treats_zero_delta_as_one_and_clamps_large_deltas() {
        let mut zero_delta = [0_u8; REPORT_SIZE];
        zero_delta[0..6].copy_from_slice(&[
            MAGIC[0],
            MAGIC[1],
            PROTOCOL_VERSION,
            MSG_KNOB_EVENT,
            KNOB_Q0,
            ACTION_TURN_CCW,
        ]);
        assert_eq!(
            decode_report(&zero_delta),
            Some(KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Turn(-1),
            })
        );

        let mut huge_delta = zero_delta;
        huge_delta[5] = ACTION_TURN_CW;
        huge_delta[6] = 255;
        assert_eq!(
            decode_report(&huge_delta),
            Some(KnobEvent {
                knob: KnobId::Q0,
                action: KnobAction::Turn(MAX_TURN_DELTA.cast_signed()),
            })
        );
    }

    #[test]
    fn decode_strips_leading_zero_report_id_when_33_bytes() {
        let report = encode_knob_event(KnobEvent {
            knob: KnobId::Q11Right,
            action: KnobAction::Press,
        })
        .unwrap();

        let mut with_report_id = [0_u8; REPORT_SIZE + 1];
        with_report_id[1..].copy_from_slice(&report);

        assert_eq!(
            decode_report(&with_report_id),
            Some(KnobEvent {
                knob: KnobId::Q11Right,
                action: KnobAction::Press,
            })
        );
    }

    #[test]
    fn ignores_via_keychron_vial_and_malformed_packets() {
        // Standard VIA get_protocol_version reply (`0x01`).
        let mut via = [0_u8; REPORT_SIZE];
        via[0] = 0x01;
        via[1] = 0x00;
        via[2] = 0x0C;
        assert_eq!(decode_report(&via), None);

        // Keychron Launcher custom command (`0xA0`).
        let mut keychron = [0_u8; REPORT_SIZE];
        keychron[0] = 0xA0;
        assert_eq!(decode_report(&keychron), None);

        // VIA unhandled (`0xFF`).
        let mut unhandled = [0_u8; REPORT_SIZE];
        unhandled[0] = 0xFF;
        assert_eq!(decode_report(&unhandled), None);

        // Wrong protocol version.
        let mut wrong_version = [0_u8; REPORT_SIZE];
        wrong_version[0..7].copy_from_slice(&[
            MAGIC[0],
            MAGIC[1],
            0x02,
            MSG_KNOB_EVENT,
            KNOB_Q11_LEFT,
            ACTION_PRESS,
            0,
        ]);
        assert_eq!(decode_report(&wrong_version), None);

        // Wrong message type.
        let mut wrong_msg = wrong_version;
        wrong_msg[2] = PROTOCOL_VERSION;
        wrong_msg[3] = 0x02;
        assert_eq!(decode_report(&wrong_msg), None);

        // Unknown knob id.
        let mut unknown_knob = wrong_version;
        unknown_knob[2] = PROTOCOL_VERSION;
        unknown_knob[4] = 0x04;
        assert_eq!(decode_report(&unknown_knob), None);

        // Unknown action code.
        let mut unknown_action = wrong_version;
        unknown_action[2] = PROTOCOL_VERSION;
        unknown_action[5] = 0x04;
        assert_eq!(decode_report(&unknown_action), None);

        // Truncated packet.
        assert_eq!(decode_report(&[MAGIC[0], MAGIC[1], 0x01, 0x01]), None);
    }

    #[test]
    fn knob_id_byte_mappings_are_bijective() {
        assert_eq!(knob_id_to_byte(KnobId::Q11Left), KNOB_Q11_LEFT);
        assert_eq!(knob_id_to_byte(KnobId::Q11Right), KNOB_Q11_RIGHT);
        assert_eq!(knob_id_to_byte(KnobId::Q0), KNOB_Q0);
        assert_eq!(knob_id_from_byte(KNOB_Q11_LEFT), Some(KnobId::Q11Left));
        assert_eq!(knob_id_from_byte(KNOB_Q11_RIGHT), Some(KnobId::Q11Right));
        assert_eq!(knob_id_from_byte(KNOB_Q0), Some(KnobId::Q0));
        assert_eq!(knob_id_from_byte(0x00), None);
        assert_eq!(knob_id_from_byte(0xFF), None);
    }
}
