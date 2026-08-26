//! caption-timeline
//!
//! The single most important design decision in this whole engine lives here:
//! ALL timing is stored and queried in nanoseconds (i64), anchored to the
//! source media's presentation timestamps (PTS) — never in frame indices,
//! never in an assumed fixed frame rate.
//!
//! Why this matters: the desync bug described (captions drifting later,
//! output length not matching source) is caused by pipelines that convert
//! "time" into "frame number" at some fixed fps assumption, then convert
//! back. Every conversion is a rounding opportunity, and rounding errors
//! accumulate linearly over the length of the video — which is exactly the
//! "gets later as it plays" symptom.
//!
//! By keeping the timeline in raw nanoseconds and querying it directly with
//! each decoded frame's *actual* PTS (which ffmpeg gives you per-frame,
//! regardless of whether the source is CFR or VFR), we never do a
//! frame<->time conversion at all. The renderer asks "what does the caption
//! look like at t=8_432_100_000ns?" and gets an exact, drift-free answer.

use serde::{Deserialize, Serialize};

pub type TimeNs = i64;

/// A single word (or glyph-cluster) with its own timing. This is the unit
/// CapCut-style word-highlight / karaoke-fill animations key off of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub start_ns: TimeNs,
    pub end_ns: TimeNs,
}

impl Word {
    /// Fraction [0.0, 1.0] of how "spoken" this word is at time t.
    /// 0.0 before it starts, 1.0 once it's finished. Used for karaoke fills
    /// and per-word pop-in animations.
    pub fn progress_at(&self, t: TimeNs) -> f32 {
        if t <= self.start_ns {
            return 0.0;
        }
        if t >= self.end_ns {
            return 1.0;
        }
        let span = (self.end_ns - self.start_ns).max(1) as f32;
        (t - self.start_ns) as f32 / span
    }

    pub fn is_active_at(&self, t: TimeNs) -> bool {
        t >= self.start_ns && t < self.end_ns
    }
}

/// A caption "cue" — one on-screen line/block, made of one or more words.
/// A cue's own start/end is derived from its words but stored explicitly
/// so entrance/exit animations (which run slightly before/after the first/
/// last word) have something to key off of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub id: u64,
    pub start_ns: TimeNs,
    pub end_ns: TimeNs,
    pub words: Vec<Word>,
    /// Which named style template (see caption-style) renders this cue.
    pub style_id: String,
}

impl Cue {
    pub fn is_active_at(&self, t: TimeNs) -> bool {
        t >= self.start_ns && t < self.end_ns
    }

    pub fn active_word_index_at(&self, t: TimeNs) -> Option<usize> {
        self.words.iter().position(|w| w.is_active_at(t))
    }
}

/// The full timeline for a video: a time-sorted set of cues, queryable in
/// O(log n) by exact PTS.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Timeline {
    /// Invariant: sorted ascending by start_ns, and non-overlapping.
    /// Enforced in `Timeline::new` / `push_cue`.
    cues: Vec<Cue>,
}

#[derive(Debug, thiserror::Error)]
pub enum TimelineError {
    #[error("cue {new_id} [{new_start}..{new_end}) overlaps cue {existing_id} [{existing_start}..{existing_end})")]
    OverlappingCue {
        new_id: u64,
        new_start: TimeNs,
        new_end: TimeNs,
        existing_id: u64,
        existing_start: TimeNs,
        existing_end: TimeNs,
    },
}

impl Timeline {
    pub fn new() -> Self {
        Self { cues: Vec::new() }
    }

    pub fn from_cues(mut cues: Vec<Cue>) -> Result<Self, TimelineError> {
        cues.sort_by_key(|c| c.start_ns);
        let tl = Timeline { cues: Vec::new() };
        let mut tl = tl;
        for c in cues {
            tl.push_cue(c)?;
        }
        Ok(tl)
    }

    /// Insert a cue, keeping the vec sorted, rejecting temporal overlaps.
    /// Overlaps are rejected rather than silently resolved because a
    /// silent "last one wins" resolution is exactly the kind of implicit
    /// behavior that produces hard-to-debug drift later.
    pub fn push_cue(&mut self, cue: Cue) -> Result<(), TimelineError> {
        let idx = self.cues.partition_point(|c| c.start_ns < cue.start_ns);
        if let Some(prev) = idx.checked_sub(1).and_then(|i| self.cues.get(i)) {
            if prev.end_ns > cue.start_ns {
                return Err(TimelineError::OverlappingCue {
                    new_id: cue.id,
                    new_start: cue.start_ns,
                    new_end: cue.end_ns,
                    existing_id: prev.id,
                    existing_start: prev.start_ns,
                    existing_end: prev.end_ns,
                });
            }
        }
        if let Some(next) = self.cues.get(idx) {
            if cue.end_ns > next.start_ns {
                return Err(TimelineError::OverlappingCue {
                    new_id: cue.id,
                    new_start: cue.start_ns,
                    new_end: cue.end_ns,
                    existing_id: next.id,
                    existing_start: next.start_ns,
                    existing_end: next.end_ns,
                });
            }
        }
        self.cues.insert(idx, cue);
        Ok(())
    }

