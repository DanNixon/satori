use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use image::{GrayImage, Luma};
use imageproc::rect::Rect;
use jiff::{Timestamp, tz};
use std::f32::consts::TAU;

/// Neutral chroma value at the center of the background gradient cycle and
/// the chroma written underneath overlay ink so it stays white.
const NEUTRAL_CHROMA: u8 = 128;
/// Luma value of the frame background (black in limited range).
const BACKGROUND_LUMA: u8 = 16;
/// Luma value of the overlay text and dials (white in limited range).
const FOREGROUND_LUMA: u8 = 235;
/// Peak deviation of the background gradient chroma from neutral.
const CHROMA_AMPLITUDE: f32 = 100.0;
/// Length of the background gradient cycle in seconds; the pattern repeats
/// deterministically every this many seconds.
const GRADIENT_PERIOD_SECONDS: f32 = 15.0;

/// Embedded monospace font used to render the timestamp overlay.
const FONT_DATA: &[u8] = include_bytes!("../assets/DejaVuSansMono.ttf");

/// Title drawn at the top of every frame.
const TITLE: &str = "Satori - Simulated Camera";

/// Longest of the fixed timestamp lines, used to scale the font so the text
/// always fits between the frame margins.
const LONGEST_OVERLAY_LINE: &str = "RFC 3339: 2026-12-28T12:00:00.123Z";

/// Number of text lines drawn above the dials: title, git revision, stream
/// settings, UNIX timestamp, RFC 3339 timestamp and the custom `--text`
/// overlay.
const TEXT_LINE_COUNT: usize = 6;

/// Error returned when the frame renderer cannot be constructed.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("failed to load embedded font: {0}")]
    Font(#[source] ab_glyph::InvalidFont),
}

/// Pre-computed overlay geometry, scaled proportionally to the frame size.
#[derive(Clone, Copy, Debug)]
struct Layout {
    /// Region cleared and redrawn for the timestamp text each frame.
    text_region: Rect,
    /// Region cleared and redrawn for the dials and the QR code each frame.
    dial_region: Rect,
    /// Font size (em height in pixels) of the timestamp text.
    font_size: u32,
    /// Vertical distance between the two timestamp lines.
    line_height: u32,
    /// Y coordinate of the top of the first text line.
    text_top: u32,
    /// X coordinate of the left margin.
    margin: u32,
    /// Radius of each dial.
    dial_radius: u32,
    /// Plate the QR code is drawn on, left of the dials.
    qr_plate: Rect,
    /// Center of the seconds dial (one revolution per second).
    sec_dial_center: (i32, i32),
    /// Center of the minutes dial (one revolution per minute).
    min_dial_center: (i32, i32),
}

impl Layout {
    fn new(
        width: u32,
        height: u32,
        font: &FontRef<'static>,
        user_text: &str,
        settings: &str,
    ) -> Self {
        let margin = (height / 24).max(4);
        let available_width = width.saturating_sub(2 * margin);

        // Start from 1/12 of the frame height and shrink the font until every
        // overlay line fits.
        let fit_lines = [
            TITLE,
            &satori_common::version!(),
            LONGEST_OVERLAY_LINE,
            settings,
            user_text,
        ];
        let mut font_size = (height / 12).max(8);
        loop {
            let text_width = fit_lines
                .iter()
                .map(|line| measure_text(font, font_size, line))
                .max()
                .unwrap_or(0);
            if text_width <= available_width || font_size <= 8 {
                break;
            }
            font_size = (font_size * available_width / text_width).max(8);
        }
        // Render the text a bit smaller than the largest size that fits.
        font_size = (font_size * 7 / 8).max(8);

        let line_height = font_size * 6 / 5;
        let text_top = margin;
        let text_region = Rect::at(margin as i32, text_top as i32).of_size(
            available_width,
            TEXT_LINE_COUNT as u32 * line_height + font_size / 4,
        );

        // The QR code and the two dials sit side by side between the text
        // block and the bottom margin, capped at a quarter of the frame
        // height, centered as a group.
        let dial_gap = font_size;
        let dial_area_top = text_region.bottom() as u32 + 1 + font_size / 4;
        let dial_area_bottom = height.saturating_sub(margin);
        let dial_space = dial_area_bottom.saturating_sub(dial_area_top);
        let unit = dial_space
            .min(available_width.saturating_sub(2 * dial_gap) / 3)
            .min(height / 4)
            .max(8);
        let dial_radius = unit / 2;

        let group_width = 3 * unit + 2 * dial_gap;
        let group_left = margin + available_width.saturating_sub(group_width) / 2;
        let band_top = dial_area_top + dial_space.saturating_sub(unit) / 2;
        let band_cy = band_top as i32 + dial_radius as i32;
        let qr_plate = Rect::at(group_left as i32, band_top as i32).of_size(unit, unit);
        let sec_dial_center = (
            (group_left + unit + dial_gap) as i32 + dial_radius as i32,
            band_cy,
        );
        let min_dial_center = (
            (group_left + 2 * unit + 2 * dial_gap) as i32 + dial_radius as i32,
            band_cy,
        );

        let dial_region = Rect::at(margin as i32, band_top as i32).of_size(available_width, unit);

        Self {
            text_region,
            dial_region,
            font_size,
            line_height,
            text_top,
            margin,
            dial_radius,
            qr_plate,
            sec_dial_center,
            min_dial_center,
        }
    }
}

