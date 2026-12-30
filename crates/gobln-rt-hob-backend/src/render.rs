//! Offscreen rendering buffer and text measurement interfaces.

use crate::layout::ClipStack;
use crate::proto::{Color, DrawCmd, Frame, Rect, TextMetrics};

/// Interface for measuring single-line text extents.
pub trait TextMeasurer: Send + Sync {
    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics;
}

/// Deterministic monospace fallback measurer used by headless tests and initial scaffolding.
#[derive(Debug, Clone, Copy, Default)]
pub struct FixedMetricsMeasurer;

impl TextMeasurer for FixedMetricsMeasurer {
    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
        let size = font_size.max(0.0);
        let glyph_count = text.chars().count() as f32;
        let advance = size * 0.6;
        let ascent = size * 0.8;
        let descent = size * 0.2;
        TextMetrics {
            width: glyph_count * advance,
            height: ascent + descent,
            ascent,
            descent,
        }
    }
}

/// CPU offscreen pixel buffer in packed `ARGB8888` byte order (matching `wl_shm::Format::Argb8888`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenBuffer {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl OffscreenBuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            pixels: vec![0; len],
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn stride_bytes(&self) -> usize {
        (self.width as usize).saturating_mul(4)
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        let len = (width as usize).saturating_mul(height as usize);
        self.pixels.clear();
        self.pixels.resize(len, 0);
    }

    pub fn clear(&mut self, color: Color) {
        self.pixels.fill(color.to_argb_u32());
    }

    pub fn get_pixel(&self, x: u32, y: u32) -> Option<Color> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        self.pixels.get(idx).copied().map(Color::from_argb_u32)
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, color: Color) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        if let Some(dst) = self.pixels.get_mut(idx) {
            *dst = blend_over(Color::from_argb_u32(*dst), color).to_argb_u32();
        }
    }

    /// Exports the buffer as little-endian `ARGB8888` bytes suitable for copying into `wl_shm`.
    pub fn to_argb_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len().saturating_mul(4));
        for px in &self.pixels {
            out.extend_from_slice(&px.to_ne_bytes());
        }
        out
    }
}

fn blend_over(dst: Color, src: Color) -> Color {
    if src.a == 255 {
        return src;
    }
    if src.a == 0 {
        return dst;
    }
    let sa = src.a as u32;
    let inv_sa = 255 - sa;
    let blend = |s: u8, d: u8| -> u8 { (((s as u32) * sa + (d as u32) * inv_sa) / 255) as u8 };
    let a = (sa + ((dst.a as u32) * inv_sa) / 255).min(255) as u8;
    Color::rgba(
        blend(src.r, dst.r),
        blend(src.g, dst.g),
        blend(src.b, dst.b),
        a,
    )
}

/// Abstract offscreen renderer interface.
pub trait Renderer: TextMeasurer {
    fn render_frame(&mut self, frame: &Frame, target: &mut OffscreenBuffer);
}

/// Minimal dependency-free software renderer backing headless tests and scaffold bring-up.
#[derive(Debug, Clone, Default)]
pub struct SoftwareRenderer {
    measurer: FixedMetricsMeasurer,
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    fn fill_rect_clipped(target: &mut OffscreenBuffer, rect: Rect, color: Color, clip: Rect) {
        let clipped = rect.intersect(&clip);
        if clipped.is_empty() {
            return;
        }
        let x0 = clipped.x.floor().max(0.0) as u32;
        let y0 = clipped.y.floor().max(0.0) as u32;
        let x1 = (clipped.right().ceil().max(0.0) as u32).min(target.width());
        let y1 = (clipped.bottom().ceil().max(0.0) as u32).min(target.height());
        for y in y0..y1 {
            for x in x0..x1 {
                target.set_pixel(x, y, color);
            }
        }
    }
}

impl TextMeasurer for SoftwareRenderer {
    fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
        self.measurer.measure_text(text, font_size)
    }
}

