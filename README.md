# elitecaps

A CapCut-style animated caption engine: word-level pop/karaoke animations,
CPU rasterization (Skia), single-pass decode→render→encode (no ffmpeg
subprocess mux/demux round trip). Goal is to fix caption drift and
output-length mismatch at the architecture level, then be fast on top of that.

## Why this exists

Burning animated captions via `ffmpeg` + `drawtext`/`ass` filters tends to
drift ("captions get later as the video plays") and sometimes produces an
output whose length doesn't match the source. Both symptoms trace back to
the same root cause: the pipeline converts wall-clock time into a frame
index (or re-derives timing across a demux → filter → remux boundary) at
least once, and every such conversion is a place for rounding error to
enter and accumulate.

**The fix isn't "render faster" — it's "never convert time into a frame
index at all."** Every frame is rendered against its own decoded PTS
(presentation timestamp, in nanoseconds), queried directly against a
caption timeline via binary search. There is exactly one time↔frame
conversion in the whole system: reading each frame's real PTS off the
decoder. Nothing downstream re-derives it.

## Status: what's real right now vs. what's next

This is a scaffold with working, tested core logic — not a finished
product. Built and tested in a sandboxed environment with no access to
Google's Skia mirror or system libav headers, so the parts that need those
are written but not yet compiled. Here's the honest breakdown:

| Crate | Status |
|---|---|
| `caption-timeline` | **Done + tested.** Nanosecond-based cue/word timeline, O(log n) exact-PTS lookup, overlap rejection. 4 tests, incl. a 9,000s-video drift-accumulation stress test. |
| `caption-style` | **Done + tested.** Pure keyframe evaluator (easing, pop-in scale, karaoke fill, cue fade). 4 tests, incl. a thread-safety/purity test. |
| `caption-render` | **Layout done + tested** (word-wrap, centering, multi-line stacking — 3 tests). **Skia rasterization written, behind `--features skia`, not yet compiled** — needs a built `skia-safe` binary, which needs network access this sandbox doesn't have. Build it on your dev machine. |
| `video-pipeline` | **Scheduling/validation done + tested.** PTS-continuity guard (catches VFR/duplicate-timestamp muxer artifacts before they become a wrong-length output) + a concurrent frame-render executor that guarantees output order == input order and 1:1 frame count. 5 tests. **ffmpeg decode/encode written as a design doc, behind `--features ffmpeg`, not yet compiled** — needs `libavformat/libavcodec/libavutil` dev headers. |
| `elitecaps-cli` | Two working commands (`check-timeline`, `bench-schedule`) that exercise the tested logic end to end. Full `render` command lands once the two features above are built. |

19/19 tests passing (`cargo test --workspace`).

## Next steps, in order

1. On a machine with real network + package access: `apt install
   libavformat-dev libavcodec-dev libavutil-dev libavfilter-dev`, then
   `cargo build --features ffmpeg` for `video-pipeline` and `--features
   skia` for `caption-render` (skia-safe will fetch/build Skia on first
   build — expect it to take a while).
2. Wire `ffmpeg_backend` (documented, unimplemented) to actually decode →
   call `render_concurrent` → `skia_backend::SkiaCpuRenderer` → encode.
   Audio packets pass through untouched, unmodified PTS — that's what
   keeps A/V sync intact without a separate re-sync step.
3. Feed it a real sermon video with a rough transcript and see where the
   layout/timing assumptions (line-wrap width, default style curves) need
   tuning against your actual content.
4. Style templates are just JSON (`StyleTemplate` derives `Serialize`) —
   once one CapCut-style animation works end-to-end, adding more is data,
   not new render code.

## Running the tests

```
cargo test --workspace
```

## Running the CLI now (no ffmpeg/skia features needed)

```
cargo run -p elitecaps-cli -- bench-schedule 5000
cargo run -p elitecaps-cli -- check-timeline path/to/cues.json
```