/// Measures the rendered width of `text` at `font_size` pixels.
fn measure_text(font: &FontRef<'static>, font_size: u32, text: &str) -> u32 {
    let scale = PxScale::from(font_size as f32);
    let scaled = font.as_scaled(scale);
    let mut width = 0.0;
    for c in text.chars() {
        width += scaled.h_advance(scaled.glyph_id(c));
    }
    width.ceil() as u32
}

/// Renders synthetic camera frames as `YUV420p` planes showing the current
/// time on two dials (one revolution per second and one revolution per
/// minute) and a scannable QR code encoding every displayed line as JSON,
/// over a colour gradient background that repeats every
/// [`GRADIENT_PERIOD_SECONDS`] seconds.
///
/// The Y plane is kept as an [`image::GrayImage`] so only the dynamic overlay
/// regions are cleared and redrawn each frame. The U/V planes are rewritten
/// each frame with the gradient, whose hue depends only on the column and on
/// the position within the gradient cycle. Overlay ink is drawn white: every
/// ink pixel also neutralizes the chroma beneath it, so the text and dials
/// stay white over any hue of the gradient.
#[derive(Debug)]
pub struct FrameRenderer {
    y_plane: GrayImage,
    u_plane: Vec<u8>,
    v_plane: Vec<u8>,
    font: FontRef<'static>,
    user_text: String,
    settings_line: String,
    /// QR modules for the on-screen information, rebuilt once per second.
    qr: Option<QrModules>,
    /// Unix second the cached [`QrModules`] were built for.
    qr_second: i64,
    layout: Layout,
}

impl FrameRenderer {
    /// Allocates the YUV420p planes and pre-computes the overlay layout for
    /// the given resolution, drawing `text` as a custom overlay line and
    /// `settings` as a stream-settings line.
    ///
    /// # Errors
    ///
    /// Returns an error if the embedded font cannot be loaded.
    pub fn new(width: u32, height: u32, text: &str, settings: &str) -> Result<Self, RenderError> {
        let font = FontRef::try_from_slice(FONT_DATA).map_err(RenderError::Font)?;
        let y_plane = GrayImage::from_raw(
            width,
            height,
            vec![BACKGROUND_LUMA; (width * height) as usize],
        )
        .expect("Y plane buffer size matches dimensions");
        let chroma_size = (width / 2) as usize * (height / 2) as usize;
        Ok(Self {
            y_plane,
            u_plane: vec![NEUTRAL_CHROMA; chroma_size],
            v_plane: vec![NEUTRAL_CHROMA; chroma_size],
            layout: Layout::new(width, height, &font, text, settings),
            font,
            user_text: text.to_owned(),
            settings_line: settings.to_owned(),
            qr: None,
            qr_second: i64::MIN,
        })
    }

