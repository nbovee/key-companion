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
//! Run `cargo run -p key-companion -- preview-icons` to write a PNG contact
//! sheet showing every knob state at 16px (real taskbar scale), 32px, and
//! zoomed 4× so you can tweak icons and inspect them immediately.

#![allow(
    clippy::unreadable_literal,
    clippy::too_many_arguments,
    clippy::many_single_char_names
)]

use std::f32::consts::PI;

use crate::engine::KnobState;
use crate::model::{Balance, DeviceDirection, KnobId, Volume};

/// Width and height of a rendered tray icon, in pixels.
pub const TRAY_ICON_SIZE: u32 = 32;

// ============================================================================
// 1. Palette — tweak colors here
// ============================================================================

/// An RGBA color with 8 bits per channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub [u8; 4]);

impl Color {
    /// Creates an opaque color from `0xRRGGBB`.
    #[must_use]
    pub const fn rgb(hex: u32) -> Self {
        Self([
            ((hex >> 16) & 0xFF) as u8,
            ((hex >> 8) & 0xFF) as u8,
            (hex & 0xFF) as u8,
            255,
        ])
    }

    /// Creates a translucent color from `0xRRGGBB` and an alpha in `0..=255`.
    #[must_use]
    pub const fn rgba(hex: u32, alpha: u8) -> Self {
        Self([
            ((hex >> 16) & 0xFF) as u8,
            ((hex >> 8) & 0xFF) as u8,
            (hex & 0xFF) as u8,
            alpha,
        ])
    }

    /// Returns this color with a scaled alpha in `[0.0, 1.0]`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn with_alpha_scale(self, scale: f32) -> Self {
        let a = (f32::from(self.0[3]) * scale.clamp(0.0, 1.0)).round() as u8;
        Self([self.0[0], self.0[1], self.0[2], a])
    }
}

const BACKDROP: Color = Color::rgba(0x14171F, 240);
const BORDER: Color = Color::rgba(0x525B6D, 220);
const TRACK: Color = Color::rgb(0x2D3340);
const DIM: Color = Color::rgb(0x8892A4);
const FOREGROUND: Color = Color::rgb(0xEEF2F8);
const CYAN: Color = Color::rgb(0x00B8FF);
const VIOLET: Color = Color::rgb(0xB17BFF);
const AMBER: Color = Color::rgb(0xFFA928);
const RED: Color = Color::rgb(0xF24B4B);

/// Palette mapping ASCII characters in a [`Sprite`] to colors.
///
/// - `.` or space: transparent
/// - `#`: `primary`
/// - `+`: `accent`
/// - `-`: `dim`
/// - `!`: `alert`
#[derive(Debug, Clone, Copy)]
pub struct SpritePalette {
    /// Color for `#`.
    pub primary: Color,
    /// Color for `+`.
    pub accent: Color,
    /// Color for `-`.
    pub dim: Color,
    /// Color for `!`.
    pub alert: Color,
}

impl SpritePalette {
    /// Creates a single-color palette where `#` and `+` use `primary`.
    #[must_use]
    pub const fn mono(primary: Color) -> Self {
        Self {
            primary,
            accent: primary,
            dim: DIM,
            alert: RED,
        }
    }

    /// Creates a two-tone palette for `#` (`primary`) and `+` (`accent`).
    #[must_use]
    pub const fn duo(primary: Color, accent: Color) -> Self {
        Self {
            primary,
            accent,
            dim: DIM,
            alert: RED,
        }
    }

