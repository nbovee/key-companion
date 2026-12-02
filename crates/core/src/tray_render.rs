//! Pure, dependency-free tray icon rendering.
//!
//! The renderer composes a crisp 32×32 RGBA bitmap for a knob's live
//! [`KnobState`], with no image or font crates involved. The design favours a
//! subtle dark rounded-rect backdrop so it reads on both dark and light Windows
//! taskbars, with high-contrast foreground accents for the actual value.
//!
//! The output is a plain `Vec<u8>` in row-major RGBA order, ready to hand to a
//! tray backend (or to write to a `.png` in tests/diagnostics).

use crate::engine::KnobState;
use crate::model::{Balance, DeviceDirection, KnobId, Volume};

/// Width and height of a rendered tray icon, in pixels.
pub const TRAY_ICON_SIZE: u32 = 32;

const SIZE: usize = 32;
const BYTES: usize = SIZE * SIZE * 4;

type Rgba = [u8; 4];

const BACKDROP: Rgba = [22, 24, 31, 238];
const BORDER: Rgba = [92, 99, 112, 255];
const TRACK: Rgba = [46, 50, 60, 255];
const DIM: Rgba = [136, 144, 158, 255];
const FOREGROUND: Rgba = [232, 237, 245, 255];
const CYAN: Rgba = [0, 183, 255, 255];
const VIOLET: Rgba = [170, 112, 255, 255];
const AMBER: Rgba = [255, 168, 38, 255];
const RED: Rgba = [240, 68, 68, 255];

/// Renders a `32×32` RGBA tray icon for a knob's state.
///
/// `direction` selects the Render (speaker / cyan) or Capture (microphone /
/// violet) styling for volume knobs; it is ignored by mix and unassigned states.
#[must_use]
pub fn render_knob_icon(
    knob: KnobId,
    state: KnobState,
    direction: Option<DeviceDirection>,
) -> Vec<u8> {
    let mut canvas = vec![0u8; BYTES];
    draw_backdrop(&mut canvas);
    match state {
        KnobState::Volume { volume, muted } => draw_volume(&mut canvas, volume, muted, direction),
        KnobState::DeviceMix {
            balance,
            left_gain,
            right_gain,
        } => draw_mix(&mut canvas, balance, left_gain, right_gain),
        KnobState::Unassigned => draw_dial(&mut canvas, knob),
    }
    canvas
}

/// Paints the rounded-rect backdrop and its one-pixel border.
fn draw_backdrop(canvas: &mut [u8]) {
    for y in 1..=30 {
        for x in 1..=30 {
            if rounded_contains(x, y, 1, 1, 30, 30, 7) {
                set_px(canvas, x, y, BACKDROP);
            }
        }
    }
    for y in 1..=30 {
        for x in 1..=30 {
            let inside = rounded_contains(x, y, 1, 1, 30, 30, 7);
            let edge = !(rounded_contains(x - 1, y, 1, 1, 30, 30, 7)
                && rounded_contains(x + 1, y, 1, 1, 30, 30, 7)
                && rounded_contains(x, y - 1, 1, 1, 30, 30, 7)
                && rounded_contains(x, y + 1, 1, 1, 30, 30, 7));
            if inside && edge {
                set_px(canvas, x, y, BORDER);
            }
        }
    }
}

/// Reports whether a pixel lies inside a rounded rectangle.
fn rounded_contains(x: i32, y: i32, x0: i32, y0: i32, x1: i32, y1: i32, radius: i32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + radius, x1 - radius);
    let cy = y.clamp(y0 + radius, y1 - radius);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= radius * radius
}

/// Writes one pixel, ignoring coordinates outside the canvas.
fn set_px(canvas: &mut [u8], x: i32, y: i32, color: Rgba) {
    let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
        return;
    };
    if x >= SIZE || y >= SIZE {
        return;
    }
    let offset = (y * SIZE + x) * 4;
    canvas[offset..offset + 4].copy_from_slice(&color);
}

/// Fills an inclusive rectangle.
fn fill_rect(canvas: &mut [u8], x0: i32, x1: i32, y0: i32, y1: i32, color: Rgba) {
    for y in y0..=y1 {
        for x in x0..=x1 {
            set_px(canvas, x, y, color);
        }
    }
}

/// Draws a vertical meter bar with a dark track and a colored fill.
///
/// `percent` is `0..=100`; the fill grows from the bottom of the bar.
fn draw_meter(canvas: &mut [u8], x0: i32, x1: i32, y0: i32, y1: i32, percent: u8, fill: Rgba) {
    fill_rect(canvas, x0, x1, y0, y1, TRACK);

    let height = usize::try_from(y1 - y0 + 1).unwrap_or(0);
    let percent = usize::from(percent);
    let filled = (percent * height + 50) / 100;
    if filled > 0 {
        let offset = i32::try_from(filled).unwrap_or(0);
        let start = (y1 - offset + 1).max(y0);
        fill_rect(canvas, x0, x1, start, y1, fill);
    }
}

