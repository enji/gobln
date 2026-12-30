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
