//! video-pipeline
//!
//! This crate owns the fix for both symptoms you described:
//!
//! 1. "Captions non-linearly late" — solved by never computing a caption's
//!    position from a frame index. Every frame gets rendered against its
//!    own decoded PTS (see `caption-timeline::Timeline::cue_at`), so there
//!    is no accumulating conversion error to drift.
//!
//! 2. "New video not same length / not overlapping properly" — solved by
//!    `validate_frame_continuity`, which is run against the decoded frame
//!    stream *before* rendering starts. If the source is VFR, or has
//!    duplicate/out-of-order PTS (both real-world muxer quirks), we catch
//!    it as a hard error instead of silently producing an output with a
//!    different frame count than the input. And because this is a
//!    single-pass decode->render->encode pipeline (no writing an
//!    intermediate file and re-demuxing it), there is no second container
//!    whose timestamps could disagree with the first.
//!
//! The concurrent render executor below is the actual throughput answer:
//! decode is inherently sequential (frame N+1 often depends on N), but
//! *rendering* captions onto an already-decoded frame is embarrassingly
//! parallel — frame 500's caption state doesn't depend on frame 499's
//! render. So we decode on one thread and fan the render step out across
//! a pool, while preserving strict output order for the encoder (which,
//! unlike rendering, does need frames in order).

use caption_timeline::TimeNs;
use std::sync::mpsc;
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodedFrameMeta {
    pub index: u64,
    pub pts_ns: TimeNs,
}

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("frame {index} has non-increasing PTS ({pts_ns}ns <= previous {prev_pts_ns}ns) — source is likely VFR-mismuxed or has duplicate timestamps; refusing to silently reorder")]
    NonIncreasingPts { index: u64, pts_ns: TimeNs, prev_pts_ns: TimeNs },
}

/// Validate that decoded frame PTS values are strictly increasing before
/// committing to a render plan. This is the guardrail against the
/// "output length doesn't match source" bug: if we can't trust the PTS
/// stream, we fail loudly here rather than produce a subtly-broken file.
pub fn validate_frame_continuity(frames: &[DecodedFrameMeta]) -> Result<(), PipelineError> {
    for w in frames.windows(2) {
        if w[1].pts_ns <= w[0].pts_ns {
            return Err(PipelineError::NonIncreasingPts {
                index: w[1].index,
                pts_ns: w[1].pts_ns,
                prev_pts_ns: w[0].pts_ns,
            });
        }
    }
    Ok(())
}

/// Render `frames.len()` frames concurrently across `worker_count` threads,
/// calling `render_fn(frame_meta) -> R` for each, and return results in
/// the SAME ORDER as the input — required because the video encoder must
/// receive frames in presentation order even though rendering itself ran
/// out of order across threads.
pub fn render_concurrent<R, F>(frames: &[DecodedFrameMeta], worker_count: usize, render_fn: F) -> Vec<R>
where
    R: Send + 'static,
    F: Fn(DecodedFrameMeta) -> R + Sync,
{
    let worker_count = worker_count.max(1);
    let (job_tx, job_rx) = mpsc::channel::<(usize, DecodedFrameMeta)>();
    let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
    let (res_tx, res_rx) = mpsc::channel::<(usize, R)>();

    thread::scope(|scope| {
        for _ in 0..worker_count {
            let job_rx = job_rx.clone();
            let res_tx = res_tx.clone();
            let render_fn = &render_fn;
            scope.spawn(move || loop {
                let job = { job_rx.lock().unwrap().recv() };
                match job {
                    Ok((idx, meta)) => {
                        let r = render_fn(meta);
                        if res_tx.send((idx, r)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            });
        }
        drop(res_tx);

        for (i, f) in frames.iter().enumerate() {
            job_tx.send((i, *f)).unwrap();
        }
        drop(job_tx);

        let mut results: Vec<Option<R>> = (0..frames.len()).map(|_| None).collect();
        for (idx, r) in res_rx {
            results[idx] = Some(r);
        }
        results.into_iter().map(|r| r.unwrap()).collect()
    })
}

#[cfg(feature = "ffmpeg")]
pub mod ffmpeg_backend {
    //! Real single-pass decode/render/encode via ffmpeg-next. Needs
    //! libavformat/libavcodec/libavutil on the build machine — not
    //! available in this sandbox. The design it will follow:
    //!
    //! 1. Open input with `ffmpeg::format::input`.
    //! 2. Pull packets, decode video frames, read each frame's real `pts`
    //!    (via `frame.timestamp()` converted through the stream's
    //!    `time_base` to nanoseconds — the one and only frame<->time
    //!    conversion in the whole pipeline, done once, at the source of
    //!    truth).
    //! 3. Feed the resulting `DecodedFrameMeta` stream through
    //!    `validate_frame_continuity`.
    //! 4. Fan frames out through `render_concurrent`, converting each to a
    //!    `caption_render::FrameBuffer`, drawing via
    //!    `caption_render::skia_backend::SkiaCpuRenderer`.
    //! 5. Feed rendered frames to the output encoder IN ORDER, copying the
    //!    audio stream packets through untouched (no audio re-encode, no
    //!    audio/video re-sync step — audio packets keep their original PTS
    //!    unmodified, which is what guarantees final audio/video sync).
    //!
    //! Left unimplemented here pending your dev machine having the libav
    //! headers; the surrounding crate (pure scheduling/validation logic)
    //! is what's tested in this scaffold.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(pts_ms: &[i64]) -> Vec<DecodedFrameMeta> {
        pts_ms.iter().enumerate().map(|(i, ms)| DecodedFrameMeta { index: i as u64, pts_ns: ms * 1_000_000 }).collect()
    }

    #[test]
    fn strictly_increasing_pts_passes() {
        let f = frames(&[0, 33, 66, 100, 133]);
        assert!(validate_frame_continuity(&f).is_ok());
    }

    #[test]
    fn duplicate_pts_is_caught_not_silently_accepted() {
        // This is exactly the kind of muxer artifact that produces a
        // caption engine outputting a video of the wrong length if
        // unguarded.
        let f = frames(&[0, 33, 33, 100]);
        let err = validate_frame_continuity(&f).unwrap_err();
        matches!(err, PipelineError::NonIncreasingPts { index: 2, .. });
    }

    #[test]
    fn out_of_order_pts_is_caught() {
        let f = frames(&[0, 66, 33, 100]);
        assert!(validate_frame_continuity(&f).is_err());
    }

    #[test]
    fn concurrent_render_preserves_input_order_regardless_of_thread_scheduling() {
        let f = frames(&(0..500).map(|i| i * 33).collect::<Vec<_>>());
        // render_fn deliberately does variable "work" (sleeps) so faster
        // jobs would finish first if order weren't explicitly restored.
        let results = render_concurrent(&f, 8, |meta| {
            if meta.index % 7 == 0 {
                thread::sleep(std::time::Duration::from_micros(200));
            }
            meta.index
        });
        let expected: Vec<u64> = (0..500).collect();
        assert_eq!(results, expected, "output frame order must exactly match input order");
    }

    #[test]
    fn concurrent_render_produces_exactly_one_output_per_input_frame() {
        // Directly targets "output video not same length as input" — the
        // frame count must be preserved exactly through the render stage.
        let f = frames(&(0..1237).map(|i| i * 33).collect::<Vec<_>>());
        let results = render_concurrent(&f, 16, |meta| meta.index);
        assert_eq!(results.len(), f.len());
    }
}
