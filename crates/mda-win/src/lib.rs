//! Windows perception backend for MultiDive AI.
//!
//! The frame pipeline (change gate, ring buffer, BGRA->JPEG) is pure Rust;
//! the native capture backend uses Windows Graphics Capture + D3D11 with a
//! GDI `BitBlt` fallback. The crate compiles on other platforms with stub
//! backends returning `Unsupported`, keeping the workspace portable.

pub mod audio;
pub mod capture;
pub mod hooks;
pub mod hotkey;
pub mod input;
pub mod pipeline;
pub mod process_tree;
pub mod secret;
pub mod uia;
pub mod windows_list;

#[cfg(windows)]
mod windows_impl;

pub use audio::{downmix_to_mono_f32, encode_wav_pcm16, resample_linear, rms_level, WasapiCapture};
pub use capture::{
    run_capture_stream, CaptureBackend, CaptureError, CapturedFrame, StreamControl, StreamOptions,
    StreamStats, StreamSummary, StreamUpdate, WindowsCapture,
};
pub use hooks::{
    clear_takeover, register_input_hook, takeover_requested, DoubleEscapeTracker, HookEvent,
    InputHookGuard, InputKind, ESC_VK,
};
pub use hotkey::{register_global_stop_hotkey, GlobalStopHotkey, STOP_HOTKEY_LABEL};
pub use input::{
    execute_action, execute_action_sequence, external_foreground_target, map_point_to_screen,
    ExecutionReport, ExternalTarget, InputError,
};
pub use pipeline::{LatencySummary, LatencyWindow};
pub use process_tree::ProcessTreeGuard;
pub use secret::{validate_api_key, validate_stt_api_key, WindowsSecretStore};
pub use windows_list::{
    is_browser_process, list_visible_windows, sanitize_window_title, VisibleWindow,
    MAX_VISIBLE_WINDOWS,
};