    /// Renders one frame for `timestamp`, redrawing the timestamp text, the
    /// QR code, the two dials and the background colour gradient.
    pub fn render(&mut self, timestamp: Timestamp) {
        let layout = self.layout;

        let zoned = timestamp.to_zoned_datetime(tz::TimeZone::UTC);
        let unix_line = format!(
            "{}.{:03}",
            timestamp.as_second(),
            timestamp.subsec_millisecond()
        );
        let rfc3339_line = zoned.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let second = u32::from(zoned.second().max(0) as u8);

        // The QR payload only changes when the displayed second changes, so
        // the modules are rebuilt once per second and cached.
        let unix_second = timestamp.as_second();
        if self.qr_second != unix_second {
            let payload = self.qr_payload(timestamp);
            self.qr_second = unix_second;
            // Payload too long for any QR version simply skips the QR code;
            // the information is still drawn as overlay text.
            self.qr = qrcode::QrCode::with_error_correction_level(&payload, qrcode::EcLevel::L)
                .ok()
                .map(|code| QrModules {
                    size: code.width(),
                    dark: code
                        .to_colors()
                        .into_iter()
                        .map(|color| color == qrcode::Color::Dark)
                        .collect(),
                });
        }

        // Fraction of the current minute, driving the minutes dial, which
        // completes one revolution per minute.
        let minute_progress =
            (second as f32 + timestamp.subsec_millisecond() as f32 / 1000.0) / 60.0;
        // Fraction of the current second, driving the seconds dial, which
        // completes one revolution per second.
        let second_progress = timestamp.subsec_millisecond() as f32 / 1000.0;
        // Position within the background gradient cycle, which repeats every
        // [`GRADIENT_PERIOD_SECONDS`] seconds.
        let gradient_progress = (second as f32 + timestamp.subsec_millisecond() as f32 / 1000.0)
            / GRADIENT_PERIOD_SECONDS;

        self.update_chroma_planes(gradient_progress);

        // Clear the dynamic overlay regions back to the background.
        clear_region(&mut self.y_plane, layout.text_region);
        clear_region(&mut self.y_plane, layout.dial_region);

        let chroma_width = (self.y_plane.width() / 2) as usize;
        let mut canvas = OverlayCanvas {
            y: &mut self.y_plane,
            u: &mut self.u_plane,
            v: &mut self.v_plane,
            chroma_width,
        };

        let text_scale = PxScale::from(layout.font_size as f32);
        let lines = [
            TITLE,
            &satori_common::version!(),
            &self.settings_line,
            &unix_line,
            &rfc3339_line,
            &self.user_text,
        ];
        for (index, line) in lines.iter().enumerate() {
            draw_text(
                &mut canvas,
                &self.font,
                text_scale,
                layout.margin as f32,
                (layout.text_top + index as u32 * layout.line_height) as f32,
                line,
            );
        }

        draw_dial(
            &mut canvas,
            layout.sec_dial_center,
            layout.dial_radius,
            second_progress,
        );
        draw_dial(
            &mut canvas,
            layout.min_dial_center,
            layout.dial_radius,
            minute_progress,
        );
        if let Some(qr) = &self.qr {
            draw_qr(&mut canvas, layout.qr_plate, qr);
        }
    }

    /// Builds the JSON payload encoded by the QR code: every line displayed
    /// on the frame, with timestamps truncated to second precision.
    fn qr_payload(&self, timestamp: Timestamp) -> String {
        let zoned = timestamp.to_zoned_datetime(tz::TimeZone::UTC);
        let rfc3339 = zoned.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
        let version = satori_common::version!();
        serde_json::json!({
            "title": TITLE,
            "version": version,
            "settings": self.settings_line,
            "unix_timestamp": timestamp.as_second(),
            "rfc3339": rfc3339,
            "text": self.user_text,
        })
        .to_string()
    }

    /// Rewrites the U/V planes with a colour gradient that repeats every
    /// [`GRADIENT_PERIOD_SECONDS`] seconds and sweeps across the frame
    /// width. The hue angle depends only on the column and the position
    /// within the cycle, so a single template row is computed and repeated
    /// down both planes.
    fn update_chroma_planes(&mut self, gradient_progress: f32) {
        let chroma_width = (self.y_plane.width() / 2) as usize;
        let chroma_height = (self.y_plane.height() / 2) as usize;
        let mut u_row = vec![NEUTRAL_CHROMA; chroma_width];
        let mut v_row = vec![NEUTRAL_CHROMA; chroma_width];
        for (x, (u, v)) in u_row.iter_mut().zip(v_row.iter_mut()).enumerate() {
            let angle = TAU * (gradient_progress + x as f32 / chroma_width as f32);
            *u = (NEUTRAL_CHROMA as f32 + CHROMA_AMPLITUDE * angle.cos()).round() as u8;
            *v = (NEUTRAL_CHROMA as f32 + CHROMA_AMPLITUDE * angle.sin()).round() as u8;
        }
        for row in 0..chroma_height {
            let offset = row * chroma_width;
            self.u_plane[offset..offset + chroma_width].copy_from_slice(&u_row);
            self.v_plane[offset..offset + chroma_width].copy_from_slice(&v_row);
        }
    }

    /// Borrows the rendered Y, U and V planes for encoding.
    pub fn yuv_planes(&self) -> (&[u8], &[u8], &[u8]) {
        (
            self.y_plane.as_raw(),
            self.u_plane.as_slice(),
            self.v_plane.as_slice(),
        )
    }
}

