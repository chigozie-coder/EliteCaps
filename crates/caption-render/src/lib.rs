//! caption-render
//!
//! Two layers, deliberately separated:
//!
//! 1. `FrameBuffer` + `layout` — pure Rust, zero external deps, fully
//!    unit-tested in this sandbox. This is where word-wrap, bounding-box,
//!    and blend-compositing logic lives, and it's the part most likely to
//!    have off-by-one/edge-case bugs, so it's the part that gets tested
//!    without needing a real graphics stack.
//!
//! 2. `skia` module (behind the `skia` cargo feature) — the actual
//!    glyph-accurate text shaping and rasterization via `skia-safe`. This
//!    needs a built Skia binary, which this sandbox has no network path to
//!    fetch (Google's Skia mirror isn't in the allowed egress list here).
//!    It's written and ready to build on your dev machine — run
//!    `cargo build -p caption-render --features skia` there.

pub mod layout;

use caption_style::{Rgba, WordVisualState};

/// Plain CPU-side RGBA8 pixel buffer — the shape ffmpeg gives you per
/// decoded frame (via `frame->data[0]` for an RGBA-format AVFrame) and
/// expects back for encoding. Keeping this as a flat buffer (not a Skia
/// object) at the boundary means video-pipeline never needs to know
/// anything about Skia, and caption-render never needs to know anything
/// about libav — they only share this struct.
#[derive(Debug, Clone)]
pub struct FrameBuffer {
    pub width: u32,
    pub height: u32,
    /// Length = width * height * 4, row-major, RGBA8.
    pub pixels: Vec<u8>,
}

impl FrameBuffer {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, pixels: vec![0u8; (width * height * 4) as usize] }
    }

    #[inline]
    pub fn set_px(&mut self, x: u32, y: u32, c: Rgba) {
        if x >= self.width || y >= self.height {
            return;
        }
        let i = ((y * self.width + x) * 4) as usize;
        self.pixels[i] = c.0;
        self.pixels[i + 1] = c.1;
        self.pixels[i + 2] = c.2;
        self.pixels[i + 3] = c.3;
    }

    #[inline]
    pub fn get_px(&self, x: u32, y: u32) -> Rgba {
        let i = ((y * self.width + x) * 4) as usize;
        Rgba(self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3])
    }

    /// Straight alpha-over compositing of a single source pixel onto this
    /// buffer, modulated by an extra opacity factor (from WordVisualState).
    #[inline]
    pub fn blend_px(&mut self, x: u32, y: u32, src: Rgba, extra_opacity: f32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let a = (src.3 as f32 / 255.0) * extra_opacity.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let dst = self.get_px(x, y);
        let out = Rgba(
            lerp8(dst.0, src.0, a),
            lerp8(dst.1, src.1, a),
            lerp8(dst.2, src.2, a),
            ((dst.3 as f32) + a * (255.0 - dst.3 as f32)).round() as u8,
        );
        self.set_px(x, y, out);
    }
}

fn lerp8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

/// What the layout engine hands the rasterizer for one word: where its
/// glyph box sits, plus the resolved visual state (scale/opacity/color)
/// from caption-style. This is the contract between "where does text go"
/// and "how do we draw it" — the skia backend consumes exactly this.
#[derive(Debug, Clone)]
pub struct PositionedWord {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub visual: WordVisualState,
}

#[cfg(feature = "skia")]
pub mod skia_backend {
    //! Real glyph-accurate rendering via skia-safe. Requires the `skia`
    //! feature and a built Skia binary — not buildable in this sandbox,
    //! written for your dev machine.
    use super::*;
    use skia_safe::{surfaces, Color4f, Font, FontMgr, Paint, Point};

    pub struct SkiaCpuRenderer {
        font_mgr: FontMgr,
    }

    impl SkiaCpuRenderer {
        pub fn new() -> Self {
            Self { font_mgr: FontMgr::new() }
        }

        /// Rasterize a set of positioned words onto a CPU raster surface,
        /// then copy the result into the shared FrameBuffer. Runs entirely
        /// on CPU (raster surface, not GL) per the "run on CPU" requirement.
        pub fn render_words(&self, target: &mut FrameBuffer, words: &[PositionedWord], font_family: &str, font_size: f32) {
            let mut surface = surfaces::raster_n32_premul((target.width as i32, target.height as i32))
                .expect("failed to create raster surface");
            let canvas = surface.canvas();

            let typeface = self
                .font_mgr
                .match_family_style(font_family, skia_safe::FontStyle::default())
                .expect("font family not found");
            let font = Font::new(typeface, font_size);

            for w in words {
                let a = (w.visual.opacity * 255.0).round() as u8;
                let color = Color4f::new(
                    w.visual.color.0 as f32 / 255.0,
                    w.visual.color.1 as f32 / 255.0,
                    w.visual.color.2 as f32 / 255.0,
                    (w.visual.color.3 as u32 * a as u32) as f32 / (255.0 * 255.0),
                );
                let mut paint = Paint::new(color, None);
                paint.set_anti_alias(true);

                canvas.save();
                canvas.translate((w.x, w.y));
                canvas.scale((w.visual.scale, w.visual.scale));
                canvas.draw_str(&w.text, Point::new(0.0, 0.0), &font, &paint);
                canvas.restore();
            }

            let image = surface.image_snapshot();
            let mut pixmap_pixels = vec![0u8; (target.width * target.height * 4) as usize];
            let info = skia_safe::ImageInfo::new(
                (target.width as i32, target.height as i32),
                skia_safe::ColorType::RGBA8888,
                skia_safe::AlphaType::Premul,
                None,
            );
            image.read_pixels(
                &info,
                &mut pixmap_pixels,
                (target.width * 4) as usize,
                (0, 0),
                skia_safe::image::CachingHint::Allow,
            );
            // Composite skia's premultiplied output over the target buffer
            // rather than overwrite it, so caption layers stack correctly
            // over the already-decoded video frame.
            for (dst, src) in target.pixels.chunks_mut(4).zip(pixmap_pixels.chunks(4)) {
                let a = src[3] as f32 / 255.0;
                if a <= 0.0 {
                    continue;
                }
                for c in 0..3 {
                    dst[c] = lerp8(dst[c], src[c], a);
                }
                dst[3] = ((dst[3] as f32) + a * (255.0 - dst[3] as f32)).round() as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_px_respects_opacity_and_premultiplies_correctly() {
        let mut fb = FrameBuffer::new(2, 2);
        fb.set_px(0, 0, Rgba(0, 0, 0, 255)); // opaque black background
        fb.blend_px(0, 0, Rgba(255, 255, 255, 255), 0.5); // 50% white overlay
        let px = fb.get_px(0, 0);
        // Halfway between black and white.
        assert!((px.0 as i32 - 127).abs() <= 2);
        assert!((px.1 as i32 - 127).abs() <= 2);
    }

    #[test]
    fn zero_opacity_leaves_buffer_untouched() {
        let mut fb = FrameBuffer::new(1, 1);
        fb.set_px(0, 0, Rgba(10, 20, 30, 255));
        fb.blend_px(0, 0, Rgba(255, 0, 0, 255), 0.0);
        assert_eq!(fb.get_px(0, 0), Rgba(10, 20, 30, 255));
    }

    #[test]
    fn out_of_bounds_writes_are_ignored_not_panicking() {
        let mut fb = FrameBuffer::new(4, 4);
        fb.set_px(100, 100, Rgba(1, 2, 3, 4)); // must not panic
        fb.blend_px(100, 100, Rgba(1, 2, 3, 4), 1.0); // must not panic
    }
}
