//! caption-style
//!
//! Declarative, data-driven animation templates. A style is just JSON
//! describing curves; this crate evaluates those curves at an arbitrary
//! continuous progress value (never a frame index) and hands the renderer
//! a plain `WordVisualState` — scale, opacity, color, y-offset — for a
//! given word at a given moment. The renderer (caption-render) then just
//! draws that state; it contains zero animation logic itself, which keeps
//! the "what does this look like" question fully decoupled from "how do we
//! rasterize it".

use caption_timeline::{Cue, TimeNs, Word};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Easing {
    Linear,
    EaseOutCubic,
    EaseOutBack,
    EaseInOutQuad,
}

impl Easing {
    /// x in [0,1] -> eased [0,1] (may overshoot slightly for Back easing,
    /// which is intentional — that's the CapCut "pop" feel).
    pub fn eval(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Easing::Linear => x,
            Easing::EaseOutCubic => 1.0 - (1.0 - x).powi(3),
            Easing::EaseOutBack => {
                let c1 = 1.70158_f32;
                let c3 = c1 + 1.0;
                1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
            }
            Easing::EaseInOutQuad => {
                if x < 0.5 {
                    2.0 * x * x
                } else {
                    1.0 - (-2.0 * x + 2.0).powi(2) / 2.0
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba(
        lerp(a.0 as f32, b.0 as f32, t).round() as u8,
        lerp(a.1 as f32, b.1 as f32, t).round() as u8,
        lerp(a.2 as f32, b.2 as f32, t).round() as u8,
        lerp(a.3 as f32, b.3 as f32, t).round() as u8,
    )
}

/// A named, reusable animation template — the "style" in caption-style.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleTemplate {
    pub id: String,
    /// How long (ns) the pop-in animation runs, starting at the word's start_ns.
    pub pop_in_duration_ns: TimeNs,
    pub pop_in_easing: Easing,
    /// Scale goes from `pop_in_start_scale` to 1.0 over pop_in_duration.
    pub pop_in_start_scale: f32,
    /// Karaoke fill: color before the word is spoken, and once it is.
    pub color_unspoken: Rgba,
    pub color_spoken: Rgba,
    /// Whether the fill transitions instantly at word start (classic
    /// karaoke) or ramps smoothly across the word's own duration.
    pub karaoke_smooth: bool,
    /// Cue-level entrance/exit (the whole line sliding/fading in and out),
    /// independent of individual word pop-in.
    pub cue_fade_ns: TimeNs,
}

impl StyleTemplate {
    /// A reasonable CapCut-ish default: quick punchy word pop + instant
    /// karaoke color snap, subtle cue fade.
    pub fn capcut_default() -> Self {
        Self {
            id: "capcut_default".into(),
            pop_in_duration_ns: 120_000_000, // 120ms
            pop_in_easing: Easing::EaseOutBack,
            pop_in_start_scale: 0.6,
            color_unspoken: Rgba(255, 255, 255, 255),
            color_spoken: Rgba(255, 214, 10, 255), // gold highlight
            karaoke_smooth: false,
            cue_fade_ns: 80_000_000,
        }
    }
}

/// The fully-resolved, ready-to-draw state of one word at one instant.
/// This is the only thing caption-render needs to consume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WordVisualState {
    pub scale: f32,
    pub opacity: f32,
    pub color: Rgba,
    pub y_offset_px: f32,
}

/// Evaluate a word's visual state at time `t`, given its own timing, the
/// parent cue's timing (for entrance/exit fade), and a style template.
/// Pure function: same inputs always produce the same output, which is
/// what makes multi-threaded frame rendering (render frame N and N+1
/// concurrently) safe — there is no shared mutable animation clock.
pub fn evaluate_word(word: &Word, cue: &Cue, t: TimeNs, style: &StyleTemplate) -> WordVisualState {
    // Pop-in scale, keyed off this word's own start.
    let pop_t = if t <= word.start_ns {
        0.0
    } else {
        ((t - word.start_ns) as f32 / style.pop_in_duration_ns.max(1) as f32).min(1.0)
    };
    let eased = style.pop_in_easing.eval(pop_t);
    let scale = lerp(style.pop_in_start_scale, 1.0, eased);

    // Karaoke color.
    let color = if style.karaoke_smooth {
        lerp_color(style.color_unspoken, style.color_spoken, word.progress_at(t))
    } else if t >= word.start_ns {
        style.color_spoken
    } else {
        style.color_unspoken
    };

    // Cue-level fade in/out, independent of per-word pop.
    let fade_in_t = if style.cue_fade_ns <= 0 {
        1.0
    } else {
        ((t - cue.start_ns) as f32 / style.cue_fade_ns as f32).clamp(0.0, 1.0)
    };
    let fade_out_t = if style.cue_fade_ns <= 0 {
        1.0
    } else {
        ((cue.end_ns - t) as f32 / style.cue_fade_ns as f32).clamp(0.0, 1.0)
    };
    let opacity = fade_in_t.min(fade_out_t);

    WordVisualState { scale, opacity, color, y_offset_px: 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caption_timeline::Cue;

    fn word(start_ms: i64, end_ms: i64) -> Word {
        Word { text: "x".into(), start_ns: start_ms * 1_000_000, end_ns: end_ms * 1_000_000 }
    }
    fn cue(start_ms: i64, end_ms: i64, words: Vec<Word>) -> Cue {
        Cue { id: 1, start_ns: start_ms * 1_000_000, end_ns: end_ms * 1_000_000, words, style_id: "x".into() }
    }

    #[test]
    fn pop_in_reaches_full_scale_and_no_further() {
        let style = StyleTemplate::capcut_default();
        let w = word(0, 500);
        let c = cue(0, 500, vec![w.clone()]);
        let mid = evaluate_word(&w, &c, 60 * 1_000_000, &style);
        assert!(mid.scale < 1.2 && mid.scale > 0.0);
        let long_after = evaluate_word(&w, &c, 400 * 1_000_000, &style);
        assert!((long_after.scale - 1.0).abs() < 0.001);
    }

    #[test]
    fn karaoke_color_snaps_at_word_start_when_not_smooth() {
        let style = StyleTemplate::capcut_default();
        let w = word(1000, 1500);
        let c = cue(1000, 1500, vec![w.clone()]);
        let before = evaluate_word(&w, &c, 999 * 1_000_000, &style);
        assert_eq!(before.color, style.color_unspoken);
        let after = evaluate_word(&w, &c, 1000 * 1_000_000, &style);
        assert_eq!(after.color, style.color_spoken);
    }

    #[test]
    fn cue_fade_gives_zero_opacity_at_exact_boundaries() {
        let style = StyleTemplate::capcut_default();
        let w = word(0, 1000);
        let c = cue(0, 1000, vec![w.clone()]);
        let at_start = evaluate_word(&w, &c, 0, &style);
        assert!((at_start.opacity - 0.0).abs() < 0.001);
        let at_end = evaluate_word(&w, &c, 1000 * 1_000_000, &style);
        assert!((at_end.opacity - 0.0).abs() < 0.001);
        let mid = evaluate_word(&w, &c, 500 * 1_000_000, &style);
        assert!((mid.opacity - 1.0).abs() < 0.001);
    }

    #[test]
    fn evaluation_is_pure_and_thread_safe_to_call_concurrently() {
        // Same (word, cue, t, style) must always produce bit-identical
        // output — required for safely rendering frames out of order
        // across a thread pool.
        let style = StyleTemplate::capcut_default();
        let w = word(0, 1000);
        let c = cue(0, 1000, vec![w.clone()]);
        let a = evaluate_word(&w, &c, 333 * 1_000_000, &style);
        let b = evaluate_word(&w, &c, 333 * 1_000_000, &style);
        assert_eq!(a, b);
    }
}
