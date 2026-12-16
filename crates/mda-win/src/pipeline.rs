//! Platform-independent frame pipeline helpers.
//!
//! These run identically on every OS and are fully unit-tested without a
//! desktop session: BGRA -> RGB downscale, JPEG encoding, perceptual change
//! gate (sampled luma thumbnail) and a latest-frame-wins ring buffer.

use mda_platform::{CaptureConfig, Frame};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use thiserror::Error;

pub const THUMB_WIDTH: usize = 32;
pub const THUMB_HEIGHT: usize = 18;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PipelineError {
    #[error("frame buffer is too small for {width}x{height} BGRA pixels")]
    BufferTooSmall { width: u32, height: u32 },
    #[error("invalid frame dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("JPEG encoding failed: {0}")]
    Jpeg(String),
}

#[derive(Debug, Clone)]
pub struct EncodedJpeg {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Downscale a BGRA8 buffer to at most `max_edge` on its longest side and
/// encode it as JPEG. Alpha is ignored; BGRA channel order becomes RGB.
pub fn encode_bgra_to_jpeg(
    bgra: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
    quality: u8,
) -> Result<EncodedJpeg, PipelineError> {
    if width == 0 || height == 0 || max_edge == 0 {
        return Err(PipelineError::InvalidDimensions { width, height });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(PipelineError::InvalidDimensions { width, height })?;
    if bgra.len() < expected {
        return Err(PipelineError::BufferTooSmall { width, height });
    }

    let (out_width, out_height) = scaled_dimensions(width, height, max_edge);
    if out_width > u16::MAX as u32 || out_height > u16::MAX as u32 {
        return Err(PipelineError::InvalidDimensions {
            width: out_width,
            height: out_height,
        });
    }
    let rgb = resize_bgra_to_rgb(
        bgra,
        width as usize,
        height as usize,
        out_width as usize,
        out_height as usize,
    );
    let mut bytes = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut bytes, clamp_quality(quality));
    encoder
        .encode(
            &rgb,
            out_width as u16,
            out_height as u16,
            jpeg_encoder::ColorType::Rgb,
        )
        .map_err(|err| PipelineError::Jpeg(err.to_string()))?;
    Ok(EncodedJpeg {
        bytes,
        width: out_width,
        height: out_height,
    })
}

fn clamp_quality(quality: u8) -> u8 {
    quality.clamp(30, 95)
}

/// Scale dimensions preserving aspect ratio, longest side <= `max_edge`.
pub fn scaled_dimensions(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_edge {
        return (width, height);
    }
    let ratio = f64::from(max_edge) / f64::from(longest);
    let out_w = ((f64::from(width) * ratio).round() as u32).max(1);
    let out_h = ((f64::from(height) * ratio).round() as u32).max(1);
    (out_w.min(max_edge), out_h.min(max_edge))
}

/// Nearest-neighbour downscale + BGRA -> RGB conversion. Vision planners only
/// need readable UI text, and nearest sampling keeps this loop allocation-light.
pub fn resize_bgra_to_rgb(
    bgra: &[u8],
    src_width: usize,
    src_height: usize,
    dst_width: usize,
    dst_height: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; dst_width * dst_height * 3];
    for dy in 0..dst_height {
        let sy = ((dy * src_height) / dst_height).min(src_height - 1);
        let row = sy * src_width * 4;
        for dx in 0..dst_width {
            let sx = ((dx * src_width) / dst_width).min(src_width - 1);
            let p = row + sx * 4;
            let o = (dy * dst_width + dx) * 3;
            out[o] = bgra[p + 2]; // R
            out[o + 1] = bgra[p + 1]; // G
            out[o + 2] = bgra[p]; // B
        }
    }
    out
}

