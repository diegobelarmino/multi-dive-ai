//! Portable operating-system seams.
//!
//! Every native backend (Windows first; macOS and Linux later) implements
//! these traits. Core crates never import OS-specific APIs directly.

use mda_core::{Action, NormalizedPoint};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("platform feature not available: {0}")]
    Unsupported(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("capture failed: {0}")]
    Capture(String),
    #[error("input injection failed: {0}")]
    Input(String),
    #[error("accessibility query failed: {0}")]
    Accessibility(String),
    #[error("audio error: {0}")]
    Audio(String),
    #[error("secret store error: {0}")]
    Secret(String),
    #[error("operation timed out")]
    Timeout,
    #[error("operation cancelled by user")]
    Cancelled,
    #[error("io error: {0}")]
    Io(String),
}

impl From<std::io::Error> for PlatformError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

pub type PlatformResult<T> = Result<T, PlatformError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub id: String,
    pub name: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub primary: bool,
}

/// Compressed screenshot ready to be sent to a vision model.
#[derive(Debug, Clone)]
pub struct Frame {
    pub monitor_id: String,
    pub width: u32,
    pub height: u32,
    pub captured_at: SystemTime,
    /// JPEG bytes (WIC on Windows). Kept in memory only.
    pub bytes: Vec<u8>,
    /// True when this frame was emitted before the heartbeat interval due to change.
    pub changed: bool,
}

impl Frame {
    pub fn captured_at_ms(&self) -> u128 {
        self.captured_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    }
}

/// Configuration for the change-gated capture loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    /// Maximum frames per second after change gating.
    pub fps: u32,
    /// Longest edge in pixels (downscale before JPEG encoding).
    pub max_edge: u32,
    /// JPEG quality (70..=90 recommended).
    pub jpeg_quality: u8,
    /// Thumbnail difference threshold (0..=255) below which frames are skipped.
    pub change_threshold: u8,
    /// Force a frame after this many seconds even if nothing changed.
    pub heartbeat: Duration,
    pub monitor_id: Option<String>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 4,
            max_edge: 1280,
            jpeg_quality: 78,
            change_threshold: 4,
            heartbeat: Duration::from_secs(2),
            monitor_id: None,
        }
    }
}

