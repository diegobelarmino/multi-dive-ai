//! Windows foreground input injection for approved actions.
//!
//! Every action is validated before any input is injected, then the target
//! window is activated and its process must own the OS foreground window.
//! During execution a monitor thread watches for a double-Esc interruption and
//! the foreground process is re-verified between phases so user takeover wins.
//!
//! On non-Windows platforms the module compiles with stubs returning
//! [`InputError::Unsupported`].

use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_platform::MonitorInfo;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalTarget {
    handle: isize,
    pid: u32,
    title: String,
    /// Lowercase executable basename (e.g. `notepad.exe`) when observable.
    process_name: Option<String>,
    /// Window rectangle `(left, top, right, bottom)` at observation time.
    bounds: (i32, i32, i32, i32),
}

impl ExternalTarget {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn process_name(&self) -> Option<&str> {
        self.process_name.as_deref()
    }

    /// Window rectangle `(left, top, right, bottom)` observed with the target.
    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        self.bounds
    }

    #[cfg(windows)]
    pub(crate) fn handle(&self) -> isize {
        self.handle
    }

    pub fn handle_is_valid(&self) -> bool {
        if self.handle == 0 {
            return false;
        }
        #[cfg(windows)]
        {
            imp::is_window_handle(self.handle)
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    /// Identity check for approval binding: same top-level window, process,
    /// and exact window rectangle (a moved/resized window forces a new plan).
    pub fn same_window(&self, other: &Self) -> bool {
        self.handle == other.handle && self.pid == other.pid && self.bounds == other.bounds
    }

    #[cfg(test)]
    pub(crate) fn for_test(handle: isize, pid: u32, title: &str) -> Self {
        Self::for_test_with_bounds(handle, pid, title, (0, 0, 0, 0))
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_bounds(
        handle: isize,
        pid: u32,
        title: &str,
        bounds: (i32, i32, i32, i32),
    ) -> Self {
        Self {
            handle,
            pid,
            title: title.to_string(),
            process_name: None,
            bounds,
        }
    }

    #[doc(hidden)]
    pub fn for_test_with_process(handle: isize, pid: u32, title: &str, process_name: &str) -> Self {
        Self {
            handle,
            pid,
            title: title.to_string(),
            process_name: Some(process_name.to_string()),
            bounds: (0, 0, 0, 0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReport {
    pub input_events: usize,
    pub duration_ms: u64,
    pub interrupted_by: Option<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InputError {
    #[error("input injection is only available on Windows")]
    Unsupported,
    #[error("invalid action for execution: {0}")]
    InvalidAction(String),
    #[error("target window is unavailable: {0}")]
    TargetUnavailable(String),
    #[error("execution interrupted by user: {0}")]
    UserInterrupt(String),
    #[error("foreground target changed or disappeared: {0}")]
    TargetChanged(String),
    #[error("input injection failed: {0}")]
    Injection(String),
    #[error("unsupported key or hotkey: {0}")]
    UnsupportedKey(String),
    #[error("UI Automation failed: {0}")]
    UiAutomation(String),
}

/// Observe the current OS foreground window, returning it only when it belongs
/// to another process, is visible, has a non-empty title, and is not the
/// Windows shell desktop/taskbar (Progman/WorkerW/Shell_TrayWnd).
pub fn external_foreground_target() -> Option<ExternalTarget> {
    #[cfg(windows)]
    {
        imp::external_foreground_target()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Convert a normalized 0..=1000 point to absolute screen pixels using the
/// monitor's origin/size ([`NormalizedPoint::to_pixels`] + `monitor.x/y`).
pub fn map_point_to_screen(point: NormalizedPoint, monitor: &MonitorInfo) -> (i32, i32) {
    let (px, py) = point.to_pixels(monitor.width, monitor.height);
    let x = i64::from(monitor.x) + i64::from(px);
    let y = i64::from(monitor.y) + i64::from(py);
    (
        x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    )
}

/// Convert screen pixel coordinates into normalized absolute mouse coordinates
/// (`0..=65535`) for `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` over the
/// virtual screen rectangle `(left, top, width, height)`.
///
/// Uses the inclusive pixel range `[origin, origin + extent - 1]` as the
/// denominator with round-to-nearest and clamps points outside the virtual
/// screen. Degenerate extents (`<= 1`) map to `0`.
fn absolute_mouse_coords(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> (i32, i32) {
    fn axis(value: i32, origin: i32, extent: i32) -> i32 {
        if extent <= 1 {
            return 0;
        }
        let max_index = i64::from(extent) - 1;
        let relative = (i64::from(value) - i64::from(origin)).clamp(0, max_index);
        let scaled = (relative * 65_535 + max_index / 2) / max_index;
        scaled.clamp(0, 65_535) as i32
    }
    (axis(x, left, width), axis(y, top, height))
}

/// Activate `target`, verify the foreground process matches `target.pid`, then
/// inject one approved action and return.
///
/// All validation happens before any input is injected. If activation or
/// foreground verification fails, nothing is injected. Supported actions:
/// Click, DoubleClick, RightClick, Move, Type, Key, Hotkey, Scroll, Wait.
pub fn execute_action(
    action: &Action,
    target: &ExternalTarget,
    monitor: &MonitorInfo,
) -> Result<ExecutionReport, InputError> {
    #[cfg(windows)]
    {
        imp::execute_action(action, target, monitor)
    }
    #[cfg(not(windows))]
    {
        let _ = (action, target, monitor);
        Err(InputError::Unsupported)
    }
}

/// Execute a bounded sequence of approved actions (1..=8) as one execution.
///
/// Every action is validated before the target is activated or any input is
/// injected. On Windows the target is activated once and the takeover flag is
/// cleared once for the whole sequence; physical user input or double-Esc
/// during any action aborts the remaining actions with
/// [`InputError::UserInterrupt`] without resetting the flag between actions.
pub fn execute_action_sequence(
    actions: &[Action],
    target: &ExternalTarget,
    monitor: &MonitorInfo,
) -> Result<ExecutionReport, InputError> {
    #[cfg(windows)]
    {
        imp::execute_action_sequence(actions, target, monitor)
    }
    #[cfg(not(windows))]
    {
        let _ = (actions, target, monitor);
        Err(InputError::Unsupported)
    }
}

// Virtual-key codes (numeric so parsing stays portable across platforms).
const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_CAPITAL: u16 = 0x14;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_LWIN: u16 = 0x5B;
const VK_F1: u16 = 0x70;
#[cfg(test)]
const VK_F24: u16 = 0x87;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedKey {
    vk: u16,
    shift: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHotkey {
    modifiers: Vec<u16>,
    main_vk: u16,
}

fn named_virtual_key(lower: &str) -> Option<u16> {
    let vk = match lower {
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "backspace" | "back" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "space" => VK_SPACE,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" | "prior" => VK_PRIOR,
        "pagedown" | "pgdn" | "next" => VK_NEXT,
        "insert" | "ins" => VK_INSERT,
        "ctrl" | "control" => VK_CONTROL,
        "shift" => VK_SHIFT,
        "alt" | "menu" => VK_MENU,
        "win" | "meta" | "super" | "windows" | "cmd" => VK_LWIN,
        "capslock" | "caps_lock" => VK_CAPITAL,
        "printscreen" | "print_screen" | "prtsc" => VK_SNAPSHOT,
        _ => {
            if let Some(rest) = lower.strip_prefix('f') {
                if let Ok(number) = rest.parse::<u16>() {
                    if (1..=24).contains(&number) {
                        return Some(VK_F1 + (number - 1));
                    }
                }
            }
            return None;
        }
    };
    Some(vk)
}

fn parse_char_key(c: char) -> Result<ParsedKey, InputError> {
    if c.is_ascii_alphabetic() {
        return Ok(ParsedKey {
            vk: c.to_ascii_uppercase() as u16,
            shift: c.is_ascii_uppercase(),
        });
    }
    if c.is_ascii_digit() {
        return Ok(ParsedKey {
            vk: c as u16,
            shift: false,
        });
    }
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::VkKeyScanW;
        if let Ok(unit) = u16::try_from(u32::from(c)) {
            let scan = unsafe { VkKeyScanW(unit) };
            if scan != -1 {
                let code = scan as u16;
                let vk = code & 0x00FF;
                if vk != 0 {
                    return Ok(ParsedKey {
                        vk,
                        shift: (code & 0x0100) != 0,
                    });
                }
            }
        }
        Err(InputError::UnsupportedKey(c.to_string()))
    }
    #[cfg(not(windows))]
    {
        Err(InputError::UnsupportedKey(c.to_string()))
    }
}

/// Parse one key label into a virtual key plus whether Shift is required.
fn parse_virtual_key(raw: &str) -> Result<ParsedKey, InputError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(InputError::UnsupportedKey("empty key".to_string()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(vk) = named_virtual_key(&lower) {
        return Ok(ParsedKey { vk, shift: false });
    }
    let mut chars = trimmed.chars();
    let first = chars
        .next()
        .ok_or_else(|| InputError::UnsupportedKey(trimmed.to_string()))?;
    if chars.next().is_some() {
        return Err(InputError::UnsupportedKey(trimmed.to_string()));
    }
    parse_char_key(first)
}

/// Parse a `mod+mod+key` combination into deduplicated modifiers and the main
/// virtual key. A Shift requirement reported by `VkKeyScanW` is folded into the
/// modifier list.
fn parse_hotkey(raw: &str) -> Result<ParsedHotkey, InputError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(InputError::UnsupportedKey("empty hotkey".to_string()));
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(InputError::UnsupportedKey(trimmed.to_string()));
    }
    let mut modifiers: Vec<u16> = Vec::new();
    let mut main_token: Option<&str> = None;
    for part in parts {
        let lower = part.to_ascii_lowercase();
        let modifier = match lower.as_str() {
            "ctrl" | "control" => Some(VK_CONTROL),
            "shift" => Some(VK_SHIFT),
            "alt" | "menu" => Some(VK_MENU),
            "win" | "meta" | "super" => Some(VK_LWIN),
            _ => None,
        };
        if let Some(vk) = modifier {
            if !modifiers.contains(&vk) {
                modifiers.push(vk);
            }
        } else if main_token.is_some() {
            return Err(InputError::UnsupportedKey(trimmed.to_string()));
        } else {
            main_token = Some(part);
        }
    }
    let main_token = main_token.ok_or_else(|| InputError::UnsupportedKey(trimmed.to_string()))?;
    let mut main = parse_virtual_key(main_token)?;
    let single_ascii_alpha = {
        let mut chars = main_token.chars();
        matches!((chars.next(), chars.next()), (Some(c), None) if c.is_ascii_alphabetic())
    };
    // An uppercase letter in a chord (ctrl+S) names the same main key as
    // ctrl+s; Shift is only added when the user wrote an explicit `shift`
    // modifier (or when a punctuation key requires it).
    if single_ascii_alpha {
        main.shift = false;
    }
    if main.shift && !modifiers.contains(&VK_SHIFT) {
        modifiers.push(VK_SHIFT);
    }
    Ok(ParsedHotkey {
        modifiers,
        main_vk: main.vk,
    })
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
        GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
        IsWindowVisible, SetForegroundWindow, ShowWindow, WindowFromPoint, GA_ROOT,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE,
        WHEEL_DELTA,
    };

    const MAX_TYPE_CHUNK: usize = 64;
    const ESC_INTERRUPT_MESSAGE: &str = "Esc pressionado duas vezes";
    const USER_INPUT_INTERRUPT_MESSAGE: &str = "input físico do usuário detectado";

    fn activate_target(target: &ExternalTarget) -> Result<(), InputError> {
        if target.pid == std::process::id() {
            return Err(InputError::TargetUnavailable(
                "target belongs to the current process".to_string(),
            ));
        }
        if target.handle == 0 || !is_window_handle(target.handle) {
            return Err(InputError::TargetUnavailable(
                "target window handle is not valid".to_string(),
            ));
        }
        let window = hwnd(target.handle);
        let mut owner_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner_pid));
        }
        if owner_pid != target.pid {
            return Err(InputError::TargetUnavailable(format!(
                "target window handle now belongs to pid {owner_pid} (expected {})",
                target.pid
            )));
        }
        let mut current_bounds = RECT::default();
        if unsafe { GetWindowRect(window, &mut current_bounds) }.is_err()
            || (
                current_bounds.left,
                current_bounds.top,
                current_bounds.right,
                current_bounds.bottom,
            ) != target.bounds
        {
            return Err(InputError::TargetChanged(
                "target window moved or resized since plan approval; generate a new plan"
                    .to_string(),
            ));
        }
        unsafe {
            if IsIconic(window).as_bool() {
                let _ = ShowWindow(window, SW_RESTORE);
            }
            let _ = SetForegroundWindow(window);
        }
        let deadline = Instant::now() + Duration::from_millis(800);
        let mut next_retry = Instant::now() + Duration::from_millis(100);
        loop {
            if foreground_window_handle() == Some(target.handle) {
                return Ok(());
            }
            if Instant::now() >= next_retry && Instant::now() < deadline {
                // Foreground lock can refuse the first call; retry while our
                // process still owns the recent user input.
                unsafe {
                    let _ = SetForegroundWindow(window);
                }
                next_retry = Instant::now() + Duration::from_millis(100);
            }
            if Instant::now() >= deadline {
                return Err(InputError::TargetUnavailable(format!(
                    "could not bring target window {:#x} (pid {}) to the foreground",
                    target.handle, target.pid
                )));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn hwnd(handle: isize) -> HWND {
        HWND(handle as *mut c_void)
    }

    pub(super) fn is_window_handle(handle: isize) -> bool {
        if handle == 0 {
            return false;
        }
        unsafe { IsWindow(Some(hwnd(handle))).as_bool() }
    }

    fn is_shell_window_class(class: &str) -> bool {
        ["Progman", "WorkerW", "Shell_TrayWnd"]
            .iter()
            .any(|shell| class.eq_ignore_ascii_case(shell))
    }

    pub(super) fn external_foreground_target() -> Option<ExternalTarget> {
        crate::windows_impl::init_process_dpi_awareness();
        unsafe {
            let window = GetForegroundWindow();
            if window.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return None;
            }
            if !IsWindowVisible(window).as_bool() {
                return None;
            }
            let mut title_buf = [0u16; 512];
            let title_len = GetWindowTextW(window, &mut title_buf);
            if title_len <= 0 {
                return None;
            }
            let title_len = (title_len as usize).min(title_buf.len());
            let title = String::from_utf16_lossy(&title_buf[..title_len]);
            if title.trim().is_empty() {
                return None;
            }
            let mut class_buf = [0u16; 256];
            let class_len = GetClassNameW(window, &mut class_buf);
            if class_len > 0 {
                let class_len = (class_len as usize).min(class_buf.len());
                let class = String::from_utf16_lossy(&class_buf[..class_len]);
                if is_shell_window_class(&class) {
                    return None;
                }
            }
            let mut bounds = RECT::default();
            if GetWindowRect(window, &mut bounds).is_err() {
                return None;
            }
            Some(ExternalTarget {
                handle: window.0 as isize,
                pid,
                title,
                process_name: process_name_for_pid(pid),
                bounds: (bounds.left, bounds.top, bounds.right, bounds.bottom),
            })
        }
    }

    pub(super) fn process_name_for_pid(pid: u32) -> Option<String> {
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut size = buffer.len() as u32;
            let result = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            );
            let _ = CloseHandle(process);
            result.ok()?;
            let full = String::from_utf16_lossy(&buffer[..size as usize]);
            let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
            if base.is_empty() {
                None
            } else {
                Some(base.to_ascii_lowercase())
            }
        }
    }

    fn foreground_window_handle() -> Option<isize> {
        unsafe {
            let window = GetForegroundWindow();
            if window.0.is_null() {
                None
            } else {
                Some(window.0 as isize)
            }
        }
    }

    fn cursor_position() -> Result<(i32, i32), InputError> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }
            .map_err(|err| InputError::Injection(format!("GetCursorPos failed: {err}")))?;
        Ok((point.x, point.y))
    }

    struct EscMonitor {
        abort: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl EscMonitor {
        fn start() -> Self {
            let abort = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let thread_abort = Arc::clone(&abort);
            let thread_done = Arc::clone(&done);
            let handle = std::thread::spawn(move || {
                let mut was_pressed = false;
                let mut last_press: Option<Instant> = None;
                while !thread_done.load(Ordering::SeqCst) {
                    let state = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE)) } as u16;
                    let pressed = (state & 0x8000) != 0;
                    if pressed && !was_pressed {
                        let now = Instant::now();
                        if let Some(previous) = last_press {
                            if now.duration_since(previous) <= Duration::from_millis(600) {
                                thread_abort.store(true, Ordering::SeqCst);
                            }
                        }
                        last_press = Some(now);
                    }
                    was_pressed = pressed;
                    std::thread::sleep(Duration::from_millis(15));
                }
            });
            Self {
                abort,
                done,
                handle: Some(handle),
            }
        }

        fn aborted(&self) -> bool {
            self.abort.load(Ordering::SeqCst)
        }
    }

    impl Drop for EscMonitor {
        fn drop(&mut self) {
            self.done.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    struct ExecCtx<'a> {
        target: &'a ExternalTarget,
        monitor: &'a EscMonitor,
    }

    impl ExecCtx<'_> {
        fn check_abort(&self) -> Result<(), InputError> {
            if self.monitor.aborted() {
                Err(InputError::UserInterrupt(ESC_INTERRUPT_MESSAGE.to_string()))
            } else if crate::hooks::takeover_requested() {
                Err(InputError::UserInterrupt(
                    USER_INPUT_INTERRUPT_MESSAGE.to_string(),
                ))
            } else {
                Ok(())
            }
        }

        fn verify_foreground(&self) -> Result<(), InputError> {
            let current = foreground_window_handle();
            if current == Some(self.target.handle) {
                return Ok(());
            }
            let found = current
                .map(|handle| format!("{handle:#x}"))
                .unwrap_or_else(|| "none".to_string());
            Err(InputError::TargetChanged(format!(
                "foreground window changed (expected {:#x}, found {})",
                self.target.handle, found
            )))
        }

        /// Mouse clicks/wheel are delivered to the window under the cursor.
        /// Verify that the cursor point resolves (root ancestor) to the exact
        /// approved target window, never an overlapping/other window.
        fn verify_point_belongs_to_target(&self, x: i32, y: i32) -> Result<(), InputError> {
            self.verify_foreground()?;
            unsafe {
                let under = WindowFromPoint(POINT { x, y });
                if under.0.is_null() {
                    return Err(InputError::TargetChanged(format!(
                        "no window under point ({x}, {y})"
                    )));
                }
                let root = GetAncestor(under, GA_ROOT);
                if root.0 as isize != self.target.handle {
                    return Err(InputError::TargetChanged(format!(
                        "window under point ({x}, {y}) is not the target window"
                    )));
                }
            }
            Ok(())
        }
    }

    enum PreparedAction<'a> {
        Click {
            x: i32,
            y: i32,
        },
        DoubleClick {
            x: i32,
            y: i32,
        },
        RightClick {
            x: i32,
            y: i32,
        },
        Move {
            x: i32,
            y: i32,
        },
        Type {
            text: &'a str,
        },
        Key {
            vk: u16,
            shift: bool,
        },
        Hotkey {
            modifiers: Vec<u16>,
            main_vk: u16,
        },
        Scroll {
            point: Option<(i32, i32)>,
            amount: i32,
        },
        Wait {
            ms: u64,
        },
    }

    fn prepare_action<'a>(
        action: &'a Action,
        monitor: &MonitorInfo,
    ) -> Result<PreparedAction<'a>, InputError> {
        match action.kind {
            ActionKind::Click
            | ActionKind::DoubleClick
            | ActionKind::RightClick
            | ActionKind::Move => {
                let point = action.point.ok_or_else(|| {
                    InputError::InvalidAction(format!("{} requires a point", action.kind.as_str()))
                })?;
                let (x, y) = map_point_to_screen(point, monitor);
                Ok(match action.kind {
                    ActionKind::Click => PreparedAction::Click { x, y },
                    ActionKind::DoubleClick => PreparedAction::DoubleClick { x, y },
                    ActionKind::RightClick => PreparedAction::RightClick { x, y },
                    _ => PreparedAction::Move { x, y },
                })
            }
            ActionKind::Type => {
                let text = action
                    .text
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| {
                        InputError::InvalidAction("type requires non-empty text".to_string())
                    })?;
                Ok(PreparedAction::Type { text })
            }
            ActionKind::Key => {
                let raw = action
                    .key
                    .as_deref()
                    .filter(|key| !key.trim().is_empty())
                    .ok_or_else(|| {
                        InputError::InvalidAction("key requires a key value".to_string())
                    })?;
                let parsed = parse_virtual_key(raw)?;
                Ok(PreparedAction::Key {
                    vk: parsed.vk,
                    shift: parsed.shift,
                })
            }
            ActionKind::Hotkey => {
                let raw = action
                    .key
                    .as_deref()
                    .filter(|key| !key.trim().is_empty())
                    .ok_or_else(|| {
                        InputError::InvalidAction("hotkey requires a key combination".to_string())
                    })?;
                let parsed = parse_hotkey(raw)?;
                Ok(PreparedAction::Hotkey {
                    modifiers: parsed.modifiers,
                    main_vk: parsed.main_vk,
                })
            }
            ActionKind::Scroll => {
                let point = action
                    .point
                    .map(|point| map_point_to_screen(point, monitor));
                let amount = action.amount.unwrap_or(-3).clamp(-20, 20);
                Ok(PreparedAction::Scroll { point, amount })
            }
            ActionKind::Wait => {
                let ms = action.amount.unwrap_or(100).clamp(0, 5000) as u64;
                Ok(PreparedAction::Wait { ms })
            }
            ActionKind::Done | ActionKind::Ask => {
                Err(InputError::InvalidAction(action.kind.as_str().to_string()))
            }
        }
    }

    fn keyboard_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn vk_key_input(vk: u16, key_up: bool) -> INPUT {
        let flags = if key_up {
            KEYEVENTF_KEYUP
        } else {
            KEYBD_EVENT_FLAGS(0)
        };
        keyboard_input(vk, 0, flags)
    }

    fn unicode_input(unit: u16, key_up: bool) -> INPUT {
        let mut flags = KEYEVENTF_UNICODE;
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        keyboard_input(0, unit, flags)
    }

    fn mouse_input(flags: MOUSE_EVENT_FLAGS, mouse_data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<usize, InputError> {
        if inputs.is_empty() {
            return Ok(0);
        }
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(InputError::Injection(format!(
                "SendInput sent {sent} of {} events",
                inputs.len()
            )));
        }
        Ok(inputs.len())
    }

    fn absolute_mouse_input(dx: i32, dy: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn virtual_screen_bounds() -> Result<(i32, i32, i32, i32), InputError> {
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if width <= 0 || height <= 0 {
            return Err(InputError::Injection(format!(
                "virtual screen has invalid dimensions {width}x{height}"
            )));
        }
        Ok((left, top, width, height))
    }

    fn set_cursor(x: i32, y: i32) -> Result<(), InputError> {
        let (left, top, width, height) = virtual_screen_bounds()?;
        let (dx, dy) = absolute_mouse_coords(x, y, left, top, width, height);
        // Cursor placement intentionally uses an absolute SendInput mouse move
        // instead of SetCursorPos: SendInput events carry LLMHF_INJECTED, so
        // the low-level takeover hook ignores our own cursor move instead of
        // aborting the approved plan as physical user input.
        let input = absolute_mouse_input(dx, dy);
        send_inputs(&[input]).map(|_| ()).map_err(|err| match err {
            InputError::Injection(message) => {
                InputError::Injection(format!("SendInput absolute mouse move failed: {message}"))
            }
            other => other,
        })
    }

    #[derive(Clone, Copy)]
    enum MouseButton {
        Left,
        Right,
    }

    impl MouseButton {
        fn flags(self) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
            match self {
                Self::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                Self::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            }
        }
    }

    fn send_mouse_click(button: MouseButton) -> Result<usize, InputError> {
        let (down_flag, up_flag) = button.flags();
        let down = mouse_input(down_flag, 0);
        let up = mouse_input(up_flag, 0);
        let sent = unsafe { SendInput(&[down, up], size_of::<INPUT>() as i32) };
        if sent == 2 {
            return Ok(2);
        }
        if sent >= 1 {
            // The down event may have been inserted; always release the button.
            let _ = unsafe { SendInput(&[up], size_of::<INPUT>() as i32) };
        }
        Err(InputError::Injection(format!(
            "SendInput sent {sent} of 2 mouse events"
        )))
    }

    fn move_cursor(x: i32, y: i32, ctx: &ExecCtx<'_>) -> Result<usize, InputError> {
        ctx.check_abort()?;
        ctx.verify_foreground()?;
        set_cursor(x, y)?;
        Ok(0)
    }

    fn click(
        x: i32,
        y: i32,
        button: MouseButton,
        clicks: usize,
        ctx: &ExecCtx<'_>,
    ) -> Result<usize, InputError> {
        ctx.check_abort()?;
        ctx.verify_foreground()?;
        set_cursor(x, y)?;
        std::thread::sleep(Duration::from_millis(15));
        let mut events = 0usize;
        for index in 0..clicks {
            ctx.check_abort()?;
            ctx.verify_point_belongs_to_target(x, y)?;
            events += send_mouse_click(button)?;
            if index + 1 < clicks {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        Ok(events)
    }

    fn scroll(
        point: Option<(i32, i32)>,
        amount: i32,
        ctx: &ExecCtx<'_>,
    ) -> Result<usize, InputError> {
        ctx.check_abort()?;
        ctx.verify_foreground()?;
        if let Some((x, y)) = point {
            set_cursor(x, y)?;
        }
        if amount == 0 {
            return Ok(0);
        }
        ctx.check_abort()?;
        let (cursor_x, cursor_y) = match point {
            Some(position) => position,
            None => cursor_position()?,
        };
        ctx.verify_point_belongs_to_target(cursor_x, cursor_y)?;
        let delta = (amount * WHEEL_DELTA as i32) as u32;
        let input = mouse_input(MOUSEEVENTF_WHEEL, delta);
        send_inputs(&[input])
    }

    fn flush_chunk(
        chunk: &mut Vec<INPUT>,
        ctx: &ExecCtx<'_>,
        sent_total: &mut usize,
    ) -> Result<(), InputError> {
        if chunk.is_empty() {
            return Ok(());
        }
        ctx.check_abort()?;
        ctx.verify_foreground()?;
        *sent_total += send_inputs(chunk)?;
        chunk.clear();
        Ok(())
    }

    fn type_text(text: &str, ctx: &ExecCtx<'_>) -> Result<usize, InputError> {
        let mut sent_total = 0usize;
        let mut chunk: Vec<INPUT> = Vec::with_capacity(MAX_TYPE_CHUNK);
        for ch in text.chars() {
            let events: Vec<INPUT> = match ch {
                '\r' => continue,
                '\n' => vec![
                    vk_key_input(VK_RETURN, false),
                    vk_key_input(VK_RETURN, true),
                ],
                '\t' => vec![vk_key_input(VK_TAB, false), vk_key_input(VK_TAB, true)],
                _ => {
                    let mut buf = [0u16; 2];
                    let mut events = Vec::with_capacity(4);
                    for &unit in ch.encode_utf16(&mut buf).iter() {
                        events.push(unicode_input(unit, false));
                        events.push(unicode_input(unit, true));
                    }
                    events
                }
            };
            if chunk.len() + events.len() > MAX_TYPE_CHUNK {
                flush_chunk(&mut chunk, ctx, &mut sent_total)?;
            }
            chunk.extend(events);
            if chunk.len() >= MAX_TYPE_CHUNK {
                flush_chunk(&mut chunk, ctx, &mut sent_total)?;
            }
        }
        flush_chunk(&mut chunk, ctx, &mut sent_total)?;
        ctx.check_abort()?;
        Ok(sent_total)
    }

    fn execute_chord(
        modifiers: &[u16],
        main_vk: u16,
        ctx: &ExecCtx<'_>,
    ) -> Result<usize, InputError> {
        ctx.check_abort()?;
        ctx.verify_foreground()?;
        let mut held: Vec<u16> = Vec::new();
        let mut events = 0usize;
        let result: Result<usize, InputError> = (|| {
            for &modifier in modifiers {
                ctx.check_abort()?;
                ctx.verify_foreground()?;
                send_inputs(&[vk_key_input(modifier, false)])?;
                events += 1;
                held.push(modifier);
            }
            if !modifiers.is_empty() {
                std::thread::sleep(Duration::from_millis(10));
                ctx.check_abort()?;
                ctx.verify_foreground()?;
            }
            send_inputs(&[vk_key_input(main_vk, false)])?;
            events += 1;
            held.push(main_vk);
            send_inputs(&[vk_key_input(main_vk, true)])?;
            events += 1;
            held.pop();
            if !modifiers.is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
            while let Some(&modifier) = held.last() {
                send_inputs(&[vk_key_input(modifier, true)])?;
                events += 1;
                held.pop();
            }
            Ok(events)
        })();
        // Release any key that is still held after an error or interruption.
        for &vk in held.iter().rev() {
            let _ = send_inputs(&[vk_key_input(vk, true)]);
        }
        result
    }

    fn wait_ms(ms: u64, ctx: &ExecCtx<'_>) -> Result<usize, InputError> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            ctx.check_abort()?;
            ctx.verify_foreground()?;
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice = (deadline - now).min(Duration::from_millis(25));
            std::thread::sleep(slice);
        }
        Ok(0)
    }

    const MAX_SEQUENCE_ACTIONS: usize = 8;

    fn prepare_actions<'a>(
        actions: &'a [Action],
        monitor: &MonitorInfo,
    ) -> Result<Vec<PreparedAction<'a>>, InputError> {
        if actions.is_empty() {
            return Err(InputError::InvalidAction(
                "a sequência de ações está vazia".to_string(),
            ));
        }
        if actions.len() > MAX_SEQUENCE_ACTIONS {
            return Err(InputError::InvalidAction(format!(
                "a sequência excede o máximo de {MAX_SEQUENCE_ACTIONS} ações"
            )));
        }
        actions
            .iter()
            .map(|action| prepare_action(action, monitor))
            .collect()
    }

    fn run_prepared_actions(
        prepared: Vec<PreparedAction<'_>>,
        target: &ExternalTarget,
        started: Instant,
    ) -> Result<ExecutionReport, InputError> {
        // Start each approved execution with a clean takeover flag, before
        // activating the target. The UI click that initiated this command
        // predates it, while physical user input observed during
        // `activate_target` (which may retry `SetForegroundWindow` for up to
        // ~800 ms) must stay visible to the abort checks below. The flag is
        // therefore never cleared again after activation or inside the action
        // loop. The hook ignores synthetic/injected events, so only physical
        // user input sets it; validation errors above never reach this point.
        crate::hooks::clear_takeover();
        activate_target(target)?;
        let esc_monitor = EscMonitor::start();
        let ctx = ExecCtx {
            target,
            monitor: &esc_monitor,
        };
        ctx.verify_foreground()?;
        let mut total_events = 0usize;
        for prepared in prepared {
            // Between/at the start of each action, abort on either double-Esc
            // or physical takeover flagged during the previous action. The
            // takeover flag is never cleared inside the loop.
            ctx.check_abort()?;
            ctx.verify_foreground()?;
            let input_events = match prepared {
                PreparedAction::Click { x, y } => click(x, y, MouseButton::Left, 1, &ctx)?,
                PreparedAction::DoubleClick { x, y } => click(x, y, MouseButton::Left, 2, &ctx)?,
                PreparedAction::RightClick { x, y } => click(x, y, MouseButton::Right, 1, &ctx)?,
                PreparedAction::Move { x, y } => move_cursor(x, y, &ctx)?,
                PreparedAction::Type { text } => type_text(text, &ctx)?,
                PreparedAction::Key { vk, shift } => {
                    let modifiers: &[u16] = if shift { &[VK_SHIFT] } else { &[] };
                    execute_chord(modifiers, vk, &ctx)?
                }
                PreparedAction::Hotkey { modifiers, main_vk } => {
                    execute_chord(&modifiers, main_vk, &ctx)?
                }
                PreparedAction::Scroll { point, amount } => scroll(point, amount, &ctx)?,
                PreparedAction::Wait { ms } => wait_ms(ms, &ctx)?,
            };
            total_events += input_events;
        }
        Ok(ExecutionReport {
            input_events: total_events,
            duration_ms: started.elapsed().as_millis() as u64,
            interrupted_by: None,
        })
    }

    pub(super) fn execute_action(
        action: &Action,
        target: &ExternalTarget,
        monitor: &MonitorInfo,
    ) -> Result<ExecutionReport, InputError> {
        let started = Instant::now();
        let prepared = prepare_action(action, monitor)?;
        run_prepared_actions(vec![prepared], target, started)
    }

    pub(super) fn execute_action_sequence(
        actions: &[Action],
        target: &ExternalTarget,
        monitor: &MonitorInfo,
    ) -> Result<ExecutionReport, InputError> {
        let started = Instant::now();
        // Validate/prepare every action before activating the target or
        // injecting anything.
        let prepared = prepare_actions(actions, monitor)?;
        run_prepared_actions(prepared, target, started)
    }
}

