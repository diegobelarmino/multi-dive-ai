//! Deterministic fixture tests for the platform-independent frame pipeline.
//!
//! Everything here uses synthetic BGRA buffers and explicit `Instant`s: no
//! real desktop capture, no OS hooks and no input injection.

use mda_platform::Frame;
use mda_win::pipeline::{
    encode_bgra_to_jpeg, luma_thumbnail, scaled_dimensions, thumbnail_difference, ChangeGate,
    EmitReason, FrameRing, THUMB_HEIGHT, THUMB_WIDTH,
};
use mda_win::{LatencySummary, LatencyWindow};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn solid_bgra(width: u32, height: u32, b: u8, g: u8, r: u8) -> Vec<u8> {
    let mut buf = vec![0u8; (width * height * 4) as usize];
    for pixel in buf.as_chunks_mut::<4>().0 {
        pixel[0] = b;
        pixel[1] = g;
        pixel[2] = r;
        pixel[3] = 255;
    }
    buf
}

fn frame(monitor: &str, captured_at_secs: u64, bytes: &[u8]) -> Frame {
    Frame {
        monitor_id: monitor.to_string(),
        width: 2,
        height: 2,
        captured_at: UNIX_EPOCH + Duration::from_secs(captured_at_secs),
        bytes: bytes.to_vec(),
        changed: true,
    }
}

#[test]
fn fixture_thumbnails_are_resolution_independent_for_solid_frames() {
    for (width, height) in [(320, 180), (160, 90), (64, 36)] {
        let dark = solid_bgra(width, height, 0, 0, 0);
        let bright = solid_bgra(width, height, 255, 255, 255);
        let dark_thumb = luma_thumbnail(&dark, width, height);
        let bright_thumb = luma_thumbnail(&bright, width, height);
        assert_eq!(dark_thumb.len(), THUMB_WIDTH * THUMB_HEIGHT);
        assert_eq!(bright_thumb.len(), THUMB_WIDTH * THUMB_HEIGHT);
        assert!(dark_thumb.iter().all(|&value| value == 0));
        assert!(bright_thumb.iter().all(|&value| value == 255));
        assert_eq!(thumbnail_difference(&dark_thumb, &bright_thumb), 255);
    }
}

#[test]
fn fixture_change_gate_first_unchanged_changed_and_heartbeat() {
    let start = Instant::now();
    let mut gate = ChangeGate::new(4, Duration::from_secs(2));

    let dark = solid_bgra(320, 180, 0, 0, 0);
    let dim = solid_bgra(320, 180, 2, 2, 2);
    let bright = solid_bgra(320, 180, 255, 255, 255);

    let dark_thumb = luma_thumbnail(&dark, 320, 180);
    let dim_thumb = luma_thumbnail(&dim, 320, 180);
    let bright_thumb = luma_thumbnail(&bright, 320, 180);
    assert_eq!(thumbnail_difference(&dark_thumb, &dim_thumb), 2);

    // First frame always emits.
    let first = gate.evaluate(dark_thumb.clone(), start);
    assert!(first.emit);
    assert_eq!(first.reason, EmitReason::First);
    assert_eq!(first.diff, 0);

    // Identical frame before the heartbeat: skipped.
    let unchanged = gate.evaluate(dark_thumb.clone(), start + Duration::from_millis(500));
    assert!(!unchanged.emit);
    assert_eq!(unchanged.reason, EmitReason::Unchanged);
    assert_eq!(unchanged.diff, 0);

    // Small noise (diff 2) stays below the threshold 4: skipped.
    let noise = gate.evaluate(dim_thumb, start + Duration::from_millis(900));
    assert!(!noise.emit);
    assert_eq!(noise.reason, EmitReason::Unchanged);
    assert_eq!(noise.diff, 2);

    // Bright change crosses the threshold: emitted and committed.
    let changed = gate.evaluate(bright_thumb.clone(), start + Duration::from_millis(1_000));
    assert!(changed.emit);
    assert_eq!(changed.reason, EmitReason::Changed);
    assert!(changed.diff >= 200);

    // Same bright frame before heartbeat: skipped.
    let held = gate.evaluate(bright_thumb.clone(), start + Duration::from_millis(1_500));
    assert!(!held.emit);
    assert_eq!(held.reason, EmitReason::Unchanged);

    // Unchanged frame after the heartbeat interval since the last emit: emitted.
    let heartbeat = gate.evaluate(bright_thumb, start + Duration::from_millis(3_001));
    assert!(heartbeat.emit);
    assert_eq!(heartbeat.reason, EmitReason::Heartbeat);
    assert_eq!(heartbeat.diff, 0);

    gate.reset();
    let after_reset = gate.evaluate(dark_thumb, start + Duration::from_millis(3_100));
    assert_eq!(after_reset.reason, EmitReason::First);
}