/// Sampled luma thumbnail used by the change gate.
pub fn luma_thumbnail(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut thumb = vec![0u8; THUMB_WIDTH * THUMB_HEIGHT];
    if width == 0 || height == 0 {
        return thumb;
    }
    let src_w = width as usize;
    let src_h = height as usize;
    if bgra.len() < src_w * src_h * 4 {
        return thumb;
    }
    for ty in 0..THUMB_HEIGHT {
        let sy = ((ty * src_h) / THUMB_HEIGHT).min(src_h - 1);
        for tx in 0..THUMB_WIDTH {
            let sx = ((tx * src_w) / THUMB_WIDTH).min(src_w - 1);
            let p = (sy * src_w + sx) * 4;
            let b = u32::from(bgra[p]);
            let g = u32::from(bgra[p + 1]);
            let r = u32::from(bgra[p + 2]);
            thumb[ty * THUMB_WIDTH + tx] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
    thumb
}

/// Mean absolute difference between two luma thumbnails (0..=255).
pub fn thumbnail_difference(a: &[u8], b: &[u8]) -> u8 {
    let len = a.len().min(b.len());
    if len == 0 {
        return 255;
    }
    let total: u32 = a
        .iter()
        .zip(b.iter())
        .take(len)
        .map(|(x, y)| u32::from(x.abs_diff(*y)))
        .sum();
    (total / len as u32).min(255) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitReason {
    First,
    Changed,
    Heartbeat,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateDecision {
    pub emit: bool,
    pub reason: EmitReason,
    /// Mean absolute luma difference against the last emitted frame.
    pub diff: u8,
}

/// Change gate with a heartbeat so a static screen still gets periodic frames.
#[derive(Debug, Clone)]
pub struct ChangeGate {
    threshold: u8,
    heartbeat: Duration,
    last_emitted: Option<Instant>,
    last_thumb: Option<Vec<u8>>,
}

impl ChangeGate {
    pub fn new(threshold: u8, heartbeat: Duration) -> Self {
        Self {
            threshold,
            heartbeat,
            last_emitted: None,
            last_thumb: None,
        }
    }

    pub fn from_config(config: &CaptureConfig) -> Self {
        Self::new(config.change_threshold, config.heartbeat)
    }

    pub fn evaluate(&mut self, thumb: Vec<u8>, now: Instant) -> GateDecision {
        if self.last_thumb.is_none() {
            self.commit(thumb, now);
            return GateDecision {
                emit: true,
                reason: EmitReason::First,
                diff: 0,
            };
        }

        let diff = thumbnail_difference(self.last_thumb.as_deref().unwrap_or_default(), &thumb);
        let changed = diff >= self.threshold.max(1);
        if changed {
            self.commit(thumb, now);
            return GateDecision {
                emit: true,
                reason: EmitReason::Changed,
                diff,
            };
        }

        let heartbeat_due = self
            .last_emitted
            .is_none_or(|last| now.saturating_duration_since(last) >= self.heartbeat);
        if heartbeat_due {
            self.commit(thumb, now);
            GateDecision {
                emit: true,
                reason: EmitReason::Heartbeat,
                diff,
            }
        } else {
            GateDecision {
                emit: false,
                reason: EmitReason::Unchanged,
                diff,
            }
        }
    }

    fn commit(&mut self, thumb: Vec<u8>, now: Instant) {
        self.last_emitted = Some(now);
        self.last_thumb = Some(thumb);
    }

    pub fn reset(&mut self) {
        self.last_emitted = None;
        self.last_thumb = None;
    }
}

/// Bounded latency summary over a recent sample window.
///
/// `p95_ms` uses the nearest-rank definition: rank = ceil(0.95 * samples),
/// clamped to `1..=samples`, picking the value at that 1-based rank in the
/// ascending sorted samples. An empty window reports all zeros.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencySummary {
    pub samples: u32,
    pub last_ms: u64,
    pub avg_ms: f64,
    pub min_ms: u64,
    pub max_ms: u64,
    pub p95_ms: u64,
}

/// Fixed-capacity sliding window of latency samples (in milliseconds).
///
/// Capacity is clamped to `1..=1024`. Recording past capacity evicts the
/// oldest sample.
#[derive(Debug, Clone)]
pub struct LatencyWindow {
    capacity: usize,
    samples: VecDeque<u64>,
}

impl LatencyWindow {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.clamp(1, 1024);
        Self {
            capacity,
            samples: VecDeque::with_capacity(capacity),
        }
    }

    pub fn record(&mut self, value_ms: u64) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(value_ms);
    }

    pub fn summary(&self) -> LatencySummary {
        if self.samples.is_empty() {
            return LatencySummary::default();
        }
        let count = self.samples.len();
        let mut sorted: Vec<u64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let sum: u128 = sorted.iter().map(|&value| u128::from(value)).sum();
        // Nearest-rank p95: ceil(95 * count / 100), clamped to 1..=count.
        let rank = (count as u64 * 95).div_ceil(100).max(1) as usize;
        LatencySummary {
            samples: count as u32,
            last_ms: self.samples.back().copied().unwrap_or(0),
            avg_ms: sum as f64 / count as f64,
            min_ms: sorted.first().copied().unwrap_or(0),
            max_ms: sorted.last().copied().unwrap_or(0),
            p95_ms: sorted[rank.min(count) - 1],
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// Bounded, newest-first ring of frames (latest-frame-wins streaming).
#[derive(Debug, Clone)]
pub struct FrameRing {
    capacity: usize,
    frames: VecDeque<Frame>,
}

impl FrameRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            frames: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn push(&mut self, frame: Frame) {
        self.frames.push_front(frame);
        while self.frames.len() > self.capacity {
            self.frames.pop_back();
        }
    }

    pub fn latest(&self) -> Option<&Frame> {
        self.frames.front()
    }

    /// Frames from newest to oldest.
    pub fn iter(&self) -> impl Iterator<Item = &Frame> {
        self.frames.iter()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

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

    fn fake_frame(monitor: &str) -> Frame {
        Frame {
            monitor_id: monitor.to_string(),
            width: 2,
            height: 1,
            captured_at: SystemTime::now(),
            bytes: vec![0xff, 0xd8, 1, 2],
            changed: true,
        }
    }

    #[test]
    fn scales_long_edge_preserving_aspect() {
        assert_eq!(scaled_dimensions(1920, 1080, 1280), (1280, 720));
        assert_eq!(scaled_dimensions(1080, 1920, 1280), (720, 1280));
        assert_eq!(scaled_dimensions(800, 600, 1280), (800, 600));
        assert_eq!(scaled_dimensions(4000, 100, 1280), (1280, 32));
    }

    #[test]
    fn resizes_and_swaps_bgra_to_rgb() {
        let bgra = solid_bgra(4, 2, 10, 20, 30);
        let rgb = resize_bgra_to_rgb(&bgra, 4, 2, 2, 1);
        assert_eq!(rgb.len(), 6);
        assert_eq!(rgb, vec![30, 20, 10, 30, 20, 10]);
    }

    #[test]
    fn encodes_valid_jpeg_with_bounded_dimensions() {
        let bgra = solid_bgra(1920, 1080, 40, 80, 120);
        let encoded = encode_bgra_to_jpeg(&bgra, 1920, 1080, 1280, 78).unwrap();
        assert_eq!((encoded.width, encoded.height), (1280, 720));
        assert!(encoded.bytes.len() > 100);
        assert_eq!(&encoded.bytes[..2], &[0xff, 0xd8]); // JPEG SOI
        assert_eq!(&encoded.bytes[encoded.bytes.len() - 2..], &[0xff, 0xd9]); // JPEG EOI
    }

    #[test]
    fn rejects_short_or_empty_buffers() {
        assert!(encode_bgra_to_jpeg(&[], 10, 10, 1280, 78).is_err());
        assert!(encode_bgra_to_jpeg(&[0; 16], 0, 4, 1280, 78).is_err());
        assert!(encode_bgra_to_jpeg(&[0; 16], 2, 2, 0, 78).is_err());
    }

    #[test]
    fn luma_thumbnail_detects_change_and_ignores_small_noise() {
        let dark = solid_bgra(64, 36, 0, 0, 0);
        let bright = solid_bgra(64, 36, 255, 255, 255);
        let dark_thumb = luma_thumbnail(&dark, 64, 36);
        let bright_thumb = luma_thumbnail(&bright, 64, 36);
        assert_eq!(dark_thumb.len(), THUMB_WIDTH * THUMB_HEIGHT);
        assert_eq!(thumbnail_difference(&dark_thumb, &dark_thumb), 0);
        assert!(thumbnail_difference(&dark_thumb, &bright_thumb) >= 200);
    }

    #[test]
    fn change_gate_first_changed_unchanged_and_heartbeat() {
        let start = Instant::now();
        let mut gate = ChangeGate::new(4, Duration::from_secs(2));
        let dark = vec![10u8; THUMB_WIDTH * THUMB_HEIGHT];
        let bright = vec![200u8; THUMB_WIDTH * THUMB_HEIGHT];

        let first = gate.evaluate(dark.clone(), start);
        assert_eq!(first.reason, EmitReason::First);
        assert!(first.emit);

        let unchanged = gate.evaluate(dark.clone(), start + Duration::from_millis(500));
        assert!(!unchanged.emit);
        assert_eq!(unchanged.reason, EmitReason::Unchanged);

        let changed = gate.evaluate(bright.clone(), start + Duration::from_millis(900));
        assert!(changed.emit);
        assert_eq!(changed.reason, EmitReason::Changed);
        assert!(changed.diff >= 4);

        let held = gate.evaluate(bright.clone(), start + Duration::from_millis(1500));
        assert!(!held.emit);

        let heartbeat = gate.evaluate(bright, start + Duration::from_millis(2901));
        assert!(heartbeat.emit);
        assert_eq!(heartbeat.reason, EmitReason::Heartbeat);
    }

    #[test]
    fn ring_buffer_keeps_newest_and_bounds_memory() {
        let mut ring = FrameRing::new(2);
        assert!(ring.is_empty());
        ring.push(fake_frame("a"));
        ring.push(fake_frame("b"));
        ring.push(fake_frame("c"));
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.latest().unwrap().monitor_id, "c");
        let ids: Vec<_> = ring.iter().map(|f| f.monitor_id.as_str()).collect();
        assert_eq!(ids, vec!["c", "b"]);
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn ring_capacity_is_at_least_one() {
        let mut ring = FrameRing::new(0);
        ring.push(fake_frame("a"));
        ring.push(fake_frame("b"));
        assert_eq!(ring.len(), 1);
        assert_eq!(ring.latest().unwrap().monitor_id, "b");
    }

    #[test]
    fn frame_timestamp_is_epoch_based() {
        let frame = fake_frame("a");
        let millis = frame.captured_at_ms();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(millis <= now + 1);
    }

    #[test]
    fn latency_window_empty_summary_is_zeroed() {
        let mut window = LatencyWindow::new(64);
        let summary = window.summary();
        assert_eq!(summary, LatencySummary::default());
        assert_eq!(summary.samples, 0);
        assert_eq!(summary.avg_ms, 0.0);
        assert_eq!(summary.p95_ms, 0);
        window.clear();
        assert_eq!(window.summary(), LatencySummary::default());
    }

    #[test]
    fn latency_window_reports_ordered_statistics() {
        let mut window = LatencyWindow::new(100);
        for value in 1..=100u64 {
            window.record(value);
        }
        let summary = window.summary();
        assert_eq!(summary.samples, 100);
        assert_eq!(summary.last_ms, 100);
        assert_eq!(summary.min_ms, 1);
        assert_eq!(summary.max_ms, 100);
        assert!((summary.avg_ms - 50.5).abs() < f64::EPSILON);
        // nearest-rank p95 for 100 samples is the 95th value.
        assert_eq!(summary.p95_ms, 95);
    }

    #[test]
    fn latency_window_is_bounded_and_evicts_oldest() {
        let mut window = LatencyWindow::new(3);
        for value in [10, 20, 30, 40] {
            window.record(value);
        }
        let summary = window.summary();
        assert_eq!(summary.samples, 3);
        assert_eq!(summary.last_ms, 40);
        assert_eq!(summary.min_ms, 20);
        assert_eq!(summary.max_ms, 40);
        assert_eq!(summary.avg_ms, 30.0);
        assert_eq!(summary.p95_ms, 40);
    }

    #[test]
    fn latency_window_capacity_is_clamped() {
        let mut single = LatencyWindow::new(0);
        single.record(5);
        single.record(9);
        let summary = single.summary();
        assert_eq!(summary.samples, 1);
        assert_eq!(summary.min_ms, 9);
        assert_eq!(summary.max_ms, 9);

        let mut capped = LatencyWindow::new(usize::MAX);
        for value in 0..1100u64 {
            capped.record(value);
        }
        assert_eq!(capped.summary().samples, 1024);
    }
}