/// Observe the lowercase executable basename for a process id (Windows only;
/// `None` elsewhere or when the process cannot be queried).
#[cfg(windows)]
pub(crate) fn process_name_for_pid(pid: u32) -> Option<String> {
    imp::process_name_for_pid(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mda_core::NormalizedPoint;
    use mda_platform::MonitorInfo;

    fn monitor(x: i32, y: i32, width: u32, height: u32) -> MonitorInfo {
        MonitorInfo {
            id: "test".to_string(),
            name: None,
            x,
            y,
            width,
            height,
            scale_factor: 1.0,
            primary: true,
        }
    }

    fn point(x: u16, y: u16) -> NormalizedPoint {
        NormalizedPoint::new(x, y).unwrap()
    }

    #[test]
    fn map_point_translates_to_screen_pixels() {
        let primary = monitor(0, 0, 1920, 1080);
        assert_eq!(map_point_to_screen(point(0, 0), &primary), (0, 0));
        assert_eq!(map_point_to_screen(point(500, 500), &primary), (960, 540));
        assert_eq!(
            map_point_to_screen(point(1000, 1000), &primary),
            (1919, 1079)
        );

        let negative = monitor(-1920, -1080, 1920, 1080);
        assert_eq!(map_point_to_screen(point(0, 0), &negative), (-1920, -1080));
        assert_eq!(
            map_point_to_screen(point(500, 500), &negative),
            (-960, -540)
        );
        assert_eq!(map_point_to_screen(point(1000, 1000), &negative), (-1, -1));

        let offset = monitor(1920, 200, 1000, 500);
        assert_eq!(map_point_to_screen(point(0, 0), &offset), (1920, 200));
        assert_eq!(map_point_to_screen(point(500, 500), &offset), (2420, 450));
        assert_eq!(map_point_to_screen(point(1000, 1000), &offset), (2919, 699));
    }

    #[test]
    fn absolute_mouse_coords_primary_screen_mapping() {
        assert_eq!(absolute_mouse_coords(0, 0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(
            absolute_mouse_coords(1919, 1079, 0, 0, 1920, 1080),
            (65_535, 65_535)
        );
        let (cx, cy) = absolute_mouse_coords(960, 540, 0, 0, 1920, 1080);
        assert!((cx - 32_768).abs() <= 64, "cx={cx}");
        assert!((cy - 32_768).abs() <= 64, "cy={cy}");
        let (next_x, _) = absolute_mouse_coords(961, 0, 0, 0, 1920, 1080);
        assert!(next_x > cx);
    }

    #[test]
    fn absolute_mouse_coords_negative_origin_multi_monitor() {
        assert_eq!(
            absolute_mouse_coords(-1920, -1080, -1920, -1080, 3840, 2160),
            (0, 0)
        );
        assert_eq!(
            absolute_mouse_coords(1919, 1079, -1920, -1080, 3840, 2160),
            (65_535, 65_535)
        );
        let (cx, cy) = absolute_mouse_coords(-1, -1, -1920, -1080, 3840, 2160);
        assert!((cx - 32_768).abs() <= 64, "cx={cx}");
        assert!((cy - 32_768).abs() <= 64, "cy={cy}");
    }

    #[test]
    fn absolute_mouse_coords_clamps_and_handles_degenerate_extents() {
        assert_eq!(
            absolute_mouse_coords(-10_000, 50_000, 0, 0, 1920, 1080),
            (0, 65_535)
        );
        assert_eq!(
            absolute_mouse_coords(50_000, -10_000, 0, 0, 1920, 1080),
            (65_535, 0)
        );
        assert_eq!(absolute_mouse_coords(500, 500, 0, 0, 0, 0), (0, 0));
        assert_eq!(absolute_mouse_coords(500, 500, 0, 0, 1, 1), (0, 0));
        assert_eq!(absolute_mouse_coords(500, 500, 0, 0, -5, 1080).0, 0);
        assert_eq!(absolute_mouse_coords(500, 500, 0, 0, 1920, -1).1, 0);
    }

    #[test]
    fn absolute_mouse_coords_round_trip_is_monotonic() {
        let left = -1920i32;
        let width = 3840i32;
        let mut previous = 0;
        for step in 0..=64 {
            let x = left + (width - 1) * step / 64;
            let (norm, _) = absolute_mouse_coords(x, 0, left, 0, width, 1080);
            assert!((0..=65_535).contains(&norm));
            assert!(norm >= previous);
            let back = left + ((i64::from(norm) * i64::from(width - 1) + 32_767) / 65_535) as i32;
            assert!((back - x).abs() <= 1, "x={x} norm={norm} back={back}");
            previous = norm;
        }
        assert_eq!(previous, 65_535);
    }

    #[test]
    fn parses_named_keys() {
        assert_eq!(
            parse_virtual_key("enter").unwrap(),
            ParsedKey {
                vk: VK_RETURN,
                shift: false
            }
        );
        assert_eq!(parse_virtual_key(" Return ").unwrap().vk, VK_RETURN);
        assert_eq!(parse_virtual_key("ESC").unwrap().vk, VK_ESCAPE);
        assert_eq!(parse_virtual_key("f24").unwrap().vk, VK_F24);
        assert_eq!(parse_virtual_key("F1").unwrap().vk, VK_F1);
        assert_eq!(parse_virtual_key("pageup").unwrap().vk, VK_PRIOR);
        assert_eq!(parse_virtual_key("pagedown").unwrap().vk, VK_NEXT);
        assert_eq!(parse_virtual_key("win").unwrap().vk, VK_LWIN);
        assert_eq!(parse_virtual_key("capslock").unwrap().vk, VK_CAPITAL);
        assert_eq!(parse_virtual_key("printscreen").unwrap().vk, VK_SNAPSHOT);
    }

    #[test]
    fn parses_letter_and_digit_keys() {
        assert_eq!(
            parse_virtual_key("a").unwrap(),
            ParsedKey {
                vk: b'A' as u16,
                shift: false
            }
        );
        assert_eq!(
            parse_virtual_key("Z").unwrap(),
            ParsedKey {
                vk: b'Z' as u16,
                shift: true
            }
        );
        assert_eq!(
            parse_virtual_key("z").unwrap(),
            ParsedKey {
                vk: b'Z' as u16,
                shift: false
            }
        );
        assert_eq!(parse_virtual_key("7").unwrap().vk, b'7' as u16);
    }

    #[test]
    fn parses_hotkeys_with_modifiers() {
        let combo = parse_hotkey("ctrl+s").unwrap();
        assert_eq!(combo.main_vk, b'S' as u16);
        assert_eq!(combo.modifiers, vec![VK_CONTROL]);

        let combo = parse_hotkey("ctrl+S").unwrap();
        assert_eq!(combo.main_vk, b'S' as u16);
        assert_eq!(combo.modifiers, vec![VK_CONTROL]);

        let combo = parse_hotkey("ctrl+shift+S").unwrap();
        assert_eq!(combo.main_vk, b'S' as u16);
        assert_eq!(combo.modifiers, vec![VK_CONTROL, VK_SHIFT]);

        let combo = parse_hotkey("ctrl + shift + t").unwrap();
        assert_eq!(combo.main_vk, b'T' as u16);
        assert_eq!(combo.modifiers, vec![VK_CONTROL, VK_SHIFT]);

        let combo = parse_hotkey("alt+enter").unwrap();
        assert_eq!(combo.main_vk, VK_RETURN);
        assert_eq!(combo.modifiers, vec![VK_MENU]);

        let combo = parse_hotkey("ctrl+ctrl+s").unwrap();
        assert_eq!(combo.modifiers, vec![VK_CONTROL]);

        assert!(matches!(
            parse_hotkey("ctrl").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
        assert!(matches!(
            parse_hotkey("ctrl+shift").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
        assert!(matches!(
            parse_hotkey("ctrl+").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
    }

    #[test]
    fn rejects_unsupported_keys() {
        assert!(matches!(
            parse_virtual_key("notakey").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
        assert!(matches!(
            parse_virtual_key("").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
        assert!(matches!(
            parse_virtual_key("f25").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
        assert!(matches!(
            parse_hotkey("ctrl+a+b").unwrap_err(),
            InputError::UnsupportedKey(_)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn parses_punctuation_via_vk_key_scan() {
        let dot = parse_virtual_key(".").unwrap();
        assert_ne!(dot.vk, 0);
        let question = parse_virtual_key("?").unwrap();
        assert_ne!(question.vk, 0);
    }

    #[cfg(windows)]
    #[test]
    fn execute_action_rejects_done_and_ask() {
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");
        let mon = monitor(0, 0, 1920, 1080);
        assert!(matches!(
            execute_action(&Action::done("done"), &target, &mon),
            Err(InputError::InvalidAction(kind)) if kind == "done"
        ));
        let ask = Action {
            kind: ActionKind::Ask,
            point: None,
            text: Some("which field?".to_string()),
            key: None,
            amount: None,
            reason: None,
        };
        assert!(matches!(
            execute_action(&ask, &target, &mon),
            Err(InputError::InvalidAction(kind)) if kind == "ask"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn execute_action_rejects_invalid_target_before_injection() {
        let mon = monitor(0, 0, 1920, 1080);
        let action = Action::click(point(500, 500));

        let zero_handle = ExternalTarget::for_test(0, 424_242, "Notepad");
        assert!(matches!(
            execute_action(&action, &zero_handle, &mon),
            Err(InputError::TargetUnavailable(_))
        ));
        assert!(!zero_handle.handle_is_valid());

        let own_pid = ExternalTarget::for_test(1, std::process::id(), "Self");
        assert!(matches!(
            execute_action(&action, &own_pid, &mon),
            Err(InputError::TargetUnavailable(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn execute_action_validates_fields_and_keys_before_activation() {
        let mon = monitor(0, 0, 1920, 1080);
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");

        let missing_point = Action {
            kind: ActionKind::Click,
            point: None,
            text: None,
            key: None,
            amount: None,
            reason: None,
        };
        assert!(matches!(
            execute_action(&missing_point, &target, &mon),
            Err(InputError::InvalidAction(_))
        ));

        let bad_key = Action {
            kind: ActionKind::Key,
            point: None,
            text: None,
            key: Some("definitely_not_a_key".to_string()),
            amount: None,
            reason: None,
        };
        assert!(matches!(
            execute_action(&bad_key, &target, &mon),
            Err(InputError::UnsupportedKey(_))
        ));

        let missing_text = Action {
            kind: ActionKind::Type,
            point: None,
            text: Some(String::new()),
            key: None,
            amount: None,
            reason: None,
        };
        assert!(matches!(
            execute_action(&missing_text, &target, &mon),
            Err(InputError::InvalidAction(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn execute_action_sequence_rejects_empty_and_oversized_sequences_before_activation() {
        let mon = monitor(0, 0, 1920, 1080);
        // Invalid target proves bounds rejection happens before activation.
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");

        let empty: [Action; 0] = [];
        assert!(matches!(
            execute_action_sequence(&empty, &target, &mon),
            Err(InputError::InvalidAction(_))
        ));

        let nine: Vec<Action> = (0..9).map(|_| Action::click(point(500, 500))).collect();
        assert!(matches!(
            execute_action_sequence(&nine, &target, &mon),
            Err(InputError::InvalidAction(_))
        ));

        // 8 actions are within bounds; validation passes and activation fails
        // for the invalid target without injecting anything.
        let eight: Vec<Action> = (0..8).map(|_| Action::click(point(500, 500))).collect();
        assert!(matches!(
            execute_action_sequence(&eight, &target, &mon),
            Err(InputError::TargetUnavailable(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn execute_action_sequence_validates_all_actions_before_activation() {
        let mon = monitor(0, 0, 1920, 1080);
        // Invalid target proves validation happens before activation.
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");
        let click = Action::click(point(500, 500));

        let with_done = [click.clone(), Action::done("done")];
        assert!(matches!(
            execute_action_sequence(&with_done, &target, &mon),
            Err(InputError::InvalidAction(kind)) if kind == "done"
        ));

        let ask = Action {
            kind: ActionKind::Ask,
            point: None,
            text: Some("which field?".to_string()),
            key: None,
            amount: None,
            reason: None,
        };
        let with_ask = [click.clone(), ask];
        assert!(matches!(
            execute_action_sequence(&with_ask, &target, &mon),
            Err(InputError::InvalidAction(kind)) if kind == "ask"
        ));

        let bad_key = Action {
            kind: ActionKind::Key,
            point: None,
            text: None,
            key: Some("definitely_not_a_key".to_string()),
            amount: None,
            reason: None,
        };
        let with_bad_key = [click, bad_key];
        assert!(matches!(
            execute_action_sequence(&with_bad_key, &target, &mon),
            Err(InputError::UnsupportedKey(_))
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn execute_action_sequence_is_unsupported_off_windows() {
        let mon = monitor(0, 0, 1920, 1080);
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");
        let actions = [Action::click(point(500, 500))];
        assert!(matches!(
            execute_action_sequence(&actions, &target, &mon),
            Err(InputError::Unsupported)
        ));
    }

    #[test]
    fn same_window_binds_handle_pid_and_bounds() {
        let base = ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (10, 20, 810, 620));
        let same = ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (10, 20, 810, 620));
        assert!(base.same_window(&same));
        assert_eq!(base.bounds(), (10, 20, 810, 620));

        // Different title alone does not invalidate identity.
        let other_title =
            ExternalTarget::for_test_with_bounds(0x1234, 4242, "Renamed", (10, 20, 810, 620));
        assert!(base.same_window(&other_title));

        for different in [
            ExternalTarget::for_test_with_bounds(0x1235, 4242, "Doc", (10, 20, 810, 620)),
            ExternalTarget::for_test_with_bounds(0x1234, 4243, "Doc", (10, 20, 810, 620)),
            ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (11, 20, 810, 620)),
            ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (10, 21, 810, 620)),
            ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (10, 20, 811, 620)),
            ExternalTarget::for_test_with_bounds(0x1234, 4242, "Doc", (10, 20, 810, 621)),
        ] {
            assert!(
                !base.same_window(&different),
                "expected mismatch for {different:?}"
            );
        }

        let default_bounds = ExternalTarget::for_test(0x1234, 4242, "Doc");
        assert_eq!(default_bounds.bounds(), (0, 0, 0, 0));
        assert!(!default_bounds.same_window(&base));

        let named = ExternalTarget::for_test_with_process(0x1234, 4242, "Doc", "notepad.exe");
        assert_eq!(named.process_name(), Some("notepad.exe"));
        assert_eq!(base.process_name(), None);
    }

    #[test]
    fn foreground_target_never_returns_own_process() {
        if let Some(target) = external_foreground_target() {
            assert_ne!(target.pid(), std::process::id());
            assert!(!target.title().is_empty());
        }
    }
}
