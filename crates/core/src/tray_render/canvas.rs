//! Pure-Rust RGBA pixel canvas with anti-aliased SDF primitives and ASCII
//! sprite blitting.

#![allow(clippy::too_many_arguments, clippy::many_single_char_names)]

use std::f32::consts::PI;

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

const DEFAULT_DIM: Color = Color::rgb(0x88_92A4);
const DEFAULT_ALERT: Color = Color::rgb(0xF2_4B4B);

/// Palette mapping ASCII characters in a sprite to colors.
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
            dim: DEFAULT_DIM,
            alert: DEFAULT_ALERT,
        }
    }

    /// Creates a two-tone palette for `#` (`primary`) and `+` (`accent`).
    #[must_use]
    pub const fn duo(primary: Color, accent: Color) -> Self {
        Self {
            primary,
            accent,
            dim: DEFAULT_DIM,
            alert: DEFAULT_ALERT,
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

/// An RGBA pixel buffer with smooth anti-aliased primitives and ASCII sprite
/// blitting.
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
        let Some(byte_len) = w.checked_mul(h).and_then(|pixels| pixels.checked_mul(4)) else {
            panic!("canvas dimensions {width}x{height} overflow buffer size");
        };
        Self {
            width: w,
            height: h,
            pixels: vec![0u8; byte_len],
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
        let src_w_usize = src_w as usize;
        for sy in 0..src_h {
            for sx in 0..src_w {
                let Some(idx) = (sy as usize)
                    .checked_mul(src_w_usize)
                    .and_then(|row| row.checked_add(sx as usize))
                    .and_then(|px| px.checked_mul(4))
                else {
                    continue;
                };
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

    /// Blits a square RGBA icon downsampled 2×2 using box filtering, matching
    /// how Windows renders a 32px tray icon at 100% DPI.
    #[allow(clippy::cast_possible_truncation)]
    pub fn blit_downsampled_half(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_size: u32,
        src_rgba: &[u8],
    ) {
        let out_size = src_size / 2;
        let stride = src_size as usize;
        for oy in 0..out_size {
            for ox in 0..out_size {
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut a = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let sx = (ox * 2 + dx) as usize;
                        let sy = (oy * 2 + dy) as usize;
                        let Some(idx) = sy
                            .checked_mul(stride)
                            .and_then(|row| row.checked_add(sx))
                            .and_then(|px| px.checked_mul(4))
                        else {
                            continue;
                        };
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
