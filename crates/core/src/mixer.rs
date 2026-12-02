//! Pure `ChatMix` gain calculation, independent of any audio backend.

use crate::model::{Balance, Volume};

/// The pair of per-device volumes derived from a `ChatMix` balance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatMixGains {
    /// Volume applied to the left device.
    pub left: Volume,
    /// Volume applied to the right device.
    pub right: Volume,
}

/// Computes the per-device gains for a `ChatMix` balance.
///
/// At center both devices sit at `ceiling`. Turning left keeps the left device
/// at `ceiling` while attenuating the right device linearly toward zero, and
/// turning right does the inverse. The result is symmetric around center and
/// never exceeds `ceiling`.
#[must_use]
pub fn chat_mix_gains(balance: Balance, ceiling: Volume) -> ChatMixGains {
    let offset = balance.as_f32();
    let ceiling = ceiling.as_f32();

    if offset < 0.0 {
        // Fully left: right device fades out as `offset` approaches -1.
        ChatMixGains {
            left: Volume::clamped(ceiling),
            right: Volume::clamped(ceiling * (1.0 + offset)),
        }
    } else if offset > 0.0 {
        // Fully right: left device fades out as `offset` approaches 1.
        ChatMixGains {
            left: Volume::clamped(ceiling * (1.0 - offset)),
            right: Volume::clamped(ceiling),
        }
    } else {
        ChatMixGains {
            left: Volume::clamped(ceiling),
            right: Volume::clamped(ceiling),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::chat_mix_gains;
    use crate::model::{Balance, Volume};

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    fn ceiling(value: f32) -> Volume {
        Volume::new(value).unwrap()
    }

    fn balance(value: f32) -> Balance {
        Balance::new(value).unwrap()
    }

    #[test]
    fn center_keeps_both_devices_at_ceiling() {
        let gains = chat_mix_gains(Balance::CENTER, ceiling(1.0));
        assert_close(gains.left.as_f32(), 1.0);
        assert_close(gains.right.as_f32(), 1.0);
    }

    #[test]
    fn center_respects_a_reduced_ceiling() {
        let gains = chat_mix_gains(Balance::CENTER, ceiling(0.6));
        assert_close(gains.left.as_f32(), 0.6);
        assert_close(gains.right.as_f32(), 0.6);
    }

    #[test]
    fn left_balance_attenuates_only_the_right_device() {
        let gains = chat_mix_gains(balance(-0.5), ceiling(1.0));
        assert_close(gains.left.as_f32(), 1.0);
        assert_close(gains.right.as_f32(), 0.5);
    }

    #[test]
    fn right_balance_attenuates_only_the_left_device() {
        let gains = chat_mix_gains(balance(0.25), ceiling(1.0));
        assert_close(gains.left.as_f32(), 0.75);
        assert_close(gains.right.as_f32(), 1.0);
    }

    #[test]
    fn full_left_and_full_right_silence_the_opposite_device() {
        let far_left = chat_mix_gains(Balance::LEFT, ceiling(1.0));
        assert_close(far_left.left.as_f32(), 1.0);
        assert_close(far_left.right.as_f32(), 0.0);

        let far_right = chat_mix_gains(Balance::RIGHT, ceiling(1.0));
        assert_close(far_right.left.as_f32(), 0.0);
        assert_close(far_right.right.as_f32(), 1.0);
    }

    #[test]
    fn ceiling_scales_the_attenuated_device() {
        let gains = chat_mix_gains(balance(-0.25), ceiling(0.8));
        assert_close(gains.left.as_f32(), 0.8);
        assert_close(gains.right.as_f32(), 0.6);
    }

    #[test]
    fn gains_are_symmetric_around_center() {
        for offset in [0.1, 0.25, 0.5, 0.75, 1.0] {
            let left = chat_mix_gains(balance(-offset), ceiling(1.0));
            let right = chat_mix_gains(balance(offset), ceiling(1.0));
            assert_close(left.left.as_f32(), right.right.as_f32());
            assert_close(left.right.as_f32(), right.left.as_f32());
        }
    }
}