impl Renderer for SoftwareRenderer {
    fn render_frame(&mut self, frame: &Frame, target: &mut OffscreenBuffer) {
        target.resize(frame.width, frame.height);
        let bounds = Rect::new(0.0, 0.0, frame.width as f32, frame.height as f32);
        let mut clips = ClipStack::new();
        clips.push(bounds);

        for cmd in &frame.commands {
            let active_clip = clips.current().unwrap_or(bounds);
            match cmd {
                DrawCmd::Clear { color } => target.clear(*color),
                DrawCmd::FillRect { rect, color } => {
                    Self::fill_rect_clipped(target, *rect, *color, active_clip);
                }
                DrawCmd::StrokeRect {
                    rect,
                    color,
                    stroke_width,
                } => {
                    let w = stroke_width.max(0.0);
                    if w <= 0.0 || rect.is_empty() {
                        continue;
                    }
                    let top = Rect::new(rect.x, rect.y, rect.width, w.min(rect.height));
                    let bottom = Rect::new(
                        rect.x,
                        (rect.bottom() - w).max(rect.y),
                        rect.width,
                        w.min(rect.height),
                    );
                    let left = Rect::new(rect.x, rect.y, w.min(rect.width), rect.height);
                    let right = Rect::new(
                        (rect.right() - w).max(rect.x),
                        rect.y,
                        w.min(rect.width),
                        rect.height,
                    );
                    Self::fill_rect_clipped(target, top, *color, active_clip);
                    Self::fill_rect_clipped(target, bottom, *color, active_clip);
                    Self::fill_rect_clipped(target, left, *color, active_clip);
                    Self::fill_rect_clipped(target, right, *color, active_clip);
                }
                DrawCmd::Text { .. } => {
                    // Font rasterization will plug in once a glyph backend is wired.
                }
                DrawCmd::PushClip { rect } => clips.push(*rect),
                DrawCmd::PopClip => {
                    // Preserve root surface bounds clip.
                    if clips.depth() > 1 {
                        clips.pop();
                    }
                }
            }
        }
    }
}

#[cfg(all(target_os = "linux", feature = "wayland"))]
mod pangocairo_backend {
    use cairo::{Context, Format, ImageSurface, Operator};
    use pango::FontDescription;
    use pangocairo::prelude::*;

    use super::{OffscreenBuffer, Renderer, TextMeasurer};
    use crate::proto::{Color, DrawCmd, Frame, TextMetrics};

    /// Converts a straight-alpha [`Color`] to premultiplied `(r, g, b, a)` channels
    /// using `u16` intermediates (`(channel * a) / 255`), matching `cairo::Format::ARgb32`
    /// and `wl_shm::Format::Argb8888`.
    ///
    /// Note: Cairo's `Context::set_source_rgba` takes **straight-alpha** floats and
    /// premultiplies internally when writing to `Format::ARgb32`. Do **not** pass
    /// premultiplied channels into `set_source_rgba`.
    pub fn premultiply_argb(color: Color) -> (u8, u8, u8, u8) {
        let a = color.a as u16;
        let r = ((color.r as u16) * a / 255) as u8;
        let g = ((color.g as u16) * a / 255) as u8;
        let b = ((color.b as u16) * a / 255) as u8;
        (r, g, b, color.a)
    }

    /// Packs a straight-alpha [`Color`] into a native-endian premultiplied `ARGB8888` `u32`.
    pub fn color_to_premultiplied_argb_u32(color: Color) -> u32 {
        let (r, g, b, a) = premultiply_argb(color);
        ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    fn configure_layout(ctx: &pango::Context, text: &str, font_size: f32) -> pango::Layout {
        let layout = pango::Layout::new(ctx);
        let mut desc = FontDescription::new();
        // Leave font family and fontconfig antialiasing/hinting options at system defaults.
        desc.set_absolute_size((font_size.max(0.0) as f64) * (pango::SCALE as f64));
        layout.set_font_description(Some(&desc));
        layout.set_text(text);
        layout
    }

    /// `pango::Layout`-backed [`TextMeasurer`] respecting system `fontconfig` defaults.
    ///
    /// Kept zero-sized (`Send + Sync`) by creating the `pangocairo::FontMap` and
    /// `pango::Context` per measurement call so handles stay safe across threads.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct PangoTextMeasurer;

    impl PangoTextMeasurer {
        pub fn new() -> Self {
            Self
        }
    }

    impl TextMeasurer for PangoTextMeasurer {
        fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
            let font_map = pangocairo::FontMap::default();
            let ctx = font_map.create_context();
            let layout = configure_layout(&ctx, text, font_size);
            let (_ink, logical) = layout.extents();
            let scale = pango::SCALE as f32;
            let width = if text.is_empty() {
                0.0
            } else {
                logical.width() as f32 / scale
            };
            let height = (logical.height() as f32 / scale).max(0.0);
            let ascent = (layout.baseline() as f32 / scale).clamp(0.0, height);
            let descent = (height - ascent).max(0.0);
            TextMetrics {
                width,
                height,
                ascent,
                descent,
            }
        }
    }

    /// `pangocairo` [`Renderer`] writing premultiplied `ARGB8888` pixels into a
    /// `cairo::ImageSurface` (`Format::ARgb32`).
    #[derive(Debug, Clone, Default)]
    pub struct CairoRenderer {
        measurer: PangoTextMeasurer,
    }