/// Fills `region` of `canvas` with the background luma value.
fn clear_region(canvas: &mut GrayImage, region: Rect) {
    let canvas_rect = Rect::at(0, 0).of_size(canvas.width(), canvas.height());
    let Some(region) = region.intersect(canvas_rect) else {
        return;
    };
    for y in region.top()..=region.bottom() {
        for x in region.left()..=region.right() {
            canvas.put_pixel(x as u32, y as u32, Luma([BACKGROUND_LUMA]));
        }
    }
}

/// Mutable view over the rendered planes, used to draw overlay ink.
///
/// Every ink pixel is blended toward white on the Y plane *and* has the
/// chroma beneath it neutralized, so overlay elements stay white no matter
/// which hue of the background gradient is behind them.
struct OverlayCanvas<'a> {
    y: &'a mut GrayImage,
    u: &'a mut [u8],
    v: &'a mut [u8],
    chroma_width: usize,
}

impl OverlayCanvas<'_> {
    /// Plots one ink pixel: blends the Y plane toward the foreground luma by
    /// `coverage` and neutralizes the 2x2 chroma block covering the pixel.
    fn plot_ink(&mut self, px: u32, py: u32, coverage: f32) {
        if px >= self.y.width() || py >= self.y.height() {
            return;
        }
        let existing = self.y.get_pixel(px, py)[0] as f32;
        let blended = existing * (1.0 - coverage) + FOREGROUND_LUMA as f32 * coverage;
        self.y.put_pixel(px, py, Luma([blended.round() as u8]));
        let chroma_index = (py / 2) as usize * self.chroma_width + (px / 2) as usize;
        self.u[chroma_index] = NEUTRAL_CHROMA;
        self.v[chroma_index] = NEUTRAL_CHROMA;
    }

    /// Sets one pixel to the background luma, leaving the chroma beneath it
    /// untouched.
    fn plot_background(&mut self, px: u32, py: u32) {
        if px >= self.y.width() || py >= self.y.height() {
            return;
        }
        self.y.put_pixel(px, py, Luma([BACKGROUND_LUMA]));
    }

    /// Fills the disc around `center` with ink.
    fn fill_disc(&mut self, center: (i32, i32), radius: i32) {
        let radius_sq = radius * radius;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= radius_sq {
                    self.plot_ink((center.0 + dx) as u32, (center.1 + dy) as u32, 1.0);
                }
            }
        }
    }

    /// Fills the ring between `inner` and `outer` distance from `center`
    /// with ink, leaving the interior (and the gradient beneath it)
    /// untouched.
    fn fill_annulus(&mut self, center: (i32, i32), inner: i32, outer: i32) {
        let outer_sq = outer * outer;
        let inner_sq = inner * inner;
        for dy in -outer..=outer {
            for dx in -outer..=outer {
                let distance_sq = dx * dx + dy * dy;
                if distance_sq <= outer_sq && distance_sq >= inner_sq {
                    self.plot_ink((center.0 + dx) as u32, (center.1 + dy) as u32, 1.0);
                }
            }
        }
    }
}

/// Pre-computed QR code modules for the on-screen information.
#[derive(Debug)]
struct QrModules {
    /// Number of modules per side.
    size: usize,
    /// Row-major dark-module flags.
    dark: Vec<bool>,
}

/// Draws a QR code as dark modules on a white plate, centered in the plate
/// with a quiet zone around the modules so it can be scanned off the video.
fn draw_qr(canvas: &mut OverlayCanvas<'_>, plate: Rect, qr: &QrModules) {
    // Four modules of quiet zone on every side.
    let total_modules = qr.size as u32 + 8;
    let module_size = (plate.width() / total_modules).max(1);

    // White plate.
    for py in plate.top()..=plate.bottom() {
        for px in plate.left()..=plate.right() {
            canvas.plot_ink(px as u32, py as u32, 1.0);
        }
    }

    // Dark modules, centered within the plate. The chroma beneath the plate
    // is already neutral, so the modules only need the Y plane.
    let module_area = module_size * qr.size as u32;
    let origin_x = plate.left() + ((plate.width() - module_area) / 2) as i32;
    let origin_y = plate.top() + ((plate.height() - module_area) / 2) as i32;
    for my in 0..qr.size as i32 {
        for mx in 0..qr.size as i32 {
            if qr.dark[my as usize * qr.size + mx as usize] {
                let x0 = origin_x + mx * module_size as i32;
                let y0 = origin_y + my * module_size as i32;
                for py in y0..y0 + module_size as i32 {
                    for px in x0..x0 + module_size as i32 {
                        canvas.plot_background(px as u32, py as u32);
                    }
                }
            }
        }
    }
}