pub trait ScreenCapture {
    fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>>;
    /// Capture the target monitor as a JPEG frame (native capture or fallback).
    fn capture(
        &mut self,
        monitor_id: Option<&str>,
        config: &CaptureConfig,
    ) -> PlatformResult<Frame>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    /// Never inject input; only observe and narrate.
    Preview,
    /// Background UI Automation patterns without moving the physical pointer.
    Background,
    /// Foreground SendInput with user-takeover interruption.
    Drive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetWindow {
    pub title: String,
    pub process_name: Option<String>,
    pub pid: Option<u32>,
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Resolved screen region for a normalised action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedTarget {
    pub monitor_id: String,
    pub x: i32,
    pub y: i32,
}

pub trait InputDriver {
    /// Resolve normalised coordinates to screen pixels, validating monitor bounds.
    fn resolve(
        &self,
        point: NormalizedPoint,
        monitor_id: Option<&str>,
    ) -> PlatformResult<ResolvedTarget>;
    /// Execute an action using the requested mode. Implementations must check
    /// user takeover and revalidate the foreground/target before injecting input.
    fn execute(&mut self, action: &Action, mode: InputMode) -> PlatformResult<()>;
    /// Release any keys/buttons held by the agent (called on stop/takeover).
    fn release_all(&mut self) -> PlatformResult<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessibilityNode {
    pub id: String,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub bounds: Option<Rect>,
    pub enabled: bool,
    pub is_password: bool,
    pub children: Vec<AccessibilityNode>,
}

pub trait Accessibility {
    /// Snapshot the focused window's tree. Implementations must omit values of
    /// password fields and respect app exclusions.
    fn snapshot_focused(&self, max_depth: u32) -> PlatformResult<AccessibilityNode>;
}

#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// 16 kHz mono PCM16 is the default target format.
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptEvent {
    pub text: String,
    pub is_final: bool,
}

pub trait AudioCapture {
    fn start(&mut self) -> PlatformResult<()>;
    fn read_chunk(&mut self, timeout: Duration) -> PlatformResult<Option<AudioChunk>>;
    fn stop(&mut self) -> PlatformResult<()>;
}

pub trait Transcription {
    fn transcribe_partial(&mut self, chunk: &AudioChunk)
        -> PlatformResult<Option<TranscriptEvent>>;
    fn finish(&mut self) -> PlatformResult<Option<TranscriptEvent>>;
}

pub trait SpeechSynthesis {
    fn speak(&mut self, text: &str) -> PlatformResult<()>;
    fn stop(&mut self) -> PlatformResult<()>;
}

/// Overlay (annotations, pointer halo, session bar) drawn above all windows.
pub trait Overlay {
    fn show(&mut self) -> PlatformResult<()>;
    fn hide(&mut self) -> PlatformResult<()>;
    fn draw_annotation(&mut self, annotation: Annotation) -> PlatformResult<()>;
    fn clear(&mut self) -> PlatformResult<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Annotation {
    Ring {
        point: NormalizedPoint,
        label: Option<String>,
    },
    Arrow {
        from: NormalizedPoint,
        to: NormalizedPoint,
        label: Option<String>,
    },
    Text {
        point: NormalizedPoint,
        text: String,
    },
    ClickRipple {
        point: NormalizedPoint,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretKind {
    DeepSeekApiKey,
    SttApiKey,
    Other,
}

pub trait SecretStore {
    fn get(&self, kind: SecretKind) -> PlatformResult<Option<String>>;
    fn set(&self, kind: SecretKind, value: &str) -> PlatformResult<()>;
    fn delete(&self, kind: SecretKind) -> PlatformResult<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    KeyDown { key: u16 },
    KeyUp { key: u16 },
    MouseDown { button: u8, x: i32, y: i32 },
    MouseUp { button: u8, x: i32, y: i32 },
    MouseMove { x: i32, y: i32 },
    MouseWheel { delta: i32 },
}

/// Low-level input monitor used for user takeover and double-Esc stop.
pub trait InputMonitor {
    fn poll_events(&mut self) -> PlatformResult<Vec<InputEvent>>;
    fn register_double_escape(&mut self, max_interval: Duration) -> PlatformResult<()>;
}

/// Controls that only exist on some platforms. Used for honest doctor output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityReport {
    pub platform: String,
    pub screen_capture: bool,
    pub native_capture: bool,
    pub input_background: bool,
    pub input_drive: bool,
    pub accessibility: bool,
    pub audio_capture: bool,
    pub local_stt: bool,
    pub overlay: bool,
    pub secret_store: bool,
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mda_core::Action;

    struct FakeCapture;
    impl ScreenCapture for FakeCapture {
        fn monitors(&self) -> PlatformResult<Vec<MonitorInfo>> {
            Ok(vec![MonitorInfo {
                id: "primary".to_string(),
                name: Some("Fake".to_string()),
                x: 0,
                y: 0,
                width: 1000,
                height: 500,
                scale_factor: 1.0,
                primary: true,
            }])
        }

        fn capture(
            &mut self,
            monitor_id: Option<&str>,
            _config: &CaptureConfig,
        ) -> PlatformResult<Frame> {
            Ok(Frame {
                monitor_id: monitor_id.unwrap_or("primary").to_string(),
                width: 1000,
                height: 500,
                captured_at: SystemTime::now(),
                bytes: vec![0xff, 0xd8, 112, 101, 110, 112],
                changed: true,
            })
        }
    }

    #[test]
    fn traits_are_object_safe_and_usable_with_fakes() {
        let mut capture: Box<dyn ScreenCapture> = Box::new(FakeCapture);
        let monitors = capture.monitors().unwrap();
        assert_eq!(monitors.len(), 1);
        let frame = capture.capture(None, &CaptureConfig::default()).unwrap();
        assert_eq!(frame.monitor_id, "primary");
        assert!(frame.captured_at_ms() > 0);
    }

    #[test]
    fn default_capture_config_is_lightweight() {
        let cfg = CaptureConfig::default();
        assert_eq!(cfg.fps, 4);
        assert_eq!(cfg.max_edge, 1280);
        assert_eq!(cfg.heartbeat, Duration::from_secs(2));
    }

    #[test]
    fn action_is_send_and_platform_error_is_readable() {
        let action = Action::done("ok");
        let handle = std::thread::spawn(move || action.reason);
        assert_eq!(handle.join().unwrap().as_deref(), Some("ok"));
        let err = PlatformError::Unsupported("WGC".to_string());
        assert!(err.to_string().contains("WGC"));
    }
}