    impl CairoRenderer {
        pub fn new() -> Self {
            Self::default()
        }

        fn set_source_straight_rgba(ctx: &Context, color: Color) {
            ctx.set_source_rgba(
                color.r as f64 / 255.0,
                color.g as f64 / 255.0,
                color.b as f64 / 255.0,
                color.a as f64 / 255.0,
            );
        }

        /// Copies a flushed `Format::ARgb32` Cairo surface into an `OffscreenBuffer`,
        /// preserving premultiplied native-endian `ARGB8888` pixels.
        pub fn copy_surface_to_buffer(
            surface: &mut ImageSurface,
            target: &mut OffscreenBuffer,
        ) -> Result<(), cairo::Error> {
            surface.flush();
            let width = surface.width().max(0) as u32;
            let height = surface.height().max(0) as u32;
            let stride = surface.stride().max(0) as usize;
            let data = surface.data().map_err(|_| cairo::Error::SurfaceFinished)?;
            target.resize(width, height);
            let dst = &mut target.pixels;
            for y in 0..(height as usize) {
                let row_start = y * stride;
                for x in 0..(width as usize) {
                    let off = row_start + x * 4;
                    let px = u32::from_ne_bytes([
                        data[off],
                        data[off + 1],
                        data[off + 2],
                        data[off + 3],
                    ]);
                    dst[y * (width as usize) + x] = px;
                }
            }
            Ok(())
        }

        /// Renders `frame` into a fresh `cairo::ImageSurface` (`Format::ARgb32`).
        pub fn render_to_surface(&self, frame: &Frame) -> Result<ImageSurface, cairo::Error> {
            let w = frame.width.max(1) as i32;
            let h = frame.height.max(1) as i32;
            let surface = ImageSurface::create(Format::ARgb32, w, h)?;
            let ctx = Context::new(&surface)?;
            let scale = if frame.scale_factor > 0.0 {
                frame.scale_factor as f64
            } else {
                1.0
            };
            ctx.scale(scale, scale);

            let pango_ctx = pangocairo::functions::create_context(&ctx);
            let mut clip_depth = 0usize;

            for cmd in &frame.commands {
                match cmd {
                    DrawCmd::Clear { color } => {
                        let _ = ctx.save();
                        ctx.reset_clip();
                        ctx.set_operator(Operator::Source);
                        Self::set_source_straight_rgba(&ctx, *color);
                        let _ = ctx.paint();
                        let _ = ctx.restore();
                    }
                    DrawCmd::FillRect { rect, color } => {
                        ctx.set_operator(Operator::Over);
                        Self::set_source_straight_rgba(&ctx, *color);
                        ctx.rectangle(
                            rect.x as f64,
                            rect.y as f64,
                            rect.width as f64,
                            rect.height as f64,
                        );
                        let _ = ctx.fill();
                    }
                    DrawCmd::StrokeRect {
                        rect,
                        color,
                        stroke_width,
                    } => {
                        if *stroke_width <= 0.0 || rect.is_empty() {
                            continue;
                        }
                        ctx.set_operator(Operator::Over);
                        Self::set_source_straight_rgba(&ctx, *color);
                        ctx.set_line_width(*stroke_width as f64);
                        ctx.rectangle(
                            rect.x as f64,
                            rect.y as f64,
                            rect.width as f64,
                            rect.height as f64,
                        );
                        let _ = ctx.stroke();
                    }
                    DrawCmd::Text {
                        x,
                        y,
                        font_size,
                        color,
                        text,
                    } => {
                        if text.is_empty() {
                            continue;
                        }
                        ctx.set_operator(Operator::Over);
                        Self::set_source_straight_rgba(&ctx, *color);
                        let layout = configure_layout(&pango_ctx, text, *font_size);
                        ctx.move_to(*x as f64, *y as f64);
                        pangocairo::functions::show_layout(&ctx, &layout);
                    }
                    DrawCmd::PushClip { rect } => {
                        let _ = ctx.save();
                        clip_depth += 1;
                        ctx.rectangle(
                            rect.x as f64,
                            rect.y as f64,
                            rect.width as f64,
                            rect.height as f64,
                        );
                        ctx.clip();
                    }
                    DrawCmd::PopClip => {
                        if clip_depth > 0 {
                            clip_depth -= 1;
                            let _ = ctx.restore();
                        }
                    }
                }
            }
            drop(ctx);
            Ok(surface)
        }
    }

    impl TextMeasurer for CairoRenderer {
        fn measure_text(&self, text: &str, font_size: f32) -> TextMetrics {
            self.measurer.measure_text(text, font_size)
        }
    }