/// Draws `text` onto `canvas` with its top-left corner at (`x`, `y`), blending
/// glyph coverage against the existing pixels.
///
/// Glyphs are positioned relative to the text origin (like imageproc does):
/// `ab_glyph::OutlinedGlyph::px_bounds` already includes the placement
/// position, so the canvas offset is added to the bounds rather than to the
/// glyph.
fn draw_text(
    canvas: &mut OverlayCanvas<'_>,
    font: &FontRef<'static>,
    scale: PxScale,
    x: f32,
    y: f32,
    text: &str,
) {
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();
    let mut cursor = 0.0;
    for c in text.chars() {
        let glyph_id = scaled.glyph_id(c);
        let glyph = glyph_id.with_scale_and_position(scale, point(cursor, ascent));
        cursor += scaled.h_advance(glyph_id);
        let Some(outlined) = scaled.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outlined.px_bounds();
        let shift_x = x + bounds.min.x.round();
        let shift_y = y + bounds.min.y.round();
        outlined.draw(|gx, gy, coverage| {
            let px = shift_x + gx as f32;
            let py = shift_y + gy as f32;
            // Skip uncovered pixels and near-transparent fringe so the
            // gradient is not neutralized where no ink is actually drawn.
            if px < 0.0 || py < 0.0 || coverage < 0.05 {
                return;
            }
            canvas.plot_ink(px as u32, py as u32, coverage.clamp(0.0, 1.0));
        });
    }
}

/// Draws one dial: an outer ring, twelve tick marks, a needle pointing at
/// `fraction` of a full revolution (0 = straight up, clockwise) and a center
/// hub.
fn draw_dial(canvas: &mut OverlayCanvas<'_>, center: (i32, i32), radius: u32, fraction: f32) {
    let ring_thickness = (radius / 16).max(2) as i32;
    let hub_radius = (radius / 8).max(2);

    // Ring.
    canvas.fill_annulus(center, radius as i32 - ring_thickness, radius as i32);

    // Twelve tick marks just inside the ring.
    let tick_length = (radius / 6).max(2) as i32;
    let tick_thickness = (radius / 24).max(1);
    let tick_outer = radius as i32 - ring_thickness;
    let tick_inner = tick_outer - tick_length;
    for tick in 0..12 {
        let angle = TAU * tick as f32 / 12.0;
        let (sin_a, cos_a) = (angle.sin(), angle.cos());
        draw_thick_line(
            canvas,
            (
                center.0 as f32 + tick_inner as f32 * sin_a,
                center.1 as f32 - tick_inner as f32 * cos_a,
            ),
            (
                center.0 as f32 + tick_outer as f32 * sin_a,
                center.1 as f32 - tick_outer as f32 * cos_a,
            ),
            tick_thickness as f32,
        );
    }

    // Needle.
    let needle_angle = TAU * fraction.clamp(0.0, 1.0);
    let needle_length = radius as f32 * 0.85;
    draw_thick_line(
        canvas,
        (center.0 as f32, center.1 as f32),
        (
            center.0 as f32 + needle_length * needle_angle.sin(),
            center.1 as f32 - needle_length * needle_angle.cos(),
        ),
        (radius / 16).max(2) as f32,
    );

    // Hub.
    canvas.fill_disc(center, hub_radius as i32);
}

