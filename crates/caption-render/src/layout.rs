//! Pure layout logic: given a cue's words and approximate per-character
//! advance width (a real build gets this from Skia's font metrics; tests
//! here use a fixed advance so the wrapping/centering math is verifiable
//! without a font backend), compute each word's on-screen (x, y).
//!
//! Kept separate from rasterization so wrapping/centering bugs are caught
//! by fast unit tests instead of by eyeballing rendered video.

use caption_timeline::{Cue, TimeNs};
use caption_style::{evaluate_word, StyleTemplate, WordVisualState};

#[derive(Debug, Clone)]
pub struct LayoutWord {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub visual: WordVisualState,
}

pub struct LayoutParams {
    pub canvas_width: f32,
    pub canvas_height: f32,
    pub font_size: f32,
    /// Approximate advance width per character, in px, at font_size 1.0.
    /// Real backend measures actual glyph advances via Skia; this linear
    /// approximation is only used to decide wrap points, then the real
    /// renderer draws with true glyph metrics — a wrap decision being off
    /// by a few px is harmless, unlike a timing decision being off.
    pub avg_char_advance: f32,
    pub word_spacing: f32,
    pub line_height: f32,
    /// Bottom margin, e.g. to sit above a CapCut-style safe zone.
    pub bottom_margin: f32,
}

impl Default for LayoutParams {
    fn default() -> Self {
        Self {
            canvas_width: 1080.0,
            canvas_height: 1920.0,
            font_size: 64.0,
            avg_char_advance: 0.58,
            word_spacing: 18.0,
            line_height: 78.0,
            bottom_margin: 260.0,
        }
    }
}

/// Word-wrap a cue's words into centered lines that fit canvas_width, then
/// return each word's absolute (x, y) plus its resolved visual state at
/// time t. Lines are laid out bottom-up so the block sits just above
/// bottom_margin regardless of how many lines it wraps into.
pub fn layout_cue(cue: &Cue, t: TimeNs, style: &StyleTemplate, p: &LayoutParams) -> Vec<LayoutWord> {
    struct Measured<'a> {
        word: &'a caption_timeline::Word,
        w: f32,
    }

    let measured: Vec<Measured> = cue
        .words
        .iter()
        .map(|w| Measured { word: w, w: w.text.chars().count() as f32 * p.avg_char_advance * p.font_size })
        .collect();

    // Greedy line wrap.
    let mut lines: Vec<Vec<&Measured>> = Vec::new();
    let mut current: Vec<&Measured> = Vec::new();
    let mut current_w = 0.0f32;
    for m in &measured {
        let add_w = if current.is_empty() { m.w } else { m.w + p.word_spacing };
        if !current.is_empty() && current_w + add_w > p.canvas_width * 0.9 {
            lines.push(std::mem::take(&mut current));
            current_w = 0.0;
        }
        let add_w = if current.is_empty() { m.w } else { m.w + p.word_spacing };
        current_w += add_w;
        current.push(m);
    }
    if !current.is_empty() {
        lines.push(current);
    }

    let total_height = lines.len() as f32 * p.line_height;
    let block_bottom_y = p.canvas_height - p.bottom_margin;
    let block_top_y = block_bottom_y - total_height;

    let mut out = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let line_w: f32 = line.iter().enumerate().map(|(i, m)| if i == 0 { m.w } else { m.w + p.word_spacing }).sum();
        let mut x = (p.canvas_width - line_w) / 2.0;
        let y = block_top_y + (li as f32 + 1.0) * p.line_height;
        for (i, m) in line.iter().enumerate() {
            if i > 0 {
                x += p.word_spacing;
            }
            let visual = evaluate_word(m.word, cue, t, style);
            out.push(LayoutWord { text: m.word.text.clone(), x, y, visual });
            x += m.w;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use caption_timeline::Word;

    fn make_cue(words: &[&str]) -> Cue {
        let mut t = 0i64;
        let words = words
            .iter()
            .map(|w| {
                let word = Word { text: w.to_string(), start_ns: t, end_ns: t + 300_000_000 };
                t += 300_000_000;
                word
            })
            .collect();
        Cue { id: 1, start_ns: 0, end_ns: t, words, style_id: "x".into() }
    }

    #[test]
    fn short_line_stays_on_one_line_and_is_horizontally_centered() {
        let cue = make_cue(&["Amazing", "grace"]);
        let style = StyleTemplate::capcut_default();
        let p = LayoutParams::default();
        let words = layout_cue(&cue, 150_000_000, &style, &p);
        assert_eq!(words.len(), 2);
        // Both words share the same y (one line).
        assert_eq!(words[0].y, words[1].y);
        // Block should be roughly centered: leftmost x plus total width
        // should be roughly symmetric around canvas center.
        let last = words.last().unwrap();
        let right_edge_gap = p.canvas_width - (last.x + last.text.chars().count() as f32 * p.avg_char_advance * p.font_size);
        assert!((words[0].x - right_edge_gap).abs() < 5.0);
    }

    #[test]
    fn long_cue_wraps_into_multiple_lines_stacked_above_bottom_margin() {
        let long_words: Vec<&str> = "how great thou art oh Lord my God when I in awesome wonder consider all the works thy hands have made".split(' ').collect();
        let cue = make_cue(&long_words);
        let style = StyleTemplate::capcut_default();
        let p = LayoutParams::default();
        let words = layout_cue(&cue, 0, &style, &p);

        let distinct_ys: std::collections::BTreeSet<i64> = words.iter().map(|w| (w.y * 1000.0) as i64).collect();
        assert!(distinct_ys.len() > 1, "long text should wrap to more than one line");

        // Bottom-most line's y should sit at (canvas_height - bottom_margin).
        let max_y = words.iter().map(|w| w.y).fold(f32::MIN, f32::max);
        assert!((max_y - (p.canvas_height - p.bottom_margin)).abs() < 1.0);
    }

    #[test]
    fn every_word_gets_a_resolved_visual_state_matching_its_own_progress() {
        let cue = make_cue(&["one", "two", "three"]);
        let style = StyleTemplate::capcut_default();
        let p = LayoutParams::default();
        // Query mid-way through the second word.
        let words = layout_cue(&cue, 450_000_000, &style, &p);
        assert_eq!(words[0].visual.color, style.color_spoken); // "one" already spoken
        assert_eq!(words[2].visual.color, style.color_unspoken); // "three" not yet
    }
}