/// Draws a volume knob: a vertical meter, a speaker/microphone glyph, and the
/// percentage (or a red `XX` when muted).
fn draw_volume(canvas: &mut [u8], volume: Volume, muted: bool, direction: Option<DeviceDirection>) {
    let fill = if muted {
        RED
    } else if matches!(direction, Some(DeviceDirection::Capture)) {
        VIOLET
    } else {
        CYAN
    };
    draw_meter(canvas, 24, 29, 2, 29, volume.percent(), fill);

    if matches!(direction, Some(DeviceDirection::Capture)) {
        draw_mic(canvas, FOREGROUND);
    } else {
        draw_speaker(canvas, FOREGROUND);
    }
    if muted {
        draw_mute_mark(canvas);
    }

    let text = if muted {
        "XX".to_owned()
    } else {
        volume.percent().to_string()
    };
    let color = if muted { RED } else { FOREGROUND };
    draw_text(canvas, 2, 18, &text, color);
}

/// Draws a speaker glyph in the top-left region.
fn draw_speaker(canvas: &mut [u8], color: Rgba) {
    fill_rect(canvas, 4, 6, 6, 10, color);
    fill_rect(canvas, 7, 7, 5, 11, color);
    fill_rect(canvas, 8, 8, 4, 12, color);
    fill_rect(canvas, 9, 9, 3, 13, color);
    for (x, y) in [
        (12, 6),
        (13, 5),
        (13, 11),
        (12, 10),
        (14, 5),
        (15, 3),
        (15, 13),
        (14, 11),
    ] {
        set_px(canvas, x, y, color);
    }
}

/// Draws a microphone glyph in the top-left region.
fn draw_mic(canvas: &mut [u8], color: Rgba) {
    fill_rect(canvas, 7, 8, 3, 3, color);
    fill_rect(canvas, 6, 9, 4, 7, color);
    fill_rect(canvas, 7, 8, 8, 8, color);
    fill_rect(canvas, 5, 5, 6, 9, color);
    fill_rect(canvas, 10, 10, 6, 9, color);
    fill_rect(canvas, 5, 10, 10, 10, color);
    fill_rect(canvas, 7, 8, 11, 12, color);
    fill_rect(canvas, 5, 10, 13, 13, color);
}

/// Overlays a red `X` over the glyph region to signal mute.
fn draw_mute_mark(canvas: &mut [u8]) {
    for offset in 0..=8 {
        set_px(canvas, 4 + offset, 4 + offset, RED);
        set_px(canvas, 5 + offset, 4 + offset, RED);
        set_px(canvas, 12 - offset, 4 + offset, RED);
        set_px(canvas, 12 - offset, 5 + offset, RED);
    }
}

/// Draws a device-mix knob: two side-by-side meters, a headset glyph with a
/// balance tick, and an `L` / `50` / `R` readout.
fn draw_mix(canvas: &mut [u8], balance: Balance, left_gain: Volume, right_gain: Volume) {
    draw_meter(canvas, 19, 23, 2, 29, left_gain.percent(), CYAN);
    draw_meter(canvas, 26, 29, 2, 29, right_gain.percent(), AMBER);

    draw_headset(canvas, FOREGROUND);
    draw_balance_tick(canvas, balance);

    let offset = balance.as_f32();
    let (text, color) = if offset < -0.005 {
        ("L", CYAN)
    } else if offset > 0.005 {
        ("R", AMBER)
    } else {
        ("50", FOREGROUND)
    };
    draw_text(canvas, 2, 18, text, color);
}

/// Draws a headset glyph in the top-left region.
fn draw_headset(canvas: &mut [u8], color: Rgba) {
    fill_rect(canvas, 7, 10, 3, 3, color);
    set_px(canvas, 6, 4, color);
    set_px(canvas, 11, 4, color);
    fill_rect(canvas, 5, 5, 5, 7, color);
    fill_rect(canvas, 12, 12, 5, 7, color);
    fill_rect(canvas, 4, 5, 8, 10, color);
    fill_rect(canvas, 12, 13, 8, 10, color);
}

/// Draws a horizontal balance indicator with a moving tick.
#[allow(clippy::cast_possible_truncation)]
fn draw_balance_tick(canvas: &mut [u8], balance: Balance) {
    fill_rect(canvas, 2, 16, 12, 12, DIM);
    set_px(canvas, 2, 11, DIM);
    set_px(canvas, 2, 13, DIM);
    set_px(canvas, 16, 11, DIM);
    set_px(canvas, 16, 13, DIM);

    // `balance` is finite and within `[-1.0, 1.0]`, so this stays in `2..=16`.
    let offset = (balance.as_f32() * 7.0).round() as i32;
    let center = 9 + offset;
    fill_rect(canvas, center - 1, center, 10, 13, FOREGROUND);
}

