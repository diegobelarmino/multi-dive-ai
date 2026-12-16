//! Public Windows capture facade.

use crate::pipeline::{EmitReason, LatencySummary, PipelineError};
use mda_platform::{
    CaptureConfig, Frame, MonitorInfo, PlatformError, PlatformResult, ScreenCapture,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackend {
    Wgc,
    Gdi,
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("no monitors were reported by the operating system")]
    NoMonitors,
    #[error("monitor `{0}` was not found")]
    MonitorNotFound(String),
    #[error("invalid capture configuration: {0}")]
    InvalidConfig(String),
    #[error("Windows Graphics Capture failed: {0}")]
    Wgc(String),
    #[error("GDI fallback failed: {0}")]
    Gdi(String),
    #[error("frame encoding failed: {0}")]
    Encode(#[from] PipelineError),
    #[error("capture timed out")]
    Timeout,
}

/// A captured JPEG frame with provenance for the UI/diagnostics.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub monitor_id: String,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub backend: CaptureBackend,
    pub duration_ms: u64,
    pub jpeg: Vec<u8>,
    pub captured_at: SystemTime,
}

/// Windows screen capture engine. Constructing it initializes DPI awareness
/// once for the process; the capture call itself is stateless and may be moved
/// to a worker thread.
#[derive(Debug, Default, Clone)]
pub struct WindowsCapture;

impl WindowsCapture {
    pub fn new() -> Self {
        #[cfg(windows)]
        crate::windows_impl::init_process_dpi_awareness();
        Self
    }

    pub fn capture_encoded(
        &mut self,
        monitor_id: Option<&str>,
        config: &CaptureConfig,
    ) -> Result<CapturedFrame, CaptureError> {
        #[cfg(windows)]
        {
            crate::windows_impl::capture(monitor_id, config)
        }
        #[cfg(not(windows))]
        {
            let _ = (monitor_id, config);
            Err(CaptureError::Wgc(
                "Windows capture is only available on Windows".to_string(),
            ))
        }
    }

    pub fn list_monitors(&self) -> Result<Vec<MonitorInfo>, CaptureError> {
        #[cfg(windows)]
        {
            crate::windows_impl::list_monitors()
        }
        #[cfg(not(windows))]
        {
            Ok(Vec::new())
        }
    }
}

impl ScreenCapture for WindowsCapture {
    fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>> {
        self.list_monitors()
            .map_err(|err| PlatformError::Capture(err.to_string()))
    }

    fn capture(
        &mut self,
        monitor_id: Option<&str>,
        config: &CaptureConfig,
    ) -> PlatformResult<Frame> {
        let captured = self
            .capture_encoded(monitor_id, config)
            .map_err(|err| PlatformError::Capture(err.to_string()))?;
        Ok(Frame {
            monitor_id: captured.monitor_id,
            width: captured.width,
            height: captured.height,
            captured_at: captured.captured_at,
            bytes: captured.jpeg,
            changed: true,
        })
    }
}

/// Metadata summary used by IPC (no image bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSummary {
    pub monitor_id: String,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub backend: CaptureBackend,
    pub duration_ms: u64,
    pub jpeg_bytes: usize,
}

impl From<&CapturedFrame> for CaptureSummary {
    fn from(frame: &CapturedFrame) -> Self {
        Self {
            monitor_id: frame.monitor_id.clone(),
            width: frame.width,
            height: frame.height,
            source_width: frame.source_width,
            source_height: frame.source_height,
            backend: frame.backend,
            duration_ms: frame.duration_ms,
            jpeg_bytes: frame.jpeg.len(),
        }
    }
}

/// Default heartbeat used when no capture loop configuration is supplied.
pub const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(2);

/// Configuration for a persistent, change-gated capture loop.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    pub monitor_id: Option<String>,
    /// Sampling rate budget for the loop (clamped to 1..=15).
    pub fps: u32,
    /// Longest output JPEG edge in pixels (clamped to 320..=2560).
    pub max_edge: u32,
    pub jpeg_quality: u8,
    pub change_threshold: u8,
    pub heartbeat: Duration,
    /// Set to true from any thread to stop the loop promptly.
    pub stop: Arc<AtomicBool>,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            monitor_id: None,
            fps: 4,
            max_edge: 1280,
            jpeg_quality: 78,
            change_threshold: 4,
            heartbeat: DEFAULT_HEARTBEAT,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Running totals and latency telemetry for a capture stream.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamStats {
    pub frames_seen: u64,
    pub frames_emitted: u64,
    pub frames_skipped: u64,
    pub last_diff: u8,
    pub last_capture_ms: u64,
    pub last_encode_ms: u64,
    pub avg_tick_ms: f64,
    pub avg_emit_interval_ms: f64,
    #[serde(default)]
    pub recent_capture_ms: LatencySummary,
    #[serde(default)]
    pub recent_encode_ms: LatencySummary,
    #[serde(default)]
    pub recent_tick_ms: LatencySummary,
    #[serde(default)]
    pub recent_emit_interval_ms: LatencySummary,
}

/// One emitted (change-gated or heartbeat) frame from the capture loop.
#[derive(Debug, Clone)]
pub struct StreamUpdate {
    pub seq: u64,
    pub captured_at: SystemTime,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub monitor_id: String,
    pub backend: CaptureBackend,
    pub reason: EmitReason,
    pub diff: u8,
    pub capture_ms: u64,
    pub encode_ms: u64,
    pub stats: StreamStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamControl {
    Continue,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamSummary {
    pub frames_seen: u64,
    pub frames_emitted: u64,
    pub frames_skipped: u64,
    pub stop_requested: bool,
    pub duration_ms: u64,
    pub backend: Option<CaptureBackend>,
    pub stats: StreamStats,
}

/// Run a persistent capture loop on the calling thread, invoking `on_frame`
/// only for frames that pass the change gate or the heartbeat interval.
///
/// The native session (WGC/D3D11 or GDI fallback) stays alive between frames,
/// avoiding device/session creation per frame. Return `StreamControl::Stop`
/// from the callback (or set `options.stop`) to end the loop.
pub fn run_capture_stream<F>(
    options: StreamOptions,
    on_frame: F,
) -> Result<StreamSummary, CaptureError>
where
    F: FnMut(StreamUpdate) -> StreamControl,
{
    #[cfg(windows)]
    {
        crate::windows_impl::run_capture_stream(options, on_frame)
    }
    #[cfg(not(windows))]
    {
        let _ = (options, on_frame);
        Err(CaptureError::Wgc(
            "Windows capture is only available on Windows".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_dimensions_without_payload() {
        let frame = CapturedFrame {
            monitor_id: "display-0".to_string(),
            width: 1280,
            height: 720,
            source_width: 1920,
            source_height: 1080,
            backend: CaptureBackend::Wgc,
            duration_ms: 12,
            jpeg: vec![0xff, 0xd8, 0xff, 0xd9],
            captured_at: SystemTime::now(),
        };
        let summary = CaptureSummary::from(&frame);
        assert_eq!(summary.monitor_id, "display-0");
        assert_eq!(summary.width, 1280);
        assert_eq!(summary.jpeg_bytes, 4);
        assert_eq!(summary.backend, CaptureBackend::Wgc);
    }
}
