use caption_style::StyleTemplate;
use caption_timeline::Timeline;
use video_pipeline::{render_concurrent, validate_frame_continuity, DecodedFrameMeta};

fn main() {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();

    match cmd.as_str() {
        "check-timeline" => {
            let path = args.next().expect("usage: elitecaps check-timeline <cues.json>");
            let data = std::fs::read_to_string(&path).expect("read cues.json");
            let cues: Vec<caption_timeline::Cue> = serde_json::from_str(&data).expect("parse cues.json");
            match Timeline::from_cues(cues) {
                Ok(tl) => println!("OK: {} cues loaded, no overlaps.", tl.len()),
                Err(e) => {
                    eprintln!("REJECTED: {e}");
                    std::process::exit(1);
                }
            }
        }
        "bench-schedule" => {
            // Smoke-test the concurrent render scheduler + PTS continuity
            // check against a synthetic frame stream, without needing a
            // real video file or the ffmpeg/skia features.
            let n: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3000);
            let frames: Vec<DecodedFrameMeta> =
                (0..n).map(|i| DecodedFrameMeta { index: i, pts_ns: (i as i64) * 33_333_333 }).collect();

            validate_frame_continuity(&frames).expect("frame continuity check failed");

            let start = std::time::Instant::now();
            let results = render_concurrent(&frames, std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4), |m| m.index);
            let elapsed = start.elapsed();

            assert_eq!(results.len(), frames.len());
            println!("Scheduled+rendered {n} frames in {elapsed:?} ({:.1} fps-equivalent scheduling throughput)", n as f64 / elapsed.as_secs_f64());
        }
        _ => {
            eprintln!(
                "elitecaps — commands:\n  check-timeline <cues.json>   validate a caption timeline for overlaps\n  bench-schedule [n]           smoke-test the concurrent frame scheduler\n\nFull render (skia) and decode/encode (ffmpeg) commands land once those\nfeatures are built on a machine with libskia/libav available — see README."
            );
        }
    }

    let _ = StyleTemplate::capcut_default(); // keep dep referenced for now
}
