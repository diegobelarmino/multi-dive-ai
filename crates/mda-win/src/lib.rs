//! Windows perception backend for MultiDive AI.
//!
//! The frame pipeline (change gate, ring buffer, BGRA->JPEG) is pure Rust;
//! the native capture backend uses Windows Graphics Capture + D3D11 with a
//! GDI `BitBlt` fallback. The crate compiles on other platforms with stub
//! backends returning `Unsupported`, keeping the workspace portable.

pub mod capture;
pub mod hotkey;
pub mod input;
pub mod pipeline;
pub mod secret;
pub mod uia;

#[cfg(windows)]
mod windows_impl;

pub use capture::{
    run_capture_stream, CaptureBackend, CaptureError, CapturedFrame, StreamControl, StreamOptions,
    StreamStats, StreamSummary, StreamUpdate, WindowsCapture,
};
pub use hotkey::{register_global_stop_hotkey, GlobalStopHotkey, STOP_HOTKEY_LABEL};
pub use input::{
    execute_action, external_foreground_target, map_point_to_screen, ExecutionReport,
    ExternalTarget, InputError,
};
pub use secret::{validate_api_key, WindowsSecretStore};