    const fn resolve(self, ch: char) -> Option<Color> {
        match ch {
            '#' => Some(self.primary),
            '+' => Some(self.accent),
            '-' => Some(self.dim),
            '!' => Some(self.alert),
            _ => None,
        }
    }
}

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
    let s = size as f32;
    let c = s * 0.5;

    // Rounded badge backdrop.
    let pad = (s * 0.04).max(0.5);
    let radius = s * 0.24;
    canvas.rounded_rect(
        pad,
        pad,
        s - pad * 2.0,
        s - pad * 2.0,
        radius,
        Color::rgb(0x14171F),
    );
    canvas.rounded_rect_border(
        pad,
        pad,
        s - pad * 2.0,
        s - pad * 2.0,
        radius,
        (s * 0.035).max(1.0),
        Color::rgb(0x3B4457),
    );

    // Outer 270-degree rotary ring: dark track + cyan/amber split accent.
    let outer_r = s * 0.39;
    let inner_r = s * 0.285;
    canvas.arc(c, c, inner_r, outer_r, -135.0, 270.0, TRACK);
    canvas.arc(c, c, inner_r, outer_r, -135.0, 160.0, CYAN);
    canvas.arc(c, c, inner_r, outer_r, 52.0, 83.0, AMBER);

    // Inner physical rotary knob cap + pointer notch.
    canvas.circle(c, c, s * 0.22, Color::rgb(0x232836));
    canvas.circle_border(c, c, s * 0.22, (s * 0.025).max(0.8), Color::rgb(0x636E85));
    canvas.line(
        c,
        c - s * 0.05,
        c + s * 0.09,
        c - s * 0.14,
        (s * 0.065).max(1.5),
        FOREGROUND,
    );

    canvas.into_rgba()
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

    let offset = balance.as_f32();
    let thumb_x = 16.0 + offset * 8.0;
    let thumb_color = if offset < -0.005 {
        CYAN
    } else if offset > 0.005 {
        AMBER
    } else {
        FOREGROUND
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

// ============================================================================
// 5. Reusable Drawing Primitives (`Canvas`)
// ============================================================================

/// A square RGBA pixel buffer with smooth anti-aliased primitives and ASCII
/// sprite blitting.
#[derive(Debug, Clone)]
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    /// Creates a transparent `size × size` canvas.
    #[must_use]
    pub fn new(size: u32) -> Self {
        Self::with_dimensions(size, size)
    }

    /// Creates a transparent `width × height` canvas.
    #[must_use]
    pub fn with_dimensions(width: u32, height: u32) -> Self {
        let w = width as usize;
        let h = height as usize;
        Self {
            width: w,
            height: h,
            pixels: vec![0u8; w * h * 4],
        }
    }

    /// Returns the canvas width in pixels.
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Returns the canvas height in pixels.
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    fn width_i32(&self) -> i32 {
        i32::try_from(self.width).unwrap_or(i32::MAX)
    }

    fn height_i32(&self) -> i32 {
        i32::try_from(self.height).unwrap_or(i32::MAX)
    }

    /// Consumes the canvas and returns its raw row-major RGBA bytes.
    #[must_use]
    pub fn into_rgba(self) -> Vec<u8> {
        self.pixels
    }

    /// Borrows the raw row-major RGBA bytes.
    #[must_use]
    pub fn as_rgba(&self) -> &[u8] {
        &self.pixels
    }

    /// Alpha-blends `color` over pixel `(x, y)` using standard source-over.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn blend_px(&mut self, x: i32, y: i32, color: Color) {
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x >= self.width || y >= self.height || color.0[3] == 0 {
            return;
        }

        let offset = (y * self.width + x) * 4;
        if color.0[3] == 255 {
            self.pixels[offset..offset + 4].copy_from_slice(&color.0);
            return;
        }

        let sa = f32::from(color.0[3]) / 255.0;
        let da = f32::from(self.pixels[offset + 3]) / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            return;
        }

        for channel in 0..3 {
            let src = f32::from(color.0[channel]) / 255.0;
            let dst = f32::from(self.pixels[offset + channel]) / 255.0;
            let out = (src * sa + dst * da * (1.0 - sa)) / out_a;
            self.pixels[offset + channel] = (out.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        self.pixels[offset + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    /// Fills a rectangle (supports fractional coordinates with crisp AA).
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let x0 = (x.floor() as i32).max(0);
        let y0 = (y.floor() as i32).max(0);
        let x1 = ((x + w).ceil() as i32).min(self.width_i32());
        let y1 = ((y + h).ceil() as i32).min(self.height_i32());

        for py in y0..y1 {
            let cy = ((py as f32 + 1.0).min(y + h) - (py as f32).max(y)).clamp(0.0, 1.0);
            for px in x0..x1 {
                let cx = ((px as f32 + 1.0).min(x + w) - (px as f32).max(x)).clamp(0.0, 1.0);
                let cov = cx * cy;
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Fills an anti-aliased rounded rectangle.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;

        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.width_i32());
        let y1 = ((y + h).ceil() as i32 + 1).min(self.height_i32());

        for py in y0..y1 {
            for px in x0..x1 {
                let d = sdf_rounded_box(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, hx, hy, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Strokes an inner anti-aliased border on a rounded rectangle.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn rounded_rect_border(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: Color,
    ) {
        let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5 - r;
        let hy = h * 0.5 - r;

        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.width_i32());
        let y1 = ((y + h).ceil() as i32 + 1).min(self.height_i32());

        for py in y0..y1 {
            for px in x0..x1 {
                let d = sdf_rounded_box(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, hx, hy, r);
                // Inside outer edge (`d <= 0`) and outside inner edge (`d >= -thickness`).
                let outer = (0.5 - d).clamp(0.0, 1.0);
                let inner = (0.5 + d + thickness).clamp(0.0, 1.0);
                let cov = outer.min(inner);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Fills an anti-aliased circle.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        let x0 = ((cx - radius).floor() as i32 - 1).max(0);
        let y0 = ((cy - radius).floor() as i32 - 1).max(0);
        let x1 = ((cx + radius).ceil() as i32 + 1).min(self.width_i32());
        let y1 = ((cy + radius).ceil() as i32 + 1).min(self.height_i32());

        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = dx.hypot(dy) - radius;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Strokes an anti-aliased circle outline.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn circle_border(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, color: Color) {
        let half = thickness * 0.5;
        let bound = radius + half;
        let x0 = ((cx - bound).floor() as i32 - 1).max(0);
        let y0 = ((cy - bound).floor() as i32 - 1).max(0);
        let x1 = ((cx + bound).ceil() as i32 + 1).min(self.width_i32());
        let y1 = ((cy + bound).ceil() as i32 + 1).min(self.height_i32());

        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = (dx.hypot(dy) - radius).abs() - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Draws an anti-aliased circular arc with rounded endcaps.
    ///
    /// Angles are in degrees, where `0.0` is 12 o'clock (straight up) and
    /// positive values sweep clockwise. `sweep_deg` must be positive.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn arc(
        &mut self,
        cx: f32,
        cy: f32,
        inner_r: f32,
        outer_r: f32,
        start_deg: f32,
        sweep_deg: f32,
        color: Color,
    ) {
        if sweep_deg <= 0.0 || outer_r <= inner_r {
            return;
        }
        let sweep = sweep_deg.min(360.0);
        let mid_r = f32::midpoint(inner_r, outer_r);
        let cap_r = (outer_r - inner_r) * 0.5;

        let start_rad = start_deg.to_radians();
        let end_rad = (start_deg + sweep).to_radians();
        let cap0 = (cx + mid_r * start_rad.sin(), cy - mid_r * start_rad.cos());
        let cap1 = (cx + mid_r * end_rad.sin(), cy - mid_r * end_rad.cos());

        let x0 = ((cx - outer_r).floor() as i32 - 1).max(0);
        let y0 = ((cy - outer_r).floor() as i32 - 1).max(0);
        let x1 = ((cx + outer_r).ceil() as i32 + 1).min(self.width_i32());
        let y1 = ((cy + outer_r).ceil() as i32 + 1).min(self.height_i32());

        for py in y0..y1 {
            for px in x0..x1 {
                let x = px as f32 + 0.5;
                let y = py as f32 + 0.5;
                let dx = x - cx;
                let dy = y - cy;
                let dist = dx.hypot(dy);

                // Angle in degrees where 0° is 12 o'clock, increasing clockwise.
                let angle_deg = dx.atan2(-dy) * (180.0 / PI);
                let rel = (angle_deg - start_deg).rem_euclid(360.0);

                let sdf = if rel <= sweep || sweep >= 360.0 {
                    (dist - mid_r).abs() - cap_r
                } else {
                    let d0 = (x - cap0.0).hypot(y - cap0.1) - cap_r;
                    let d1 = (x - cap1.0).hypot(y - cap1.1) - cap_r;
                    d0.min(d1)
                };

                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Draws an anti-aliased line segment with rounded endcaps.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color) {
        let half = width * 0.5;
        let min_x = (x0.min(x1) - half).floor() as i32 - 1;
        let min_y = (y0.min(y1) - half).floor() as i32 - 1;
        let max_x = (x0.max(x1) + half).ceil() as i32 + 1;
        let max_y = (y0.max(y1) + half).ceil() as i32 + 1;

        let bx0 = min_x.max(0);
        let by0 = min_y.max(0);
        let bx1 = max_x.min(self.width_i32());
        let by1 = max_y.min(self.height_i32());

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;

        for py in by0..by1 {
            for px in bx0..bx1 {
                let x = px as f32 + 0.5;
                let y = py as f32 + 0.5;
                let t = if len_sq > 1e-6 {
                    (((x - x0) * vx + (y - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let proj_x = x0 + vx * t;
                let proj_y = y0 + vy * t;
                let d = (x - proj_x).hypot(y - proj_y) - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color.with_alpha_scale(cov));
                }
            }
        }
    }

    /// Draws a rounded vertical meter bar (`fraction` in `0.0..=1.0`, growing upward).
    #[allow(clippy::too_many_arguments)]
    pub fn vbar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fraction: f32,
        track: Color,
        fill: Color,
    ) {
        self.rounded_rect(x, y, w, h, radius, track);
        let fill_h = (h * fraction.clamp(0.0, 1.0)).clamp(0.0, h);
        if fill_h >= 0.5 {
            self.rounded_rect(
                x,
                y + (h - fill_h),
                w,
                fill_h,
                radius.min(fill_h * 0.5),
                fill,
            );
        }
    }

    /// Draws a rounded horizontal meter bar (`fraction` in `0.0..=1.0`, growing right).
    #[allow(clippy::too_many_arguments)]
    pub fn hbar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fraction: f32,
        track: Color,
        fill: Color,
    ) {
        self.rounded_rect(x, y, w, h, radius, track);
        let fill_w = (w * fraction.clamp(0.0, 1.0)).clamp(0.0, w);
        if fill_w >= 0.5 {
            self.rounded_rect(x, y, fill_w, h, radius.min(fill_w * 0.5), fill);
        }
    }

    /// Blits an ASCII-art sprite with its top-left corner at `(x, y)`.
    pub fn draw_sprite(&mut self, x: i32, y: i32, rows: &[&str], palette: SpritePalette) {
        for (row_idx, row) in rows.iter().enumerate() {
            let Ok(ry) = i32::try_from(row_idx) else {
                continue;
            };
            for (col_idx, ch) in row.chars().enumerate() {
                let Ok(cx) = i32::try_from(col_idx) else {
                    continue;
                };
                if let Some(color) = palette.resolve(ch) {
                    self.blend_px(x + cx, y + ry, color);
                }
            }
        }
    }

    /// Blits an ASCII-art sprite centered around `(cx, cy)`.
    pub fn draw_sprite_centered(
        &mut self,
        cx: i32,
        cy: i32,
        rows: &[&str],
        palette: SpritePalette,
    ) {
        let h = i32::try_from(rows.len()).unwrap_or(0);
        let w = i32::try_from(
            rows.iter()
                .map(|row| row.chars().count())
                .max()
                .unwrap_or(0),
        )
        .unwrap_or(0);
        self.draw_sprite(cx - w / 2, cy - h / 2, rows, palette);
    }

    /// Blits another RGBA buffer onto this canvas at `(dst_x, dst_y)`, scaled
    /// by integer factor `scale >= 1` using nearest-neighbor (great for preview sheets).
    pub fn blit_scaled(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_w: u32,
        src_h: u32,
        src_rgba: &[u8],
        scale: u32,
    ) {
        let scale = scale.max(1);
        for sy in 0..src_h {
            for sx in 0..src_w {
                let idx = ((sy * src_w + sx) * 4) as usize;
                let Some(px) = src_rgba.get(idx..idx + 4) else {
                    continue;
                };
                let color = Color([px[0], px[1], px[2], px[3]]);
                for dy in 0..scale {
                    for dx in 0..scale {
                        let tx = dst_x + i32::try_from(sx * scale + dx).unwrap_or(0);
                        let ty = dst_y + i32::try_from(sy * scale + dy).unwrap_or(0);
                        self.blend_px(tx, ty, color);
                    }
                }
            }
        }
    }

    /// Blits a `32×32` RGBA icon downsampled 2×2 into `16×16` using box filtering,
    /// matching how Windows renders a 32px tray icon at 100% DPI.
    #[allow(clippy::cast_possible_truncation)]
    pub fn blit_downsampled_half(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_size: u32,
        src_rgba: &[u8],
    ) {
        let out_size = src_size / 2;
        for oy in 0..out_size {
            for ox in 0..out_size {
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut a = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = ox * 2 + dx;
                        let sy = oy * 2 + dy;
                        let idx = ((sy * src_size + sx) * 4) as usize;
                        if let Some(px) = src_rgba.get(idx..idx + 4) {
                            let pa = u32::from(px[3]);
                            r += u32::from(px[0]) * pa;
                            g += u32::from(px[1]) * pa;
                            b += u32::from(px[2]) * pa;
                            a += pa;
                        }
                    }
                }
                if a > 0 {
                    let avg_a = ((a + 2) / 4).min(255) as u8;
                    let avg_r = ((r + a / 2) / a).min(255) as u8;
                    let avg_g = ((g + a / 2) / a).min(255) as u8;
                    let avg_b = ((b + a / 2) / a).min(255) as u8;
                    self.blend_px(
                        dst_x + i32::try_from(ox).unwrap_or(0),
                        dst_y + i32::try_from(oy).unwrap_or(0),
                        Color([avg_r, avg_g, avg_b, avg_a]),
                    );
                }
            }
        }
    }
}

/// Signed distance function for a box centered at the origin with corner radius `r`.
fn sdf_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx;
    let qy = py.abs() - hy;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

// ============================================================================
// 6. Preview Contact Sheet + Zero-Dependency PNG & ICO Encoders
// ============================================================================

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

/// Encodes an RGBA image (`width * height * 4` bytes) as a valid uncompressed
/// PNG file without any external image crates.
#[must_use]
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // Standard 8-byte PNG signature.
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    // IHDR: width, height, 8-bit depth, RGBA (color type 6), deflate/filter/no interlace.
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);

    // Raw filtered scanlines (filter byte 0 = None per row).
    let row_bytes = (width as usize) * 4;
    let mut raw = Vec::with_capacity((height as usize) * (row_bytes + 1));
    for y in 0..(height as usize) {
        raw.push(0);
        let start = y * row_bytes;
        let end = start + row_bytes;
        if let Some(row) = rgba.get(start..end) {
            raw.extend_from_slice(row);
        } else {
            raw.resize(raw.len() + row_bytes, 0);
        }
    }

    let zlib = zlib_store(&raw);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    out
}

/// Encodes one or more square RGBA frames `(size, rgba)` as a Windows `.ico`
/// file using PNG-compressed icon directory entries (supported since Windows Vista).
#[must_use]
pub fn encode_ico(frames: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let pngs: Vec<(u32, Vec<u8>)> = frames
        .iter()
        .map(|(size, rgba)| (*size, encode_png_rgba(*size, *size, rgba)))
        .collect();

    let count = u16::try_from(pngs.len()).unwrap_or(0);
    let mut out = Vec::new();
    // ICONDIR header: reserved=0, type=1 (ICO), count.
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + u32::from(count) * 16;
    for (size, png) in &pngs {
        // In ICO directory entries, 256px is encoded as byte `0`.
        let dim = if *size >= 256 {
            0u8
        } else {
            u8::try_from(*size).unwrap_or(0)
        };
        let bytes_len = u32::try_from(png.len()).unwrap_or(0);
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&bytes_len.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset = offset.saturating_add(bytes_len);
    }

    for (_, png) in &pngs {
        out.extend_from_slice(png);
    }
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(kind, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    // Zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (no dict, FCHECK).
    out.extend_from_slice(&[0x78, 0x01]);

    let chunks = data.chunks(65_535);
    let total = chunks.len().max(1);
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        for (index, chunk) in chunks.enumerate() {
            let is_last = index + 1 == total;
            out.push(u8::from(is_last));
            let len = u16::try_from(chunk.len()).unwrap_or(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    let adler = adler32(data);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn crc32(kind: [u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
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
