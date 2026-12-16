//! Manual probe for the persistent change-gated capture loop:
//! `cargo run -p mda-win --example stream_probe -- 3` (seconds).
//!
//! Prints every emitted frame's sequence, emit reason, capture/encode latency,
//! diff and running stats. Useful to verify the persistent WGC session and
//! heartbeat behavior on a real Windows desktop.

use mda_win::{run_capture_stream, StreamOptions, StreamStats};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_callback = stop.clone();
    let started = Instant::now();

    let options = StreamOptions {
        stop: stop.clone(),
        ..StreamOptions::default()
    };

    // Stop the loop from a watchdog thread after the requested duration.
    let watchdog = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        watchdog.store(true, Ordering::Relaxed);
    });

    let summary = run_capture_stream(options, move |update| {
        println!(
            "emit#{seq} t={elapsed:>4}ms reason={reason:?} backend={backend:?} src={sw}x{sh} out={w}x{h} jpeg={jpeg}B diff={diff} capture={cap}ms encode={enc}ms avgTick={tick:.1}ms",
            seq = update.seq,
            elapsed = started.elapsed().as_millis(),
            reason = update.reason,
            backend = update.backend,
            sw = update.source_width,
            sh = update.source_height,
            w = update.width,
            h = update.height,
            jpeg = update.jpeg.len(),
            diff = update.diff,
            cap = update.capture_ms,
            enc = update.encode_ms,
            tick = update.stats.avg_tick_ms,
        );
        if stop_for_callback.load(Ordering::Relaxed) {
            mda_win::StreamControl::Stop
        } else {
            mda_win::StreamControl::Continue
        }
    });

    match summary {
        Ok(summary) => {
            let StreamStats {
                frames_seen,
                frames_emitted,
                frames_skipped,
                last_diff,
                last_capture_ms,
                last_encode_ms,
                avg_tick_ms,
                avg_emit_interval_ms,
                ..
            } = summary.stats;
            println!(
                "summary: backend={:?} seen={frames_seen} emitted={frames_emitted} skipped={frames_skipped} last_diff={last_diff} last_capture_ms={last_capture_ms} last_encode_ms={last_encode_ms} avg_tick_ms={avg_tick_ms:.2} avg_emit_interval_ms={avg_emit_interval_ms:.1} duration_ms={} stop_requested={}",
                summary.backend, summary.duration_ms, summary.stop_requested
            );
        }
        Err(err) => {
            eprintln!("stream failed: {err}");
            std::process::exit(1);
        }
    }
}