#[test]
fn fixture_jpeg_encoding_bounds_dimensions_and_is_deterministic() {
    let full_hd = solid_bgra(1920, 1080, 40, 80, 120);
    assert_eq!(scaled_dimensions(1920, 1080, 1280), (1280, 720));
    let first = encode_bgra_to_jpeg(&full_hd, 1920, 1080, 1280, 78).expect("1080p fixture");
    assert_eq!((first.width, first.height), (1280, 720));
    assert!(first.width <= 1280 && first.height <= 720);
    assert!(first.bytes.len() > 100);
    assert_eq!(&first.bytes[..2], &[0xff, 0xd8]); // JPEG SOI
    assert_eq!(&first.bytes[first.bytes.len() - 2..], &[0xff, 0xd9]); // JPEG EOI

    let second = encode_bgra_to_jpeg(&full_hd, 1920, 1080, 1280, 78).expect("1080p fixture");
    assert_eq!(first.bytes, second.bytes);

    let small = solid_bgra(320, 180, 10, 20, 30);
    assert_eq!(scaled_dimensions(320, 180, 1280), (320, 180));
    let encoded = encode_bgra_to_jpeg(&small, 320, 180, 1280, 78).expect("small fixture");
    assert_eq!((encoded.width, encoded.height), (320, 180));
    assert!(encoded.bytes.len() > 100);
    assert_eq!(&encoded.bytes[..2], &[0xff, 0xd8]);
    assert_eq!(&encoded.bytes[encoded.bytes.len() - 2..], &[0xff, 0xd9]);
}

#[test]
fn fixture_frame_ring_keeps_latest_frames_bounded() {
    let mut ring = FrameRing::new(2);
    assert!(ring.is_empty());

    ring.push(frame("display-0", 1, &[0xff, 0xd8, 1]));
    ring.push(frame("display-0", 2, &[0xff, 0xd8, 2]));
    ring.push(frame("display-0", 3, &[0xff, 0xd8, 3]));

    assert_eq!(ring.len(), 2);
    let latest = ring.latest().expect("latest frame");
    assert_eq!(
        latest.captured_at,
        SystemTime::UNIX_EPOCH + Duration::from_secs(3)
    );
    assert_eq!(latest.bytes, vec![0xff, 0xd8, 3]);
    let timestamps: Vec<SystemTime> = ring.iter().map(|item| item.captured_at).collect();
    assert_eq!(
        timestamps,
        vec![
            SystemTime::UNIX_EPOCH + Duration::from_secs(3),
            SystemTime::UNIX_EPOCH + Duration::from_secs(2),
        ]
    );

    ring.clear();
    assert!(ring.is_empty());
    assert!(ring.latest().is_none());
}

#[test]
fn fixture_latency_window_summary_and_eviction() {
    let mut empty = LatencyWindow::new(16);
    assert_eq!(empty.summary(), LatencySummary::default());
    let summary = empty.summary();
    assert_eq!(summary.samples, 0);
    assert_eq!(summary.last_ms, 0);
    assert_eq!(summary.avg_ms, 0.0);
    assert_eq!(summary.min_ms, 0);
    assert_eq!(summary.max_ms, 0);
    assert_eq!(summary.p95_ms, 0);
    empty.clear();
    assert_eq!(empty.summary(), LatencySummary::default());

    let mut hundred = LatencyWindow::new(128);
    for value in 1..=100u64 {
        hundred.record(value);
    }
    let summary = hundred.summary();
    assert_eq!(summary.samples, 100);
    assert_eq!(summary.last_ms, 100);
    assert_eq!(summary.min_ms, 1);
    assert_eq!(summary.max_ms, 100);
    assert!((summary.avg_ms - 50.5).abs() < f64::EPSILON);
    assert_eq!(summary.p95_ms, 95);

    // Bounded capacity evicts the oldest samples.
    let mut bounded = LatencyWindow::new(4);
    for value in [7u64, 1, 9, 3, 5] {
        bounded.record(value);
    }
    let summary = bounded.summary();
    assert_eq!(summary.samples, 4);
    assert_eq!(summary.last_ms, 5);
    assert_eq!(summary.min_ms, 1);
    assert_eq!(summary.max_ms, 9);
    assert_eq!(summary.avg_ms, 4.5);
    // Nearest-rank p95 for 4 samples: ceil(0.95 * 4) = 4th value -> 9.
    assert_eq!(summary.p95_ms, 9);

    bounded.clear();
    assert_eq!(bounded.summary(), LatencySummary::default());
}