/// Draws a thick line by stamping filled discs along the path, which gives
/// the line round caps.
fn draw_thick_line(
    canvas: &mut OverlayCanvas<'_>,
    from: (f32, f32),
    to: (f32, f32),
    thickness: f32,
) {
    let brush_radius = (thickness / 2.0).max(1.0);
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let steps = (dx.hypot(dy) / brush_radius).ceil().max(1.0) as usize;
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let stamp_center = (
            (from.0 + dx * t).round() as i32,
            (from.1 + dy * t).round() as i32,
        );
        canvas.fill_disc(stamp_center, brush_radius as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Span;

    fn sample_timestamp(unix_seconds: i64) -> Timestamp {
        Timestamp::from_second(unix_seconds).unwrap()
    }

    fn count_foreground(y: &[u8], region: Rect, width: u32) -> usize {
        let mut count = 0;
        for py in region.top()..=region.bottom() {
            for px in region.left()..=region.right() {
                if y[py as usize * width as usize + px as usize] == FOREGROUND_LUMA {
                    count += 1;
                }
            }
        }
        count
    }

    fn pixel(y: &[u8], x: i32, py: i32) -> u8 {
        y[py as usize * 640 + x as usize]
    }

    #[test]
    fn renders_text_and_dial_pixels() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));

        let (y, u, v) = renderer.yuv_planes();
        assert_eq!(y.len(), 640 * 480);
        assert_eq!(u.len(), 320 * 240);
        assert_eq!(v.len(), 320 * 240);

        let layout = &renderer.layout;
        assert!(
            count_foreground(y, layout.text_region, 640) > 100,
            "expected text pixels in overlay"
        );
        assert!(
            count_foreground(y, layout.dial_region, 640) > 100,
            "expected dial pixels"
        );
    }

    #[test]
    fn dial_needles_point_up_at_zero_fraction() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        // A whole minute boundary: both dials sit at zero and point up.
        renderer.render(sample_timestamp(1_798_459_200));
        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        let probe = (layout.dial_radius as f32 * 0.6).round() as i32;
        for center in [layout.sec_dial_center, layout.min_dial_center] {
            assert_eq!(
                pixel(y, center.0, center.1 - probe),
                FOREGROUND_LUMA,
                "needle must point up at zero fraction"
            );
            assert_eq!(
                pixel(y, center.0, center.1 + probe),
                BACKGROUND_LUMA,
                "opposite side of the dial must be empty"
            );
        }
    }

    #[test]
    fn minutes_dial_completes_a_revolution_per_minute() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        // At second 30 the minutes dial needle points down while the seconds
        // dial (at zero milliseconds) still points up.
        renderer.render(sample_timestamp(1_798_459_230));
        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        let probe = (layout.dial_radius as f32 * 0.6).round() as i32;

        assert_eq!(
            pixel(
                y,
                layout.min_dial_center.0,
                layout.min_dial_center.1 + probe
            ),
            FOREGROUND_LUMA,
            "minutes needle must point down at 30s"
        );
        assert_eq!(
            pixel(
                y,
                layout.min_dial_center.0,
                layout.min_dial_center.1 - probe
            ),
            BACKGROUND_LUMA
        );
        assert_eq!(
            pixel(
                y,
                layout.sec_dial_center.0,
                layout.sec_dial_center.1 - probe
            ),
            FOREGROUND_LUMA,
            "seconds needle must still point up at zero milliseconds"
        );
    }

    #[test]
    fn seconds_dial_completes_a_revolution_per_second() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        // At 500 ms the seconds dial needle points down.
        let timestamp = sample_timestamp(1_798_459_200)
            .checked_add(Span::new().milliseconds(500))
            .unwrap();
        renderer.render(timestamp);
        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        let probe = (layout.dial_radius as f32 * 0.6).round() as i32;

        assert_eq!(
            pixel(
                y,
                layout.sec_dial_center.0,
                layout.sec_dial_center.1 + probe
            ),
            FOREGROUND_LUMA,
            "seconds needle must point down at 500 ms"
        );
        assert_eq!(
            pixel(
                y,
                layout.sec_dial_center.0,
                layout.sec_dial_center.1 - probe
            ),
            BACKGROUND_LUMA
        );
        // The minutes dial has only moved 0.5/60 of its revolution, so it is
        // still close to straight up.
        assert!(
            count_foreground(
                y,
                Rect::at(
                    layout.min_dial_center.0 - 4,
                    layout.min_dial_center.1 - probe - 4
                )
                .of_size(9, 9),
                640
            ) > 0,
            "minutes needle must still point (nearly) up near the minute start"
        );
    }

    /// Extracts a strip of the U/V planes that contains no overlay ink, so
    /// only the pure background gradient is compared.
    fn gradient_strip(renderer: &FrameRenderer) -> (Vec<u8>, Vec<u8>) {
        let chroma_width = 320;
        // Chroma rows 100..120 correspond to luma rows 200..240, which lies
        // between the text block and the dials.
        let from = 100 * chroma_width;
        let to = 120 * chroma_width;
        let (_, u, v) = renderer.yuv_planes();
        (u[from..to].to_vec(), v[from..to].to_vec())
    }

    #[test]
    fn chroma_gradient_repeats_every_cycle() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let first = gradient_strip(&renderer);
        renderer.render(sample_timestamp(1_798_459_215));
        let second = gradient_strip(&renderer);
        assert_eq!(second, first, "gradient must repeat after one 15 s cycle");
    }

    #[test]
    fn chroma_gradient_changes_within_a_cycle() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let first = gradient_strip(&renderer);
        renderer.render(sample_timestamp(1_798_459_205));
        assert_ne!(gradient_strip(&renderer), first);
    }

    #[test]
    fn chroma_gradient_is_a_horizontal_hue_cycle() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let (_, u, v) = renderer.yuv_planes();
        let chroma_width = 320;
        // At cycle progress 0 the first column sits at the start of the hue
        // cycle (maximum U, neutral V) and the middle column half a cycle
        // later (minimum U).
        assert_eq!(u[0], NEUTRAL_CHROMA + CHROMA_AMPLITUDE as u8);
        assert_eq!(v[0], NEUTRAL_CHROMA);
        assert_eq!(u[chroma_width / 2], NEUTRAL_CHROMA - CHROMA_AMPLITUDE as u8);
        assert_eq!(v[chroma_width / 2], NEUTRAL_CHROMA);
        // The gradient is constant down each column.
        assert_eq!(u[chroma_width], u[0]);
        assert_eq!(v[chroma_width], v[0]);
    }

    #[test]
    fn overlay_ink_is_white_over_the_gradient() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        // At second 0 the gradient is far from neutral across most of the
        // frame, so any tinting of the ink would be visible here.
        renderer.render(sample_timestamp(1_798_459_200));
        let layout = &renderer.layout;
        let (y, u, v) = renderer.yuv_planes();
        let chroma_width = 320;

        // Every fully covered ink pixel in the title band must sit on
        // neutral chroma (white), and the gradient must still show between
        // the glyphs.
        let title_band = Rect::at(layout.margin as i32, layout.text_top as i32)
            .of_size(640 - 2 * layout.margin, layout.line_height);
        let mut ink_pixels = 0;
        let mut gradient_pixels = 0;
        for py in title_band.top()..=title_band.bottom() {
            for px in title_band.left()..=title_band.right() {
                let chroma_index = (py as usize / 2) * chroma_width + (px as usize / 2);
                if y[py as usize * 640 + px as usize] == FOREGROUND_LUMA {
                    ink_pixels += 1;
                    assert_eq!(u[chroma_index], NEUTRAL_CHROMA, "ink must be white");
                    assert_eq!(v[chroma_index], NEUTRAL_CHROMA, "ink must be white");
                } else if u[chroma_index] != NEUTRAL_CHROMA || v[chroma_index] != NEUTRAL_CHROMA {
                    gradient_pixels += 1;
                }
            }
        }
        assert!(ink_pixels > 100, "expected title ink");
        assert!(
            gradient_pixels > 0,
            "gradient must remain visible between glyphs"
        );

        // The dial ring ink is neutral as well.
        let ring_px = layout.sec_dial_center.0 as usize;
        let ring_py = (layout.sec_dial_center.1 - layout.dial_radius as i32 + 2) as usize;
        let ring_chroma = (ring_py / 2) * chroma_width + ring_px / 2;
        assert_eq!(y[ring_py * 640 + ring_px], FOREGROUND_LUMA);
        assert_eq!(u[ring_chroma], NEUTRAL_CHROMA);
        assert_eq!(v[ring_chroma], NEUTRAL_CHROMA);
    }

    #[test]
    fn text_updates_between_timestamps() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let first = renderer.y_plane.clone();
        renderer.render(sample_timestamp(1_798_459_201));
        assert_ne!(first.as_raw(), renderer.y_plane.as_raw());
    }

    #[test]
    fn renders_title_and_revision_lines() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));

        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        let line = |index: u32| {
            Rect::at(
                layout.margin as i32,
                (layout.text_top + index * layout.line_height) as i32,
            )
            .of_size(640 - 2 * layout.margin, layout.line_height)
        };
        assert!(
            count_foreground(y, line(0), 640) > 0,
            "title line must render"
        );
        assert!(
            count_foreground(y, line(1), 640) > 0,
            "git revision line must render"
        );
    }

    #[test]
    fn renders_custom_text() {
        let mut renderer = FrameRenderer::new(640, 480, "FRONT DOOR", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));

        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        // The custom text occupies the last text line, below the timestamps.
        let text_line = Rect::at(
            layout.margin as i32,
            (layout.text_top + 5 * layout.line_height) as i32,
        )
        .of_size(640 - 2 * layout.margin, layout.line_height);
        assert!(
            count_foreground(y, text_line, 640) > 0,
            "custom text line must render"
        );
    }

    #[test]
    fn renders_settings_line() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "2560x1920 H.264 RTSP 15fps").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));

        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();
        // The settings line sits between the git revision and the timestamps.
        let settings_line = Rect::at(
            layout.margin as i32,
            (layout.text_top + 2 * layout.line_height) as i32,
        )
        .of_size(640 - 2 * layout.margin, layout.line_height);
        assert!(
            count_foreground(y, settings_line, 640) > 0,
            "settings line must render"
        );
    }

    #[test]
    fn renders_qr_code_left_of_the_dials() {
        let mut renderer = FrameRenderer::new(640, 480, "FRONT DOOR", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let layout = &renderer.layout;
        let (y, _, _) = renderer.yuv_planes();

        // The QR plate sits entirely to the left of the first dial, and the
        // dials to the right of the QR code.
        assert!(
            layout.qr_plate.right() < layout.sec_dial_center.0 - layout.dial_radius as i32,
            "QR plate must sit left of the dials"
        );
        assert!(
            layout.sec_dial_center.0 < layout.min_dial_center.0,
            "dials must sit right of the QR code"
        );

        // The plate quiet zone is white ink...
        assert_eq!(
            pixel(y, layout.qr_plate.left() + 1, layout.qr_plate.top() + 1),
            FOREGROUND_LUMA,
            "QR plate quiet zone must be white"
        );
        // ...and the plate contains dark modules.
        let mut dark = 0;
        for py in layout.qr_plate.top()..=layout.qr_plate.bottom() {
            for px in layout.qr_plate.left()..=layout.qr_plate.right() {
                if y[py as usize * 640 + px as usize] == BACKGROUND_LUMA {
                    dark += 1;
                }
            }
        }
        assert!(dark > 0, "QR code must contain dark modules");
    }

    /// Extracts the raw pixels of the QR plate, for comparing QR codes
    /// between frames or renderers.
    fn qr_plate_strip(renderer: &FrameRenderer) -> Vec<u8> {
        let plate = renderer.layout.qr_plate;
        let (y, _, _) = renderer.yuv_planes();
        (plate.top()..=plate.bottom())
            .flat_map(|py| {
                (plate.left()..=plate.right()).map(move |px| y[py as usize * 640 + px as usize])
            })
            .collect()
    }

    #[test]
    fn qr_code_changes_with_the_custom_text() {
        let mut first = FrameRenderer::new(640, 480, "AAA", "-").unwrap();
        first.render(sample_timestamp(1_798_459_200));
        let mut second = FrameRenderer::new(640, 480, "BBB", "-").unwrap();
        second.render(sample_timestamp(1_798_459_200));
        assert_ne!(qr_plate_strip(&first), qr_plate_strip(&second));
    }

    #[test]
    fn qr_code_changes_between_seconds() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        renderer.render(sample_timestamp(1_798_459_200));
        let first = qr_plate_strip(&renderer);
        renderer.render(sample_timestamp(1_798_459_201));
        assert_ne!(qr_plate_strip(&renderer), first);
    }

    #[test]
    fn qr_code_is_stable_within_a_second() {
        let mut renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        let base = sample_timestamp(1_798_459_200);
        renderer.render(base);
        let first = qr_plate_strip(&renderer);
        let with_millis = base.checked_add(Span::new().milliseconds(500)).unwrap();
        renderer.render(with_millis);
        assert_eq!(qr_plate_strip(&renderer), first);
    }

    #[test]
    fn qr_payload_covers_every_displayed_line() {
        let renderer =
            FrameRenderer::new(640, 480, "FRONT DOOR", "2560x1920 H.264 RTSP 15fps").unwrap();
        let payload = renderer.qr_payload(sample_timestamp(1_798_459_200));
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["title"], TITLE);
        assert_eq!(parsed["version"], satori_common::version!());
        assert_eq!(parsed["settings"], "2560x1920 H.264 RTSP 15fps");
        assert_eq!(parsed["unix_timestamp"], 1_798_459_200);
        assert_eq!(parsed["rfc3339"], "2026-12-28T12:00:00Z");
        assert_eq!(parsed["text"], "FRONT DOOR");
    }

    #[test]
    fn qr_payload_truncates_times_to_second_precision() {
        let renderer = FrameRenderer::new(640, 480, "-", "-").unwrap();
        let base = sample_timestamp(1_798_459_200);
        let with_millis = base.checked_add(Span::new().milliseconds(999)).unwrap();
        assert_eq!(renderer.qr_payload(with_millis), renderer.qr_payload(base));
    }

    #[test]
    fn long_user_text_shrinks_font() {
        let font = FontRef::try_from_slice(FONT_DATA).unwrap();
        let long_text = "W".repeat(200);
        let short = Layout::new(1280, 720, &font, "Hi", "-");
        let long = Layout::new(1280, 720, &font, &long_text, "-");
        assert!(long.font_size < short.font_size);
        assert!(measure_text(&font, long.font_size, &long_text) <= 1280 - 2 * long.margin);
    }

    #[test]
    fn font_scales_down_for_narrow_frames() {
        let font = FontRef::try_from_slice(FONT_DATA).unwrap();
        let wide = Layout::new(2560, 1920, &font, "-", "-");
        let narrow = Layout::new(640, 480, &font, "-", "-");
        assert!(wide.font_size > narrow.font_size);
        assert!(
            measure_text(&font, narrow.font_size, LONGEST_OVERLAY_LINE) <= 640 - 2 * narrow.margin
        );
    }
}
