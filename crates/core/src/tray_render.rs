//! Pure, dependency-free icon renderer and small pixel/vector drawing DSL.
//!
//! Everything you need to iterate on tray and app icons lives at the top of
//! this file:
//!
//! 1. **Palette** (`Color::rgb(0xRRGGBB)`) — tweak theme colors in one place.
//! 2. **ASCII sprites** (`SPEAKER_SPRITE`, `MIC_SPRITE`, ...) — edit glyphs
//!    visually right in the source file (`.` = transparent, `#` = foreground,
//!    `+` = accent, `-` = muted/dim, `!` = alert).
//! 3. **Icon recipes** (`draw_volume`, `draw_mix`, `draw_dial`) — declarative
//!    high-level primitives (`rounded_rect`, `arc`, `vbar`, `line`, `sprite`)
//!    with smooth anti-aliased edges and Porter-Duff alpha blending.
//!
//! The generic RGBA rasterizer and zero-dependency PNG/ICO encoders live in the
//! [`canvas`] and [`codec`] submodules and are re-exported here.
//!
//! Run `cargo run -p key-companion -- preview-icons` to write a PNG contact
//! sheet showing every knob state at 16px (real taskbar scale), 32px, and
//! zoomed 4× so you can tweak icons and inspect them immediately.

#![allow(clippy::unreadable_literal)]

mod canvas;
mod codec;

pub use canvas::{Canvas, Color, SpritePalette};
pub use codec::{encode_ico, encode_png_rgba};

use crate::engine::KnobState;
use crate::model::{Balance, BalanceSide, DeviceDirection, KnobId, Volume};

/// Width and height of a rendered tray icon, in pixels.
pub const TRAY_ICON_SIZE: u32 = 32;

// ============================================================================
// 1. Palette — tweak colors here
// ============================================================================

const BACKDROP: Color = Color::rgba(0x14171F, 240);
const BORDER: Color = Color::rgba(0x525B6D, 220);
const TRACK: Color = Color::rgb(0x2D3340);
const DIM: Color = Color::rgb(0x8892A4);
const FOREGROUND: Color = Color::rgb(0xEEF2F8);
const CYAN: Color = Color::rgb(0x00B8FF);
const VIOLET: Color = Color::rgb(0xB17BFF);
const AMBER: Color = Color::rgb(0xFFA928);
const RED: Color = Color::rgb(0xF24B4B);

// ============================================================================
// 2. ASCII Sprites — edit glyphs visually here
// ============================================================================

/// Speaker glyph (11×11), centered inside the rotary volume ring.
const SPEAKER_SPRITE: &[&str] = &[
    ".....##....",
    "....###....",
    "...####.+..",
    ".######..+.",
    ".######..+.",
    ".######..+.",
    ".######..+.",
    ".######..+.",
    "...####.+..",
    "....###....",
    ".....##....",
];

/// Speaker glyph without waves (for 0% or muted states).
const SPEAKER_QUIET_SPRITE: &[&str] = &[
    ".....##....",
    "....###....",
    "...####....",
    ".######....",
    ".######....",
    ".######....",
    ".######....",
    ".######....",
    "...####....",
    "....###....",
    ".....##....",
];

/// Microphone glyph (9×12), centered inside the rotary capture ring.
const MIC_SPRITE: &[&str] = &[
    "...###...",
    "..#####..",
    "..#####..",
    "..#####..",
    "..#####..",
    "#..###..#",
    "#.#####.#",
    ".#######.",
    "..#####..",
    "....#....",
    "....#....",
    "..#####..",
];

// ============================================================================
// 3. Public Icon Entry Points
// ============================================================================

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
    let mut canvas = Canvas::new(TRAY_ICON_SIZE);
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
    canvas.into_rgba()
}

/// Renders the square Key Companion application icon at any `size` (e.g. 16,
/// 32, 48, 256) for `.ico` packaging and window chrome.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn render_app_icon(size: u32) -> Vec<u8> {
    let size = size.max(1);
    let mut canvas = Canvas::new(size);
    let dim = size as f32;
    let center = dim * 0.5;

    // Rounded badge backdrop.
    let pad = (dim * 0.04).max(0.5);
    let radius = dim * 0.24;
    canvas.rounded_rect(
        pad,
        pad,
        dim - pad * 2.0,
        dim - pad * 2.0,
        radius,
        Color::rgb(0x14171F),
    );
    canvas.rounded_rect_border(
        pad,
        pad,
        dim - pad * 2.0,
        dim - pad * 2.0,
        radius,
        (dim * 0.035).max(1.0),
        Color::rgb(0x3B4457),
    );

    // Outer 270-degree rotary ring: dark track + cyan/amber split accent.
    let outer_r = dim * 0.39;
    let inner_r = dim * 0.285;
    canvas.arc(center, center, inner_r, outer_r, -135.0, 270.0, TRACK);
    canvas.arc(center, center, inner_r, outer_r, -135.0, 160.0, CYAN);
    canvas.arc(center, center, inner_r, outer_r, 52.0, 83.0, AMBER);

    // Inner physical rotary knob cap + pointer notch.
    canvas.circle(center, center, dim * 0.22, Color::rgb(0x232836));
    canvas.circle_border(
        center,
        center,
        dim * 0.22,
        (dim * 0.025).max(0.8),
        Color::rgb(0x636E85),
    );
    canvas.line(
        center,
        center - dim * 0.05,
        center + dim * 0.09,
        center - dim * 0.14,
        (dim * 0.065).max(1.5),
        FOREGROUND,
    );

    canvas.into_rgba()
}