    /// The core query: O(log n) binary search for the cue active at exact
    /// time t. This is called once per rendered frame with that frame's
    /// real decoded PTS — never with a frame-index-derived time.
    pub fn cue_at(&self, t: TimeNs) -> Option<&Cue> {
        let idx = self.cues.partition_point(|c| c.start_ns <= t);
        if idx == 0 {
            return None;
        }
        let candidate = &self.cues[idx - 1];
        if candidate.is_active_at(t) {
            Some(candidate)
        } else {
            None
        }
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Cue> {
        self.cues.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start_ms: i64, end_ms: i64) -> Word {
        Word { text: text.into(), start_ns: start_ms * 1_000_000, end_ns: end_ms * 1_000_000 }
    }

    fn cue(id: u64, start_ms: i64, end_ms: i64, words: Vec<Word>) -> Cue {
        Cue { id, start_ns: start_ms * 1_000_000, end_ns: end_ms * 1_000_000, words, style_id: "default".into() }
    }

    #[test]
    fn binary_search_finds_exact_cue_at_arbitrary_pts() {
        let mut tl = Timeline::new();
        tl.push_cue(cue(1, 0, 1000, vec![word("hello", 0, 500), word("world", 500, 1000)])).unwrap();
        tl.push_cue(cue(2, 1200, 2000, vec![word("foo", 1200, 1600), word("bar", 1600, 2000)])).unwrap();

        // Query with a non-frame-aligned, "ugly" PTS like real decode gives you.
        let t = 733 * 1_000_000; // 733ms exactly, not a multiple of any frame duration
        let c = tl.cue_at(t).unwrap();
        assert_eq!(c.id, 1);
        assert_eq!(c.active_word_index_at(t), Some(1)); // "world"

        // Gap between cues (no caption on screen) must return None, not
        // the nearest cue — silently drawing captions during genuine gaps
        // is itself a form of desync.
        assert!(tl.cue_at(1100 * 1_000_000).is_none());

        let c2 = tl.cue_at(1600 * 1_000_000).unwrap();
        assert_eq!(c2.id, 2);
    }

    #[test]
    fn overlapping_cues_are_rejected_not_silently_resolved() {
        let mut tl = Timeline::new();
        tl.push_cue(cue(1, 0, 1000, vec![])).unwrap();
        let err = tl.push_cue(cue(2, 500, 1500, vec![])).unwrap_err();
        assert!(matches!(err, TimelineError::OverlappingCue { .. }));
    }

    #[test]
    fn word_progress_is_continuous_for_karaoke_fill() {
        let w = word("Alleluia", 1000, 2000);
        assert_eq!(w.progress_at(1000 * 1_000_000), 0.0);
        assert_eq!(w.progress_at(2000 * 1_000_000), 1.0);
        let mid = w.progress_at(1500 * 1_000_000);
        assert!((mid - 0.5).abs() < 0.001);
    }

    #[test]
    fn drift_never_accumulates_across_thousands_of_arbitrary_queries() {
        // Simulate querying at the exact PTS of ~2.5 hours of video at a
        // messy VFR-like cadence, and assert every single query into an
        // active cue's window returns that cue with zero error — because
        // we never convert through a frame count at all.
        let mut tl = Timeline::new();
        let mut t = 0i64;
        let mut id = 0u64;
        let mut cues = Vec::new();
        while t < 9_000 * 1000 {
            let dur = 400 + (id % 7) * 37; // irregular durations, ms
            cues.push(cue(id, t, t + dur as i64, vec![]));
            t += dur as i64 + 50; // gap between cues, ms
            id += 1;
        }
        for c in cues {
            tl.push_cue(c).unwrap();
        }
        for c in tl.iter() {
            let probe = c.start_ns + (c.end_ns - c.start_ns) / 2;
            assert_eq!(tl.cue_at(probe).unwrap().id, c.id);
        }
    }
}
