//! Bounded enumeration of visible top-level windows for agent target
//! permissions. Pure helpers (`is_browser_process`, title sanitization) are
//! platform-independent; the Windows implementation uses `EnumWindows`.

use serde::Serialize;

/// Hard upper bound on returned windows (callers may request fewer).
pub const MAX_VISIBLE_WINDOWS: usize = 64;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SCAN_WINDOWS: usize = 512;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VisibleWindow {
    /// Stable selection id: `win:<pid>:<hwnd-hex>`.
    pub id: String,
    pub title: String,
    pub process_name: String,
    pub pid: u32,
    pub browser: bool,
}

/// Whether a process name belongs to a common browser executable.
pub fn is_browser_process(name: &str) -> bool {
    let base = name
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(
        stem,
        "msedge" | "chrome" | "firefox" | "brave" | "opera" | "vivaldi" | "arc"
    )
}

/// Characters that are unsafe to render in an agent-visible window title:
/// control characters, Unicode line/paragraph separators, invisible format
/// (`Cf`) characters, zero-width characters and bidi overrides that could
/// spoof or reorder the displayed title. Mirrors the OCM task sanitizer.
fn is_unsafe_title_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{2028}' | '\u{2029}'
                | '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{13440}'..='\u{13455}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Strip control/invisible format characters, trim and truncate a window title.
pub fn sanitize_window_title(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !is_unsafe_title_char(*ch))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_TITLE_CHARS {
        trimmed.to_string()
    } else {
        trimmed.chars().take(MAX_TITLE_CHARS).collect()
    }
}

/// List visible top-level windows with a non-empty title, skipping this
/// process and shell/tool windows without a title. Deterministic ordering:
/// browser windows first, then title (case-insensitive), process name, pid
/// and id. The result is bounded to `min(max, MAX_VISIBLE_WINDOWS)`.
pub fn list_visible_windows(max: usize) -> Vec<VisibleWindow> {
    if max == 0 {
        return Vec::new();
    }
    let limit = max.min(MAX_VISIBLE_WINDOWS);
    #[cfg(windows)]
    {
        imp::list_visible_windows(limit)
    }
    #[cfg(not(windows))]
    {
        let _ = limit;
        Vec::new()
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::input::process_name_for_pid;
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };

    struct EnumContext {
        own_pid: u32,
        windows: Vec<VisibleWindow>,
    }

    fn is_shell_window_class(class: &str) -> bool {
        ["Progman", "WorkerW", "Shell_TrayWnd"]
            .iter()
            .any(|shell| class.eq_ignore_ascii_case(shell))
    }

    unsafe extern "system" fn enum_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let context = &mut *(lparam.0 as *mut EnumContext);
        if context.windows.len() >= MAX_SCAN_WINDOWS {
            // Returning FALSE stops EnumWindows early once the scan cap is met.
            return BOOL(0);
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == context.own_pid {
            return BOOL(1);
        }
        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, &mut title_buf);
        if title_len <= 0 {
            return BOOL(1);
        }
        let title_len = (title_len as usize).min(title_buf.len());
        let title = sanitize_window_title(&String::from_utf16_lossy(&title_buf[..title_len]));
        if title.is_empty() {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 256];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_len = (class_len as usize).min(class_buf.len());
            let class = String::from_utf16_lossy(&class_buf[..class_len]);
            if is_shell_window_class(&class) {
                return BOOL(1);
            }
        }
        let process_name = process_name_for_pid(pid).unwrap_or_default();
        let browser = is_browser_process(&process_name);
        let hwnd_bits = hwnd.0 as usize;
        context.windows.push(VisibleWindow {
            id: format!("win:{pid}:{hwnd_bits:x}"),
            title,
            process_name,
            pid,
            browser,
        });
        if context.windows.len() >= MAX_SCAN_WINDOWS {
            BOOL(0)
        } else {
            BOOL(1)
        }
    }

    pub(super) fn list_visible_windows(limit: usize) -> Vec<VisibleWindow> {
        let mut context = EnumContext {
            own_pid: std::process::id(),
            windows: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_window),
                LPARAM(&mut context as *mut EnumContext as isize),
            );
        }
        let mut windows = context.windows;
        windows.sort_by(|a, b| {
            b.browser
                .cmp(&a.browser)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.process_name.cmp(&b.process_name))
                .then_with(|| a.pid.cmp(&b.pid))
                .then_with(|| a.id.cmp(&b.id))
        });
        windows.truncate(limit);
        windows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_browser_processes_case_insensitively() {
        for name in [
            "msedge.exe",
            "CHROME.EXE",
            "firefox",
            "brave.exe",
            "Opera.exe",
            "vivaldi.exe",
            "arc.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ] {
            assert!(is_browser_process(name), "expected browser: {name}");
        }
        for name in [
            "",
            "   ",
            "notepad.exe",
            "code.exe",
            "explorer.exe",
            "chromedriver.exe",
            "chrome-helper.exe",
        ] {
            assert!(!is_browser_process(name), "expected non-browser: {name}");
        }
    }

    #[test]
    fn sanitizes_titles_and_strips_control_characters() {
        assert_eq!(sanitize_window_title("  Olá\u{0}\nmundo  "), "Olámundo");
        assert_eq!(sanitize_window_title("   \u{1}\t "), "");
        let long = "é".repeat(MAX_TITLE_CHARS + 20);
        assert_eq!(
            sanitize_window_title(&long).chars().count(),
            MAX_TITLE_CHARS
        );
        assert_eq!(
            sanitize_window_title(&"a".repeat(MAX_TITLE_CHARS)),
            "a".repeat(MAX_TITLE_CHARS)
        );
    }

    #[test]
    fn sanitize_strips_unicode_format_bidi_and_zero_width_characters() {
        assert_eq!(
            sanitize_window_title("Doc\u{202E}txt\u{200B}\u{FEFF}ok\u{2028}!"),
            "Doctxtok!"
        );
        assert_eq!(
            sanitize_window_title("A\u{2066}B\u{2069}C\u{00AD}D"),
            "ABCD"
        );
        assert_eq!(sanitize_window_title("  \u{200B}\u{202E}  "), "");
        assert!(is_unsafe_title_char('\u{13440}'));
        assert!(!is_unsafe_title_char('é'));
        assert!(!is_unsafe_title_char(' '));
    }

    #[test]
    fn zero_limit_never_enumerates_windows() {
        assert!(list_visible_windows(0).is_empty());
    }
}