/// Renders a PNG-ready contact sheet showing representative icon states on
/// dark and light taskbar strips at 16px (real 100% DPI), 32px (200% DPI),
/// and 4× zoomed (`128px`) so icon changes can be inspected at a glance.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn render_icon_preview_sheet() -> (u32, u32, Vec<u8>) {
    let samples: Vec<Vec<u8>> = vec![
        render_knob_icon(
            KnobId::Q11Left,
            KnobState::Volume {
                volume: Volume::clamped(0.75),
                muted: false,
            },
            Some(DeviceDirection::Render),
        ),
        render_knob_icon(
            KnobId::Q11Left,
            KnobState::Volume {
                volume: Volume::clamped(0.75),
                muted: true,
            },
            Some(DeviceDirection::Render),
        ),
        render_knob_icon(
            KnobId::Q0,
            KnobState::Volume {
                volume: Volume::clamped(0.60),
                muted: false,
            },
            Some(DeviceDirection::Capture),
        ),
        render_knob_icon(
            KnobId::Q0,
            KnobState::Volume {
                volume: Volume::clamped(0.60),
                muted: true,
            },
            Some(DeviceDirection::Capture),
        ),
        render_knob_icon(
            KnobId::Q11Right,
            KnobState::DeviceMix {
                balance: Balance::clamped(-0.5),
                left_gain: Volume::clamped(0.8),
                right_gain: Volume::clamped(0.4),
            },
            None,
        ),
        render_knob_icon(
            KnobId::Q11Right,
            KnobState::DeviceMix {
                balance: Balance::CENTER,
                left_gain: Volume::clamped(0.8),
                right_gain: Volume::clamped(0.8),
            },
            None,
        ),
        render_knob_icon(
            KnobId::Q11Right,
            KnobState::DeviceMix {
                balance: Balance::clamped(0.6),
                left_gain: Volume::clamped(0.32),
                right_gain: Volume::clamped(0.8),
            },
            None,
        ),
        render_knob_icon(KnobId::Q11Left, KnobState::Unassigned, None),
        render_app_icon(TRAY_ICON_SIZE),
    ];

    let cols = u32::try_from(samples.len()).unwrap_or(1);
    let cell_w = 144_u32;
    let margin = 16_u32;
    let width = margin * 2 + cols * cell_w;
    let height = 276_u32;

    let mut canvas = Canvas::with_dimensions(width, height);
    // Dark canvas background.
    canvas.rect(0.0, 0.0, width as f32, height as f32, Color::rgb(0x181B22));
    // Simulated dark Windows taskbar strip (16px + 32px rows).
    canvas.rect(0.0, 12.0, width as f32, 36.0, Color::rgb(0x1E1E1E));
    // Simulated light Windows taskbar strip (16px + 32px rows).
    canvas.rect(0.0, 56.0, width as f32, 48.0, Color::rgb(0xE8ECEF));

    for (idx, icon) in samples.iter().enumerate() {
        let col = i32::try_from(idx).unwrap_or(0);
        let cell_x = i32::try_from(margin).unwrap_or(0) + col * i32::try_from(cell_w).unwrap_or(0);

        // Row 1: 16px on dark taskbar.
        canvas.blit_downsampled_half(cell_x + 64, 22, TRAY_ICON_SIZE, icon);
        // Row 2: 32px on light taskbar.
        canvas.blit_scaled(cell_x + 56, 64, TRAY_ICON_SIZE, TRAY_ICON_SIZE, icon, 1);
        // Row 3: 4x zoomed (128x128) for inspecting every pixel.
        canvas.blit_scaled(cell_x + 8, 124, TRAY_ICON_SIZE, TRAY_ICON_SIZE, icon, 4);
    }

    (width, height, canvas.into_rgba())
}

// ============================================================================
// 4. Icon Recipes — high-level, low-density 32x32 designs
// ============================================================================

/// Paints the subtle rounded badge shared by all tray icons.
fn draw_backdrop(canvas: &mut Canvas) {
    canvas.rounded_rect(1.0, 1.0, 30.0, 30.0, 7.0, BACKDROP);
    canvas.rounded_rect_border(1.0, 1.0, 30.0, 30.0, 7.0, 1.0, BORDER);
}