/// Draws a minimalist dial for unassigned knobs, tinted per physical knob.
fn draw_dial(canvas: &mut [u8], knob: KnobId) {
    let accent = match knob {
        KnobId::Q11Left => CYAN,
        KnobId::Q11Right => AMBER,
        KnobId::Q0 => VIOLET,
    };

    for y in 5..=27 {
        for x in 5..=27 {
            let dx = x - 16;
            let dy = y - 16;
            let distance = dx * dx + dy * dy;
            if (64..=100).contains(&distance) {
                set_px(canvas, x, y, FOREGROUND);
            }
        }
    }

    fill_rect(canvas, 16, 16, 8, 15, accent);
    fill_rect(canvas, 15, 17, 16, 17, FOREGROUND);
}

/// Draws `text` using a crisp 5×7 bitmap font starting at `(x, y)`.
fn draw_text(canvas: &mut [u8], x: i32, y: i32, text: &str, color: Rgba) {
    let mut cursor = x;
    for ch in text.chars() {
        if let Some(rows) = glyph(ch) {
            for row in 0..7_u8 {
                let bits = rows[usize::from(row)];
                let py = y + i32::from(row);
                for col in 0..5_u8 {
                    let mask = 1_u8 << (4 - col);
                    if bits & mask != 0 {
                        set_px(canvas, cursor + i32::from(col), py, color);
                    }
                }
            }
        }
        cursor += 6;
    }
}

/// Returns the 5×7 bitmap rows for a supported character.
fn glyph(ch: char) -> Option<[u8; 7]> {
    let rows = match ch {
        '0' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        _ => return None,
    };
    Some(rows)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{TRAY_ICON_SIZE, render_knob_icon};
    use crate::engine::KnobState;
    use crate::model::{Balance, DeviceDirection, KnobId, Volume};

    fn volume_state(percent: f32, muted: bool) -> KnobState {
        KnobState::Volume {
            volume: Volume::clamped(percent / 100.0),
            muted,
        }
    }

    fn mix_state(balance: f32) -> KnobState {
        KnobState::DeviceMix {
            balance: Balance::clamped(balance),
            left_gain: Volume::clamped(1.0 - balance.max(0.0)),
            right_gain: Volume::clamped(1.0 + balance.min(0.0)),
        }
    }

    fn has_visible_pixels(icon: &[u8]) -> bool {
        icon.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0)
    }

    #[test]
    fn rendered_icons_have_the_expected_length() {
        let expected = usize::try_from(TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4).unwrap();
        assert_eq!(expected, 4096);

        for state in [
            volume_state(50.0, false),
            volume_state(50.0, true),
            mix_state(0.0),
            KnobState::Unassigned,
        ] {
            let icon = render_knob_icon(KnobId::Q11Left, state, Some(DeviceDirection::Render));
            assert_eq!(icon.len(), expected);
            assert!(has_visible_pixels(&icon));
        }
    }

    #[test]
    fn different_volumes_produce_different_bitmaps() {
        let zero = render_knob_icon(
            KnobId::Q11Left,
            volume_state(0.0, false),
            Some(DeviceDirection::Render),
        );
        let half = render_knob_icon(
            KnobId::Q11Left,
            volume_state(50.0, false),
            Some(DeviceDirection::Render),
        );
        let full = render_knob_icon(
            KnobId::Q11Left,
            volume_state(100.0, false),
            Some(DeviceDirection::Render),
        );

        assert_ne!(zero, half);
        assert_ne!(half, full);
        assert_ne!(zero, full);
    }

    #[test]
    fn mute_changes_the_volume_bitmap() {
        let muted = render_knob_icon(
            KnobId::Q0,
            volume_state(70.0, true),
            Some(DeviceDirection::Capture),
        );
        let unmuted = render_knob_icon(
            KnobId::Q0,
            volume_state(70.0, false),
            Some(DeviceDirection::Capture),
        );

        assert_ne!(muted, unmuted);
        assert!(has_visible_pixels(&muted));
    }

    #[test]
    fn render_and_capture_directions_differ() {
        let render = render_knob_icon(
            KnobId::Q11Left,
            volume_state(60.0, false),
            Some(DeviceDirection::Render),
        );
        let capture = render_knob_icon(
            KnobId::Q11Left,
            volume_state(60.0, false),
            Some(DeviceDirection::Capture),
        );

        assert_ne!(render, capture);
    }

    #[test]
    fn mix_balance_left_center_and_right_differ() {
        let left = render_knob_icon(KnobId::Q11Right, mix_state(-0.75), None);
        let center = render_knob_icon(KnobId::Q11Right, mix_state(0.0), None);
        let right = render_knob_icon(KnobId::Q11Right, mix_state(0.75), None);

        assert_ne!(left, center);
        assert_ne!(center, right);
        assert_ne!(left, right);
    }

    #[test]
    fn unassigned_knobs_render_a_distinct_dial_per_knob() {
        let left = render_knob_icon(KnobId::Q11Left, KnobState::Unassigned, None);
        let right = render_knob_icon(KnobId::Q11Right, KnobState::Unassigned, None);
        let q0 = render_knob_icon(KnobId::Q0, KnobState::Unassigned, None);

        assert!(has_visible_pixels(&left));
        assert_ne!(left, right);
        assert_ne!(right, q0);
        assert_ne!(left, q0);
    }
}