    impl Renderer for CairoRenderer {
        fn render_frame(&mut self, frame: &Frame, target: &mut OffscreenBuffer) {
            if frame.width == 0 || frame.height == 0 {
                target.resize(frame.width, frame.height);
                return;
            }
            if let Ok(mut surface) = self.render_to_surface(frame) {
                let _ = Self::copy_surface_to_buffer(&mut surface, target);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::proto::Rect;

        #[test]
        fn premultiply_argb_handles_zero_half_and_full_alpha() {
            assert_eq!(premultiply_argb(Color::rgba(200, 100, 50, 0)), (0, 0, 0, 0));
            assert_eq!(
                premultiply_argb(Color::rgba(255, 200, 100, 128)),
                (128, 100, 50, 128)
            );
            assert_eq!(
                premultiply_argb(Color::rgba(200, 100, 50, 255)),
                (200, 100, 50, 255)
            );
            assert_eq!(
                color_to_premultiplied_argb_u32(Color::rgba(255, 0, 0, 128)),
                (128u32 << 24) | (128u32 << 16)
            );
        }

        #[test]
        fn pango_text_measurer_returns_positive_metrics_for_ascii_and_japanese() {
            let m = PangoTextMeasurer::new();
            let empty = m.measure_text("", 16.0);
            assert_eq!(empty.width, 0.0);
            assert!(empty.height > 0.0);

            for sample in ["Hello", "日本語"] {
                let metrics = m.measure_text(sample, 16.0);
                assert!(metrics.width > 0.0, "expected positive width for {sample}");
                assert!(metrics.height > 0.0, "expected positive height for {sample}");
                assert!(
                    (metrics.ascent + metrics.descent - metrics.height).abs() < 0.01,
                    "ascent + descent should match height for {sample}: {metrics:?}"
                );
            }
        }

        #[test]
        fn cairo_renderer_clears_fills_clips_and_draws_text() {
            let mut renderer = CairoRenderer::new();
            let mut buf = OffscreenBuffer::new(120, 60);

            // Initial opaque fill, then transparent Clear via Operator::Source must wipe it.
            let mut clear_frame = Frame::new(120, 60);
            clear_frame.commands.push(DrawCmd::Clear {
                color: Color::rgb(255, 0, 0),
            });
            clear_frame.commands.push(DrawCmd::Clear {
                color: Color::TRANSPARENT,
            });
            renderer.render_frame(&clear_frame, &mut buf);
            assert_eq!(buf.get_pixel(10, 10), Some(Color::TRANSPARENT));

            // Clip prevents drawing outside clip rect; translucent FillRect premultiplies ARGB8888.
            let mut frame = Frame::new(120, 60);
            frame.commands.push(DrawCmd::Clear {
                color: Color::TRANSPARENT,
            });
            frame.commands.push(DrawCmd::PushClip {
                rect: Rect::new(10.0, 10.0, 20.0, 20.0),
            });
            frame.commands.push(DrawCmd::FillRect {
                rect: Rect::new(0.0, 0.0, 120.0, 60.0),
                color: Color::rgba(255, 0, 0, 128),
            });
            frame.commands.push(DrawCmd::PopClip);
            frame.commands.push(DrawCmd::PopClip); // Extra unbalanced pop must not panic.
            frame.commands.push(DrawCmd::Text {
                x: 40.0,
                y: 12.0,
                font_size: 16.0,
                color: Color::WHITE,
                text: "hob".to_string(),
            });
            renderer.render_frame(&frame, &mut buf);

            // Outside clip remains transparent.
            assert_eq!(buf.get_pixel(5, 5), Some(Color::TRANSPARENT));
            // Inside clip holds premultiplied half-alpha red.
            let px = buf.get_pixel(15, 15).unwrap();
            assert_eq!(px.a, 128);
            assert!((px.r as i16 - 128).abs() <= 1, "expected premul red ~128, got {px:?}");
            assert_eq!(px.g, 0);
            assert_eq!(px.b, 0);
            // Text region contains at least one visible pixel.
            let mut saw_text_pixel = false;
            for y in 12..40 {
                for x in 40..100 {
                    if let Some(p) = buf.get_pixel(x, y)
                        && p.a > 0
                    {
                        saw_text_pixel = true;
                    }
                }
            }
            assert!(saw_text_pixel, "expected visible pixels in text bounding box");
        }
    }
}

#[cfg(all(target_os = "linux", feature = "wayland"))]
pub use pangocairo_backend::{
    CairoRenderer, PangoTextMeasurer, color_to_premultiplied_argb_u32, premultiply_argb,
};