/// Volume knob: a clean 270° rotary ring gauge around a centered speaker or
/// microphone sprite, with a bold red slash when muted.
fn draw_volume(
    canvas: &mut Canvas,
    volume: Volume,
    muted: bool,
    direction: Option<DeviceDirection>,
) {
    let is_capture = matches!(direction, Some(DeviceDirection::Capture));
    let accent = if muted {
        RED
    } else if is_capture {
        VIOLET
    } else {
        CYAN
    };

    // 270° rotary arc from bottom-left (-135°) clockwise to bottom-right (+135°).
    let cx = 16.0;
    let cy = 16.0;
    canvas.arc(cx, cy, 10.6, 13.8, -135.0, 270.0, TRACK);

    let sweep = volume.as_f32() * 270.0;
    if sweep > 1.0 {
        let arc_color = if muted {
            RED.with_alpha_scale(0.55)
        } else {
            accent
        };
        canvas.arc(cx, cy, 10.6, 13.8, -135.0, sweep, arc_color);
    }

    // Centered speaker or mic glyph.
    let glyph_color = if muted { DIM } else { FOREGROUND };
    let palette = SpritePalette::duo(glyph_color, accent);
    let sprite = if is_capture {
        MIC_SPRITE
    } else if muted || volume.percent() == 0 {
        SPEAKER_QUIET_SPRITE
    } else {
        SPEAKER_SPRITE
    };
    canvas.draw_sprite_centered(16, 16, sprite, palette);

    // Bold diagonal mute slash.
    if muted {
        canvas.line(8.5, 23.5, 23.5, 8.5, 2.4, RED);
    }
}

/// Device-mix knob: two bold vertical gain pillars (Cyan left / Amber right)
/// with generous spacing and a clean balance indicator dot along the bottom.
fn draw_mix(canvas: &mut Canvas, balance: Balance, left_gain: Volume, right_gain: Volume) {
    // Left (Game / Console) and Right (Chat / Comms) level pillars.
    canvas.vbar(6.0, 5.0, 7.0, 17.0, 2.5, left_gain.as_f32(), TRACK, CYAN);
    canvas.vbar(19.0, 5.0, 7.0, 17.0, 2.5, right_gain.as_f32(), TRACK, AMBER);

    // Bottom balance track + sliding thumb.
    canvas.rounded_rect(6.0, 25.0, 20.0, 2.0, 1.0, TRACK);
    // Center reference notch.
    canvas.rect(15.5, 24.0, 1.0, 4.0, DIM);

    let thumb_x = 16.0 + balance.as_f32() * 8.0;
    let thumb_color = match balance.side() {
        BalanceSide::Left => CYAN,
        BalanceSide::Right => AMBER,
        BalanceSide::Center => FOREGROUND,
    };
    canvas.circle(thumb_x, 26.0, 2.4, thumb_color);
}

/// Minimalist rotary dial for unassigned knobs, tinted per physical knob.
fn draw_dial(canvas: &mut Canvas, knob: KnobId) {
    let accent = match knob {
        KnobId::Q11Left => CYAN,
        KnobId::Q11Right => AMBER,
        KnobId::Q0 => VIOLET,
    };
    canvas.arc(16.0, 16.0, 8.8, 11.4, -135.0, 270.0, FOREGROUND);
    canvas.circle(16.0, 16.0, 2.2, FOREGROUND);
    canvas.line(16.0, 16.0, 16.0, 8.2, 2.2, accent);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{
        Canvas, Color, SpritePalette, TRAY_ICON_SIZE, encode_ico, encode_png_rgba, render_app_icon,
        render_icon_preview_sheet, render_knob_icon,
    };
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

    #[test]
    fn ascii_sprites_paint_expected_pixels() {
        let mut canvas = Canvas::new(4);
        let sprite = ["#.", ".+"];
        let palette = SpritePalette::duo(Color::rgb(0xFF0000), Color::rgb(0x00FF00));
        canvas.draw_sprite(1, 1, &sprite, palette);
        let rgba = canvas.into_rgba();

        // (1, 1) -> red
        assert_eq!(&rgba[(4 + 1) * 4..(4 + 1) * 4 + 4], &[255, 0, 0, 255]);
        // (2, 1) -> transparent
        assert_eq!(&rgba[(4 + 2) * 4..(4 + 2) * 4 + 4], &[0, 0, 0, 0]);
        // (2, 2) -> green
        assert_eq!(&rgba[(8 + 2) * 4..(8 + 2) * 4 + 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn app_icon_and_encoders_produce_valid_headers() {
        let icon32 = render_app_icon(32);
        assert_eq!(icon32.len(), 32 * 32 * 4);
        assert!(has_visible_pixels(&icon32));

        let png = encode_png_rgba(32, 32, &icon32);
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");

        let ico = encode_ico(&[(16, render_app_icon(16)), (32, icon32)]);
        // ICO header: reserved=0, type=1, count=2
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 2, 0]);
    }

    #[test]
    fn preview_sheet_renders_non_empty_png() {
        let (w, h, rgba) = render_icon_preview_sheet();
        assert!(w > 0 && h > 0);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let png = encode_png_rgba(w, h, &rgba);
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }
}
