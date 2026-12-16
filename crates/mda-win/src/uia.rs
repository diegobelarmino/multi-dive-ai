//! Bounded Windows UI Automation (UIA) accessibility snapshots and
//! Background-mode actions using UIA control patterns.
//!
//! Background execution never injects mouse or keyboard input: it never calls
//! `SendInput`, `SetCursorPos`, or activates the target window. Snapshots never
//! read `ValuePattern.CurrentValue` / legacy values, and password fields only
//! expose generic metadata (`is_password = true`, no name or automation id).
//!
//! On non-Windows platforms the public functions compile as stubs returning
//! [`InputError::Unsupported`].

use crate::input::{ExecutionReport, ExternalTarget, InputError};
use mda_core::{Action, ActionKind, NormalizedPoint};
use mda_platform::MonitorInfo;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityElement {
    pub depth: u32,
    pub control_type: String,
    pub name: String,
    pub automation_id: String,
    pub bounds: Option<AccessibilityBounds>,
    pub enabled: bool,
    pub offscreen: bool,
    pub is_password: bool,
    pub patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilitySnapshot {
    pub target_title: String,
    pub duration_ms: u64,
    pub total_visited: usize,
    pub truncated: bool,
    pub elements: Vec<AccessibilityElement>,
}

const MIN_SNAPSHOT_DEPTH: u32 = 1;
const MAX_SNAPSHOT_DEPTH: u32 = 6;
const MIN_SNAPSHOT_NODES: usize = 1;
const MAX_SNAPSHOT_NODES: usize = 200;
const MAX_NAME_CHARS: usize = 120;
const MAX_AUTOMATION_ID_CHARS: usize = 80;
const ACTION_MAX_DEPTH: u32 = 6;
const ACTION_MAX_NODES: usize = 400;

/// Ordered catalog of supported UIA pattern ids and stable snapshot names.
const PATTERN_CATALOG: [(&str, i32); 8] = [
    ("invoke", 10000),
    ("toggle", 10015),
    ("selection_item", 10010),
    ("expand_collapse", 10005),
    ("value", 10002),
    ("scroll", 10004),
    ("selection", 10001),
    ("text", 10014),
];

/// Bounded breadth-first snapshot of the target window's UIA subtree.
///
/// Never reads `CurrentValue` / ValuePattern values and never stores text
/// content. Password fields only expose `is_password = true` and generic
/// metadata. `max_depth` is clamped to `1..=6` and `max_nodes` to `1..=200`.
pub fn snapshot_target(
    target: &ExternalTarget,
    max_depth: u32,
    max_nodes: usize,
) -> Result<AccessibilitySnapshot, InputError> {
    #[cfg(windows)]
    {
        imp::snapshot_target(target, max_depth, max_nodes)
    }
    #[cfg(not(windows))]
    {
        let _ = (target, max_depth, max_nodes);
        Err(InputError::Unsupported)
    }
}

/// Execute an approved action using UI Automation control patterns on the
/// target window without mouse/keyboard injection.
///
/// The target handle, pid, and stored window bounds are revalidated before any
/// pattern call. Supported actions: Click, RightClick, Scroll and Wait.
/// DoubleClick (no faithful UIA pattern), Type, Key, Hotkey, Move, Done and Ask
/// are rejected with [`InputError::InvalidAction`] directing to Drive mode.
pub fn execute_action_background(
    action: &Action,
    target: &ExternalTarget,
    monitor: &MonitorInfo,
) -> Result<ExecutionReport, InputError> {
    #[cfg(windows)]
    {
        imp::execute_action_background(action, target, monitor)
    }
    #[cfg(not(windows))]
    {
        let _ = (action, target, monitor);
        Err(InputError::Unsupported)
    }
}

fn clamp_snapshot_limits(max_depth: u32, max_nodes: usize) -> (u32, usize) {
    (
        max_depth.clamp(MIN_SNAPSHOT_DEPTH, MAX_SNAPSHOT_DEPTH),
        max_nodes.clamp(MIN_SNAPSHOT_NODES, MAX_SNAPSHOT_NODES),
    )
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn control_type_name(raw: i32) -> String {
    let name = match raw {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        50039 => "SemanticZoom",
        50040 => "AppBar",
        other => return format!("Type({other})"),
    };
    name.to_string()
}

fn pattern_name(pattern_id: i32) -> Option<&'static str> {
    PATTERN_CATALOG
        .iter()
        .find(|(_, id)| *id == pattern_id)
        .map(|(name, _)| *name)
}

fn push_pattern(patterns: &mut Vec<String>, present: bool, pattern_id: i32) {
    if present {
        if let Some(name) = pattern_name(pattern_id) {
            patterns.push(name.to_string());
        }
    }
}

fn bounds_from_rect(left: i32, top: i32, right: i32, bottom: i32) -> Option<AccessibilityBounds> {
    let width = i64::from(right) - i64::from(left);
    let height = i64::from(bottom) - i64::from(top);
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(AccessibilityBounds {
        x: left,
        y: top,
        width: i32::try_from(width).ok()?,
        height: i32::try_from(height).ok()?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CandidateShape {
    bounds: AccessibilityBounds,
    depth: u32,
}

fn bounds_area(bounds: &AccessibilityBounds) -> u64 {
    if bounds.width <= 0 || bounds.height <= 0 {
        return 0;
    }
    u64::from(bounds.width as u32) * u64::from(bounds.height as u32)
}

fn rect_contains(bounds: &AccessibilityBounds, x: i32, y: i32) -> bool {
    let left = i64::from(bounds.x);
    let top = i64::from(bounds.y);
    let right = left + i64::from(bounds.width);
    let bottom = top + i64::from(bounds.height);
    let px = i64::from(x);
    let py = i64::from(y);
    px >= left && px < right && py >= top && py < bottom
}

fn containing_by_area(candidates: &[CandidateShape], x: i32, y: i32) -> Vec<usize> {
    let mut indexes: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| rect_contains(&candidate.bounds, x, y))
        .map(|(index, _)| index)
        .collect();
    indexes.sort_by_key(|&index| {
        let candidate = &candidates[index];
        (
            bounds_area(&candidate.bounds),
            std::cmp::Reverse(candidate.depth),
            index,
        )
    });
    indexes
}

#[cfg(test)]
fn choose_smallest_containing(candidates: &[CandidateShape], x: i32, y: i32) -> Option<usize> {
    containing_by_area(candidates, x, y).into_iter().next()
}

fn scroll_target_percent(current_percent: f64, amount: i32) -> Option<f64> {
    if !(0.0..=100.0).contains(&current_percent) {
        return None;
    }
    // Wheel-down (negative amount) moves the viewport down, increasing the
    // vertical scroll percentage toward 100.
    let delta = -f64::from(amount.clamp(-20, 20)) * 5.0;
    Some((current_percent + delta).clamp(0.0, 100.0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundActionKind {
    Click,
    RightClick,
    Scroll,
    Wait,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedBackgroundAction {
    kind: BackgroundActionKind,
    point: Option<NormalizedPoint>,
    scroll_amount: i32,
    wait_ms: u64,
}

fn prepare_background_action(action: &Action) -> Result<PreparedBackgroundAction, InputError> {
    match action.kind {
        ActionKind::DoubleClick => Err(InputError::InvalidAction(
            "DoubleClick não tem equivalente fiel em UI Automation; use o modo Drive.".to_string(),
        )),
        ActionKind::Click | ActionKind::RightClick => {
            let point = action.point.ok_or_else(|| {
                InputError::InvalidAction(format!(
                    "{} em Background requer um ponto aprovado; use o modo Drive.",
                    action.kind.as_str()
                ))
            })?;
            let kind = match action.kind {
                ActionKind::Click => BackgroundActionKind::Click,
                _ => BackgroundActionKind::RightClick,
            };
            Ok(PreparedBackgroundAction {
                kind,
                point: Some(point),
                scroll_amount: 0,
                wait_ms: 0,
            })
        }
        ActionKind::Scroll => {
            let point = action.point.ok_or_else(|| {
                InputError::InvalidAction(
                    "Scroll em Background requer um ponto aprovado; use o modo Drive.".to_string(),
                )
            })?;
            Ok(PreparedBackgroundAction {
                kind: BackgroundActionKind::Scroll,
                point: Some(point),
                scroll_amount: action.amount.unwrap_or(-3).clamp(-20, 20),
                wait_ms: 0,
            })
        }
        ActionKind::Wait => Ok(PreparedBackgroundAction {
            kind: BackgroundActionKind::Wait,
            point: None,
            scroll_amount: 0,
            wait_ms: action.amount.unwrap_or(100).clamp(0, 5000) as u64,
        }),
        ActionKind::Type
        | ActionKind::Key
        | ActionKind::Hotkey
        | ActionKind::Move
        | ActionKind::Done
        | ActionKind::Ask => Err(InputError::InvalidAction(format!(
            "Ação `{}` não é suportada em Background; use o modo Drive.",
            action.kind.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: i32, y: i32, width: i32, height: i32) -> AccessibilityBounds {
        AccessibilityBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn snapshot_limits_are_clamped() {
        assert_eq!(clamp_snapshot_limits(0, 0), (1, 1));
        assert_eq!(clamp_snapshot_limits(4, 80), (4, 80));
        assert_eq!(clamp_snapshot_limits(99, 9999), (6, 200));
    }

    #[test]
    fn control_types_map_friendly_names_and_fallback() {
        assert_eq!(control_type_name(50000), "Button");
        assert_eq!(control_type_name(50004), "Edit");
        assert_eq!(control_type_name(50032), "Window");
        assert_eq!(control_type_name(50020), "Text");
        assert_eq!(control_type_name(50007), "ListItem");
        assert_eq!(control_type_name(50002), "CheckBox");
        assert_eq!(control_type_name(50030), "Document");
        assert_eq!(control_type_name(50033), "Pane");
        assert_eq!(control_type_name(50099), "Type(50099)");
    }

    #[test]
    fn pattern_catalog_lists_supported_patterns_in_order() {
        let names: Vec<&str> = PATTERN_CATALOG.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            vec![
                "invoke",
                "toggle",
                "selection_item",
                "expand_collapse",
                "value",
                "scroll",
                "selection",
                "text"
            ]
        );
        assert_eq!(pattern_name(10000), Some("invoke"));
        assert_eq!(pattern_name(10004), Some("scroll"));
        assert_eq!(pattern_name(10014), Some("text"));
        assert_eq!(pattern_name(99999), None);
    }

    #[test]
    fn truncates_by_char_count() {
        assert_eq!(truncate_chars("abc", 5), "abc");
        assert_eq!(truncate_chars("abcdef", 3), "abc");
        let unicode = "é".repeat(130);
        assert_eq!(truncate_chars(&unicode, 120).chars().count(), 120);
    }

    #[test]
    fn rect_bounds_require_positive_size() {
        assert_eq!(
            bounds_from_rect(10, 20, 110, 70),
            Some(bounds(10, 20, 100, 50))
        );
        assert_eq!(bounds_from_rect(10, 20, 10, 70), None);
        assert_eq!(bounds_from_rect(10, 20, 110, 20), None);
        assert_eq!(bounds_from_rect(110, 20, 10, 70), None);
        assert_eq!(bounds_from_rect(i32::MIN, 0, i32::MAX, 1), None);
    }

    #[test]
    fn rectangle_contains_uses_half_open_bounds() {
        let rect = bounds(10, 20, 100, 50);
        assert!(rect_contains(&rect, 10, 20));
        assert!(rect_contains(&rect, 109, 69));
        assert!(!rect_contains(&rect, 9, 20));
        assert!(!rect_contains(&rect, 10, 19));
        assert!(!rect_contains(&rect, 110, 20));
        assert!(!rect_contains(&rect, 10, 70));
        assert!(!rect_contains(&bounds(0, 0, 0, 0), 0, 0));
    }

    #[test]
    fn picks_smallest_containing_candidate_preferring_depth() {
        let candidates = [
            CandidateShape {
                bounds: bounds(0, 0, 1000, 800),
                depth: 1,
            },
            CandidateShape {
                bounds: bounds(0, 0, 200, 100),
                depth: 2,
            },
            CandidateShape {
                bounds: bounds(0, 0, 200, 100),
                depth: 3,
            },
            CandidateShape {
                bounds: bounds(500, 500, 50, 50),
                depth: 4,
            },
        ];
        assert_eq!(choose_smallest_containing(&candidates, 50, 50), Some(2));
        assert_eq!(choose_smallest_containing(&candidates, 520, 520), Some(3));
        assert_eq!(choose_smallest_containing(&candidates, 999, 799), Some(0));
        assert_eq!(choose_smallest_containing(&candidates, 2000, 2000), None);

        let ordered = containing_by_area(&candidates, 50, 50);
        assert_eq!(ordered, vec![2, 1, 0]);
    }

    #[test]
    fn scroll_amount_direction_and_clamping() {
        assert_eq!(scroll_target_percent(50.0, -3), Some(65.0));
        assert_eq!(scroll_target_percent(50.0, 3), Some(35.0));
        assert_eq!(scroll_target_percent(95.0, -10), Some(100.0));
        assert_eq!(scroll_target_percent(5.0, 10), Some(0.0));
        assert_eq!(scroll_target_percent(50.0, -100), Some(100.0));
        assert_eq!(scroll_target_percent(-1.0, -3), None);
        assert_eq!(scroll_target_percent(101.0, -3), None);
    }

    #[test]
    fn background_action_preparation_rejects_unsupported_kinds() {
        let point = NormalizedPoint::new(500, 500).unwrap();
        for kind in [
            ActionKind::Type,
            ActionKind::Key,
            ActionKind::Hotkey,
            ActionKind::Move,
            ActionKind::Done,
            ActionKind::Ask,
        ] {
            let action = Action {
                kind,
                point: Some(point),
                text: Some("text".to_string()),
                key: Some("enter".to_string()),
                amount: None,
                reason: None,
            };
            match prepare_background_action(&action) {
                Err(InputError::InvalidAction(message)) => {
                    assert!(message.contains("Drive"), "unexpected message: {message}");
                }
                other => panic!("expected InvalidAction for {kind:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn background_action_preparation_requires_points_and_clamps_values() {
        let point = NormalizedPoint::new(250, 750).unwrap();
        let click = Action::click(point);
        let prepared = prepare_background_action(&click).unwrap();
        assert_eq!(prepared.kind, BackgroundActionKind::Click);
        assert_eq!(prepared.point, Some(point));

        let missing_point = Action {
            kind: ActionKind::Click,
            point: None,
            text: None,
            key: None,
            amount: None,
            reason: None,
        };
        assert!(matches!(
            prepare_background_action(&missing_point),
            Err(InputError::InvalidAction(_))
        ));

        let scroll = Action {
            kind: ActionKind::Scroll,
            point: Some(point),
            text: None,
            key: None,
            amount: Some(-99),
            reason: None,
        };
        let prepared = prepare_background_action(&scroll).unwrap();
        assert_eq!(prepared.kind, BackgroundActionKind::Scroll);
        assert_eq!(prepared.scroll_amount, -20);

        let scroll_without_point = Action {
            kind: ActionKind::Scroll,
            point: None,
            text: None,
            key: None,
            amount: None,
            reason: None,
        };
        assert!(matches!(
            prepare_background_action(&scroll_without_point),
            Err(InputError::InvalidAction(_))
        ));

        let wait = Action {
            kind: ActionKind::Wait,
            point: None,
            text: None,
            key: None,
            amount: Some(9999),
            reason: None,
        };
        let prepared = prepare_background_action(&wait).unwrap();
        assert_eq!(prepared.kind, BackgroundActionKind::Wait);
        assert_eq!(prepared.wait_ms, 5000);
    }

    #[cfg(windows)]
    #[test]
    fn background_rejects_unsupported_actions_before_target_validation() {
        use crate::input::ExternalTarget;
        use mda_platform::MonitorInfo;

        let monitor = MonitorInfo {
            id: "test".to_string(),
            name: None,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        };
        let target = ExternalTarget::for_test(0, 424_242, "Notepad");
        let point = NormalizedPoint::new(500, 500).unwrap();
        for kind in [
            ActionKind::DoubleClick,
            ActionKind::Type,
            ActionKind::Key,
            ActionKind::Hotkey,
            ActionKind::Move,
            ActionKind::Done,
            ActionKind::Ask,
        ] {
            let action = Action {
                kind,
                point: Some(point),
                text: Some("text".to_string()),
                key: Some("enter".to_string()),
                amount: None,
                reason: None,
            };
            assert!(matches!(
                execute_action_background(&action, &target, &monitor),
                Err(InputError::InvalidAction(_))
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn background_validates_target_before_com_for_click_and_wait() {
        use crate::input::ExternalTarget;
        use mda_platform::MonitorInfo;

        let monitor = MonitorInfo {
            id: "test".to_string(),
            name: None,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        };
        let click = Action::click(NormalizedPoint::new(500, 500).unwrap());
        let wait = Action {
            kind: ActionKind::Wait,
            point: None,
            text: None,
            key: None,
            amount: Some(50),
            reason: None,
        };
        for target in [
            ExternalTarget::for_test(0, 424_242, "Notepad"),
            ExternalTarget::for_test(1, std::process::id(), "Self"),
        ] {
            assert!(matches!(
                execute_action_background(&click, &target, &monitor),
                Err(InputError::TargetUnavailable(_))
            ));
            assert!(matches!(
                execute_action_background(&wait, &target, &monitor),
                Err(InputError::TargetUnavailable(_))
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn snapshot_validates_target_before_com() {
        use crate::input::ExternalTarget;

        for target in [
            ExternalTarget::for_test(0, 424_242, "Notepad"),
            ExternalTarget::for_test(1, std::process::id(), "Self"),
        ] {
            assert!(matches!(
                snapshot_target(&target, 4, 80),
                Err(InputError::TargetUnavailable(_))
            ));
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_PartiallyExpanded,
        IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
        IUIAutomationInvokePattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
        IUIAutomationSelectionPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern,
        IUIAutomationTreeWalker, IUIAutomationValuePattern, ScrollAmount_LargeDecrement,
        ScrollAmount_LargeIncrement, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement,
        ScrollAmount_SmallIncrement, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
        UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_SelectionPatternId, UIA_TextPatternId,
        UIA_TogglePatternId, UIA_ValuePatternId,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, GetWindowThreadProcessId, IsWindow,
    };

    const ESC_INTERRUPT_MESSAGE: &str = "Esc pressionado duas vezes";
    const USER_INPUT_INTERRUPT_MESSAGE: &str = "input físico do usuário detectado";

    fn hwnd(handle: isize) -> HWND {
        HWND(handle as *mut c_void)
    }

    fn is_window_handle(handle: isize) -> bool {
        if handle == 0 {
            return false;
        }
        unsafe { IsWindow(Some(hwnd(handle))).as_bool() }
    }

    struct ComGuard {
        should_uninitialize: bool,
    }

    impl ComGuard {
        fn init() -> Result<Self, InputError> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninitialize: false,
                })
            } else if hr.is_ok() {
                Ok(Self {
                    should_uninitialize: true,
                })
            } else {
                Err(InputError::UiAutomation(format!(
                    "CoInitializeEx failed: {hr:?}"
                )))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninitialize {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn create_automation() -> Result<IUIAutomation, InputError> {
        unsafe {
            CoCreateInstance(
                &CUIAutomation,
                None::<&windows::core::IUnknown>,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|err| {
            InputError::UiAutomation(format!("CoCreateInstance(CUIAutomation) failed: {err}"))
        })
    }

    #[derive(Default)]
    struct EscWatch {
        was_pressed: bool,
        last_press: Option<Instant>,
    }

    impl EscWatch {
        fn check(&mut self) -> Result<(), InputError> {
            if crate::hooks::takeover_requested() {
                return Err(InputError::UserInterrupt(
                    USER_INPUT_INTERRUPT_MESSAGE.to_string(),
                ));
            }
            let state = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) } as u16;
            let pressed = (state & 0x8000) != 0;
            if pressed && !self.was_pressed {
                let now = Instant::now();
                if let Some(previous) = self.last_press {
                    if now.duration_since(previous) <= Duration::from_millis(600) {
                        return Err(InputError::UserInterrupt(ESC_INTERRUPT_MESSAGE.to_string()));
                    }
                }
                self.last_press = Some(now);
            }
            self.was_pressed = pressed;
            Ok(())
        }
    }

    fn validate_target_identity(target: &ExternalTarget) -> Result<(), InputError> {
        if target.pid() == std::process::id() {
            return Err(InputError::TargetUnavailable(
                "target belongs to the current process".to_string(),
            ));
        }
        let handle = target.handle();
        if handle == 0 || !is_window_handle(handle) {
            return Err(InputError::TargetUnavailable(
                "target window handle is not valid".to_string(),
            ));
        }
        let window = hwnd(handle);
        let mut owner_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner_pid));
        }
        if owner_pid != target.pid() {
            return Err(InputError::TargetUnavailable(format!(
                "target window handle now belongs to pid {owner_pid} (expected {})",
                target.pid()
            )));
        }
        Ok(())
    }

    fn validate_target_bounds(target: &ExternalTarget) -> Result<(), InputError> {
        if !is_window_handle(target.handle()) {
            return Err(InputError::TargetUnavailable(
                "target window handle is not valid".to_string(),
            ));
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(hwnd(target.handle()), &mut rect) }
            .map_err(|err| InputError::UiAutomation(format!("GetWindowRect failed: {err}")))?;
        let current = (rect.left, rect.top, rect.right, rect.bottom);
        if current != target.bounds() {
            return Err(InputError::TargetChanged(format!(
                "target window bounds changed since approval (approved {:?}, current {:?})",
                target.bounds(),
                current
            )));
        }
        Ok(())
    }

    fn validate_target(target: &ExternalTarget) -> Result<(), InputError> {
        validate_target_identity(target)?;
        validate_target_bounds(target)
    }

    fn verify_element_pid(
        element: &IUIAutomationElement,
        expected_pid: u32,
    ) -> Result<(), InputError> {
        let pid = unsafe { element.CurrentProcessId() }
            .map_err(|err| InputError::UiAutomation(format!("CurrentProcessId failed: {err}")))?;
        let pid = pid as u32;
        if pid != expected_pid {
            return Err(InputError::TargetChanged(format!(
                "UI Automation element belongs to pid {pid} (expected {expected_pid})"
            )));
        }
        Ok(())
    }

    fn root_element(
        automation: &IUIAutomation,
        target: &ExternalTarget,
    ) -> Result<IUIAutomationElement, InputError> {
        let root = unsafe { automation.ElementFromHandle(hwnd(target.handle())) }
            .map_err(|err| InputError::UiAutomation(format!("ElementFromHandle failed: {err}")))?;
        verify_element_pid(&root, target.pid())?;
        Ok(root)
    }

    fn walker(automation: &IUIAutomation) -> Result<IUIAutomationTreeWalker, InputError> {
        unsafe { automation.ControlViewWalker() }
            .map_err(|err| InputError::UiAutomation(format!("ControlViewWalker failed: {err}")))
    }

    fn detect_patterns(element: &IUIAutomationElement) -> Vec<String> {
        let mut patterns = Vec::new();
        unsafe {
            let present = element
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_InvokePatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_TogglePatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
                .is_ok();
            push_pattern(&mut patterns, present, UIA_SelectionItemPatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .is_ok();
            push_pattern(&mut patterns, present, UIA_ExpandCollapsePatternId.0);

            // Detection only: never call ValuePattern.CurrentValue.
            let present = element
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_ValuePatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_ScrollPatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationSelectionPattern>(UIA_SelectionPatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_SelectionPatternId.0);

            let present = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .is_ok();
            push_pattern(&mut patterns, present, UIA_TextPatternId.0);
        }
        patterns
    }

    fn element_to_accessibility(
        element: &IUIAutomationElement,
        depth: u32,
        inherited_password: bool,
    ) -> AccessibilityElement {
        let control_type = unsafe { element.CurrentControlType() }
            .map(|id| control_type_name(id.0))
            .unwrap_or_else(|_| control_type_name(0));
        // Fail closed: if the password property cannot be read, treat the
        // element (and its subtree) as password-protected.
        let own_password = unsafe { element.CurrentIsPassword() }
            .map(|value| value.as_bool())
            .unwrap_or(true);
        let is_password = inherited_password || own_password;
        let enabled = unsafe { element.CurrentIsEnabled() }
            .map(|value| value.as_bool())
            .unwrap_or(false);
        let offscreen = unsafe { element.CurrentIsOffscreen() }
            .map(|value| value.as_bool())
            .unwrap_or(false);
        let bounds = unsafe { element.CurrentBoundingRectangle() }
            .ok()
            .and_then(|rect| bounds_from_rect(rect.left, rect.top, rect.right, rect.bottom));
        let (name, automation_id) = if is_password {
            (String::new(), String::new())
        } else {
            let name = unsafe { element.CurrentName() }
                .map(|value| truncate_chars(&value.to_string(), MAX_NAME_CHARS))
                .unwrap_or_default();
            let automation_id = unsafe { element.CurrentAutomationId() }
                .map(|value| truncate_chars(&value.to_string(), MAX_AUTOMATION_ID_CHARS))
                .unwrap_or_default();
            (name, automation_id)
        };
        let patterns = detect_patterns(element);
        AccessibilityElement {
            depth,
            control_type,
            name,
            automation_id,
            bounds,
            enabled,
            offscreen,
            is_password,
            patterns,
        }
    }

    pub(super) fn snapshot_target(
        target: &ExternalTarget,
        max_depth: u32,
        max_nodes: usize,
    ) -> Result<AccessibilitySnapshot, InputError> {
        let started = Instant::now();
        validate_target_identity(target)?;
        let (max_depth, max_nodes) = clamp_snapshot_limits(max_depth, max_nodes);
        let _com = ComGuard::init()?;
        let automation = create_automation()?;
        let root = root_element(&automation, target)?;
        let walker = walker(&automation)?;

        let mut elements = Vec::new();
        let mut total_visited = 0usize;
        let mut truncated = false;
        let mut queue: VecDeque<(IUIAutomationElement, u32, bool)> = VecDeque::new();
        queue.push_back((root, 0, false));

        while let Some((element, depth, inherited_password)) = queue.pop_front() {
            if elements.len() >= max_nodes {
                truncated = true;
                break;
            }
            let node = element_to_accessibility(&element, depth, inherited_password);
            let child_inherits_password = node.is_password;
            elements.push(node);
            total_visited += 1;

            let Some(first_child) = (unsafe { walker.GetFirstChildElement(&element) }).ok() else {
                continue;
            };
            if depth >= max_depth {
                truncated = true;
                continue;
            }
            let mut next = Some(first_child);
            while let Some(child) = next {
                if elements.len() + queue.len() >= max_nodes {
                    truncated = true;
                    break;
                }
                next = unsafe { walker.GetNextSiblingElement(&child) }.ok();
                queue.push_back((child, depth + 1, child_inherits_password));
            }
        }

        Ok(AccessibilitySnapshot {
            target_title: target.title().to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            total_visited,
            truncated,
            elements,
        })
    }

    struct UiCandidate {
        element: IUIAutomationElement,
        shape: CandidateShape,
        enabled: bool,
        offscreen: bool,
        is_password: bool,
        pid_matches: bool,
    }

    fn collect_candidates(
        root: &IUIAutomationElement,
        walker: &IUIAutomationTreeWalker,
        target_pid: u32,
        screen_x: i32,
        screen_y: i32,
    ) -> Vec<UiCandidate> {
        let mut candidates = Vec::new();
        let mut queue: VecDeque<(IUIAutomationElement, u32, bool)> = VecDeque::new();
        let mut visited = 0usize;

        let mut next = unsafe { walker.GetFirstChildElement(root) }.ok();
        while let Some(child) = next {
            if queue.len() >= ACTION_MAX_NODES {
                break;
            }
            next = unsafe { walker.GetNextSiblingElement(&child) }.ok();
            queue.push_back((child, 1, false));
        }

        while let Some((element, depth, inherited_password)) = queue.pop_front() {
            if visited >= ACTION_MAX_NODES {
                break;
            }
            visited += 1;

            // Fail closed on password property errors and propagate the
            // protected flag to all descendants (no acting inside password UI).
            let own_password = unsafe { element.CurrentIsPassword() }
                .map(|value| value.as_bool())
                .unwrap_or(true);
            let is_password = inherited_password || own_password;
            let pid_matches = unsafe { element.CurrentProcessId() }
                .map(|pid| pid as u32 == target_pid)
                .unwrap_or(false);
            let bounds = unsafe { element.CurrentBoundingRectangle() }
                .ok()
                .and_then(|rect| bounds_from_rect(rect.left, rect.top, rect.right, rect.bottom));

            let offscreen = unsafe { element.CurrentIsOffscreen() }
                .map(|value| value.as_bool())
                .unwrap_or(true);
            let candidate_meta = bounds.and_then(|bounds| {
                if !rect_contains(&bounds, screen_x, screen_y) {
                    return None;
                }
                let enabled = unsafe { element.CurrentIsEnabled() }
                    .map(|value| value.as_bool())
                    .unwrap_or(false);
                Some((bounds, enabled, is_password, offscreen))
            });

            if depth < ACTION_MAX_DEPTH {
                if let Ok(first_child) = unsafe { walker.GetFirstChildElement(&element) } {
                    let mut next = Some(first_child);
                    while let Some(child) = next {
                        if visited + queue.len() >= ACTION_MAX_NODES {
                            break;
                        }
                        next = unsafe { walker.GetNextSiblingElement(&child) }.ok();
                        queue.push_back((child, depth + 1, is_password));
                    }
                }
            }

            if let Some((bounds, enabled, is_password, offscreen)) = candidate_meta {
                candidates.push(UiCandidate {
                    element,
                    shape: CandidateShape { bounds, depth },
                    enabled,
                    offscreen,
                    is_password,
                    pid_matches,
                });
            }
        }
        candidates
    }

    fn check_candidate(candidate: &UiCandidate, target: &ExternalTarget) -> Result<(), InputError> {
        if candidate.is_password {
            return Err(InputError::InvalidAction(
                "campo de senha não pode ser acionado em Background; use o modo Drive.".to_string(),
            ));
        }
        if candidate.offscreen {
            return Err(InputError::InvalidAction(
                "elemento fora da tela ou oculto não pode ser acionado em Background; use o modo Drive."
                    .to_string(),
            ));
        }
        if !candidate.enabled {
            return Err(InputError::InvalidAction(
                "elemento de interface desabilitado; use o modo Drive.".to_string(),
            ));
        }
        if !candidate.pid_matches {
            return Err(InputError::TargetChanged(
                "elemento de interface no ponto pertence a outro processo; use o modo Drive."
                    .to_string(),
            ));
        }
        verify_element_pid(&candidate.element, target.pid())
    }

    fn run_click(
        candidate: &UiCandidate,
        target: &ExternalTarget,
        esc: &mut EscWatch,
    ) -> Result<usize, InputError> {
        check_candidate(candidate, target)?;
        validate_target(target)?;
        esc.check()?;
        let element = &candidate.element;

        if let Ok(pattern) = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        } {
            unsafe { pattern.Invoke() }.map_err(|err| {
                InputError::UiAutomation(format!("InvokePattern.Invoke failed: {err}"))
            })?;
            return Ok(1);
        }
        if let Ok(pattern) = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        } {
            unsafe { pattern.Toggle() }.map_err(|err| {
                InputError::UiAutomation(format!("TogglePattern.Toggle failed: {err}"))
            })?;
            return Ok(1);
        }
        if let Ok(pattern) = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            )
        } {
            unsafe { pattern.Select() }.map_err(|err| {
                InputError::UiAutomation(format!("SelectionItemPattern.Select failed: {err}"))
            })?;
            return Ok(1);
        }
        if let Ok(pattern) = unsafe {
            element.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                UIA_ExpandCollapsePatternId,
            )
        } {
            let state = unsafe { pattern.CurrentExpandCollapseState() }.map_err(|err| {
                InputError::UiAutomation(format!(
                    "ExpandCollapsePattern.CurrentExpandCollapseState failed: {err}"
                ))
            })?;
            if state == ExpandCollapseState_Collapsed
                || state == ExpandCollapseState_PartiallyExpanded
            {
                unsafe { pattern.Expand() }.map_err(|err| {
                    InputError::UiAutomation(format!("ExpandCollapsePattern.Expand failed: {err}"))
                })?;
                return Ok(1);
            }
            return Err(InputError::InvalidAction(
                "elemento já está expandido e não expõe Invoke/Toggle/SelectionItem; use o modo Drive."
                    .to_string(),
            ));
        }
        Err(InputError::InvalidAction(
            "elemento não expõe Invoke/Toggle/SelectionItem/ExpandCollapse; use o modo Drive."
                .to_string(),
        ))
    }

    fn run_right_click(
        candidate: &UiCandidate,
        target: &ExternalTarget,
        esc: &mut EscWatch,
    ) -> Result<usize, InputError> {
        check_candidate(candidate, target)?;
        validate_target(target)?;
        esc.check()?;
        let pattern = unsafe {
            candidate
                .element
                .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
        }
        .map_err(|_| {
            InputError::InvalidAction(
                "botão direito em Background requer ExpandCollapsePattern; use o modo Drive."
                    .to_string(),
            )
        })?;
        let state = unsafe { pattern.CurrentExpandCollapseState() }.map_err(|err| {
            InputError::UiAutomation(format!(
                "ExpandCollapsePattern.CurrentExpandCollapseState failed: {err}"
            ))
        })?;
        if state == ExpandCollapseState_Collapsed || state == ExpandCollapseState_PartiallyExpanded
        {
            unsafe { pattern.Expand() }.map_err(|err| {
                InputError::UiAutomation(format!("ExpandCollapsePattern.Expand failed: {err}"))
            })?;
            return Ok(1);
        }
        Err(InputError::InvalidAction(
            "botão direito em Background só expande elementos recolhidos; use o modo Drive."
                .to_string(),
        ))
    }

    /// Resolve click/right-click patterns, walking from the smallest hit
    /// upward only while ancestors remain safe. The smallest hit must always
    /// pass safety checks immediately (password/offscreen/disabled/pid).
    fn run_pointer_pattern_with_fallback(
        candidates: &[UiCandidate],
        shapes: &[CandidateShape],
        target: &ExternalTarget,
        screen_x: i32,
        screen_y: i32,
        right_click: bool,
        esc: &mut EscWatch,
    ) -> Result<usize, InputError> {
        let ordered = containing_by_area(shapes, screen_x, screen_y);
        let Some(&first) = ordered.first() else {
            return Err(InputError::InvalidAction(
                "Nenhum elemento de interface no ponto aprovado; use o modo Drive.".to_string(),
            ));
        };
        check_candidate(&candidates[first], target)?;
        let mut last_reason: Option<String> = None;
        for index in ordered {
            let candidate = &candidates[index];
            if let Err(err) = check_candidate(candidate, target) {
                if index == first {
                    return Err(err);
                }
                continue;
            }
            let result = if right_click {
                run_right_click(candidate, target, esc)
            } else {
                run_click(candidate, target, esc)
            };
            match result {
                Ok(events) => return Ok(events),
                Err(InputError::InvalidAction(reason)) => last_reason = Some(reason),
                Err(err) => return Err(err),
            }
        }
        Err(InputError::InvalidAction(last_reason.unwrap_or_else(
            || "Nenhum elemento acionável no ponto aprovado; use o modo Drive.".to_string(),
        )))
    }

    fn scroll_increment(amount: i32) -> windows::Win32::UI::Accessibility::ScrollAmount {
        let small = amount.unsigned_abs() <= 2;
        if amount < 0 {
            if small {
                ScrollAmount_SmallIncrement
            } else {
                ScrollAmount_LargeIncrement
            }
        } else if small {
            ScrollAmount_SmallDecrement
        } else {
            ScrollAmount_LargeDecrement
        }
    }

    fn run_scroll(
        candidates: &[UiCandidate],
        target: &ExternalTarget,
        screen_x: i32,
        screen_y: i32,
        amount: i32,
        esc: &mut EscWatch,
    ) -> Result<usize, InputError> {
        let shapes: Vec<CandidateShape> = candidates.iter().map(|c| c.shape.clone()).collect();
        let ordered = containing_by_area(&shapes, screen_x, screen_y);
        let mut selected = None;
        for index in ordered {
            let candidate = &candidates[index];
            if candidate.is_password || candidate.offscreen || !candidate.pid_matches {
                continue;
            }
            if let Ok(pattern) = unsafe {
                candidate
                    .element
                    .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
            } {
                selected = Some((index, pattern));
                break;
            }
        }
        let Some((index, pattern)) = selected else {
            return Err(InputError::InvalidAction(
                "Nenhum elemento rolável (ScrollPattern) no ponto aprovado; use o modo Drive."
                    .to_string(),
            ));
        };
        let candidate = &candidates[index];
        check_candidate(candidate, target)?;
        validate_target(target)?;
        esc.check()?;

        let vertically_scrollable = unsafe { pattern.CurrentVerticallyScrollable() }
            .map(|value| value.as_bool())
            .unwrap_or(false);
        if !vertically_scrollable {
            return Err(InputError::InvalidAction(
                "elemento não é rolável verticalmente em Background; use o modo Drive.".to_string(),
            ));
        }
        let percent = unsafe { pattern.CurrentVerticalScrollPercent() }.unwrap_or(-1.0);
        if let Some(next) = scroll_target_percent(percent, amount) {
            if (next - percent).abs() <= f64::EPSILON {
                return Ok(0);
            }
            unsafe { pattern.SetScrollPercent(-1.0, next) }.map_err(|err| {
                InputError::UiAutomation(format!("ScrollPattern.SetScrollPercent failed: {err}"))
            })?;
            return Ok(1);
        }
        unsafe { pattern.Scroll(ScrollAmount_NoAmount, scroll_increment(amount)) }.map_err(
            |err| InputError::UiAutomation(format!("ScrollPattern.Scroll failed: {err}")),
        )?;
        Ok(1)
    }

    fn wait_interruptible(ms: u64) -> Result<(), InputError> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut esc = EscWatch::default();
        loop {
            esc.check()?;
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let slice = (deadline - now).min(Duration::from_millis(25));
            std::thread::sleep(slice);
        }
        Ok(())
    }

    fn execution_report(input_events: usize, started: Instant) -> ExecutionReport {
        ExecutionReport {
            input_events,
            duration_ms: started.elapsed().as_millis() as u64,
            interrupted_by: None,
        }
    }

    pub(super) fn execute_action_background(
        action: &Action,
        target: &ExternalTarget,
        monitor: &MonitorInfo,
    ) -> Result<ExecutionReport, InputError> {
        let started = Instant::now();
        let prepared = prepare_background_action(action)?;
        validate_target(target)?;
        // Clear any stale takeover flag only after action/target validation so
        // rejected actions stay side-effect free.
        crate::hooks::clear_takeover();

        if prepared.kind == BackgroundActionKind::Wait {
            wait_interruptible(prepared.wait_ms)?;
            return Ok(execution_report(0, started));
        }
        if prepared.kind == BackgroundActionKind::Scroll && prepared.scroll_amount == 0 {
            return Ok(execution_report(0, started));
        }

        let point = prepared.point.ok_or_else(|| {
            InputError::InvalidAction(format!(
                "{} em Background requer um ponto aprovado; use o modo Drive.",
                action.kind.as_str()
            ))
        })?;
        let (screen_x, screen_y) = crate::input::map_point_to_screen(point, monitor);
        let (left, top, right, bottom) = target.bounds();
        if screen_x < left || screen_x >= right || screen_y < top || screen_y >= bottom {
            return Err(InputError::InvalidAction(
                "ponto aprovado está fora dos limites da janela alvo; use o modo Drive."
                    .to_string(),
            ));
        }

        let mut esc = EscWatch::default();
        esc.check()?;
        let _com = ComGuard::init()?;
        let automation = create_automation()?;
        let root = root_element(&automation, target)?;
        let walker = walker(&automation)?;
        validate_target_bounds(target)?;

        let candidates = collect_candidates(&root, &walker, target.pid(), screen_x, screen_y);
        if candidates.is_empty() {
            return Err(InputError::InvalidAction(
                "Nenhum elemento de interface no ponto aprovado; use o modo Drive.".to_string(),
            ));
        }
        let shapes: Vec<CandidateShape> = candidates.iter().map(|c| c.shape.clone()).collect();

        let events = match prepared.kind {
            BackgroundActionKind::Click => run_pointer_pattern_with_fallback(
                &candidates,
                &shapes,
                target,
                screen_x,
                screen_y,
                false,
                &mut esc,
            )?,
            BackgroundActionKind::RightClick => run_pointer_pattern_with_fallback(
                &candidates,
                &shapes,
                target,
                screen_x,
                screen_y,
                true,
                &mut esc,
            )?,
            BackgroundActionKind::Scroll => run_scroll(
                &candidates,
                target,
                screen_x,
                screen_y,
                prepared.scroll_amount,
                &mut esc,
            )?,
            BackgroundActionKind::Wait => 0,
        };
        Ok(execution_report(events, started))
    }
}
