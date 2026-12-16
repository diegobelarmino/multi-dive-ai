//! Low-level, observe-only Windows keyboard/mouse hooks (`WH_KEYBOARD_LL` /
//! `WH_MOUSE_LL`) for user-takeover detection.
//!
//! The hooks never suppress input: every callback path ends in
//! `CallNextHookEx` and returns its result. Synthetic/injected events
//! (`LLKHF_INJECTED` / `LLKHF_LOWER_IL_INJECTED` / `LLMHF_INJECTED` /
//! `LLMHF_LOWER_IL_INJECTED`) are ignored so the app's own Drive/Background
//! actions never trigger takeover.
//!
//! The hook thread never runs user callbacks directly: a double-Esc only
//! performs a bounded non-blocking `try_send` to a dedicated worker thread,
//! keeping the `LowLevelHooksTimeout` window free of blocking work.
//!
//! The classification logic ([`DoubleEscapeTracker`]) and the global takeover
//! flag are portable and pure; only [`register_input_hook`] touches Windows
//! APIs and automated tests never install real OS hooks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

/// Virtual-key code for Escape.
pub const ESC_VK: u16 = 0x1B;

/// Default double-Escape detection window, matching the Drive executor poller.
const DEFAULT_ESCAPE_WINDOW_MS: u64 = 600;

/// Physical input event observed by the low-level hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    KeyDown(u16),
    KeyUp(u16),
    MouseDown,
    MouseUp,
    MouseMove,
    MouseWheel,
}

/// Event classified by [`DoubleEscapeTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    UserInput { kind: InputKind },
    DoubleEscape,
}

/// Pure double-Escape classifier shared by the Windows hook procedures.
///
/// Rules:
/// - injected events are ignored (`None`) without mutating held state;
/// - non-Escape key releases are ignored (`None`) and never trigger takeover;
/// - for Escape, releases clear the held state (`None`); auto-repeat key-downs
///   while Escape is already held are ignored (`None`) and never count as a
///   new press;
/// - a fresh physical Escape key-down within `window_ms` of the previous
///   physical Escape press is a [`HookEvent::DoubleEscape`] and resets the
///   stored Escape timestamp;
/// - any other physical key-down or mouse event is a
///   [`HookEvent::UserInput`];
/// - non-Escape key-downs do not reset the stored Escape timestamp or the
///   held state, matching the existing polling behavior (two Esc presses
///   within the window are a double-Esc even with interleaved input).
#[derive(Debug, Clone)]
pub struct DoubleEscapeTracker {
    window_ms: u64,
    last_esc_down_ms: Option<u64>,
    esc_down: bool,
}

impl DoubleEscapeTracker {
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms,
            last_esc_down_ms: None,
            esc_down: false,
        }
    }

    pub fn observe_key(
        &mut self,
        vk: u16,
        is_key_down: bool,
        injected: bool,
        now_ms: u64,
    ) -> Option<HookEvent> {
        if injected {
            return None;
        }
        if vk == ESC_VK {
            if !is_key_down {
                self.esc_down = false;
                return None;
            }
            if self.esc_down {
                // Keyboard auto-repeat while Escape is held: not a new press.
                return None;
            }
            self.esc_down = true;
            if let Some(previous) = self.last_esc_down_ms {
                if now_ms.saturating_sub(previous) <= self.window_ms {
                    self.last_esc_down_ms = None;
                    return Some(HookEvent::DoubleEscape);
                }
            }
            self.last_esc_down_ms = Some(now_ms);
            return Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(vk),
            });
        }
        if !is_key_down {
            return None;
        }
        Some(HookEvent::UserInput {
            kind: InputKind::KeyDown(vk),
        })
    }

    pub fn observe_mouse(&mut self, kind: InputKind, injected: bool) -> Option<HookEvent> {
        if injected {
            return None;
        }
        Some(HookEvent::UserInput { kind })
    }
}

impl Default for DoubleEscapeTracker {
    fn default() -> Self {
        Self::new(DEFAULT_ESCAPE_WINDOW_MS)
    }
}

static TAKEOVER_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether a physical user input was observed by the installed hooks.
pub fn takeover_requested() -> bool {
    TAKEOVER_REQUESTED.load(Ordering::SeqCst)
}

/// Reset the takeover flag (called when an execution starts).
pub fn clear_takeover() {
    TAKEOVER_REQUESTED.store(false, Ordering::SeqCst);
}

/// Mark user takeover as requested. Called by the hook callbacks and exposed
/// for tests; application code should use [`takeover_requested`].
#[doc(hidden)]
pub fn request_takeover() {
    TAKEOVER_REQUESTED.store(true, Ordering::SeqCst);
}

/// Handle that keeps both low-level hooks installed; dropping it stops the
/// hook message-loop thread, uninstalls the hooks and joins the callback
/// worker thread.
pub struct InputHookGuard {
    #[cfg(windows)]
    thread_id: u32,
    join: Option<JoinHandle<()>>,
    #[cfg(windows)]
    worker: Option<JoinHandle<()>>,
}

impl Drop for InputHookGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // Serialize the whole teardown against register_input_hook so a
            // new registration cannot interleave with our cleanup (race H3).
            let _registration_guard = imp::lock_registration();
            // Best-effort wake the message loop. The queue exists because the
            // thread called PeekMessageW before reporting readiness.
            //
            // SAFETY: `self.thread_id` is the id of the hook message-loop
            // thread created by this registration; its message queue was
            // created with PeekMessageW before the hook reported readiness.
            // PostThreadMessageW only enqueues WM_QUIT (parameters are
            // ignored for WM_QUIT); an error is intentionally ignored.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    self.thread_id,
                    windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
            // The hook thread's HookThreadState guard only unhooks both hooks;
            // `ACTIVE` and the static signal sender are owned by registration
            // lock holders. After joining the hook thread (even if it already
            // exited unexpectedly), clear them here while still holding the
            // registration lock, then drop the sender so the worker's recv()
            // unblocks before we join it. No newer registration can interleave
            // while we hold the lock, so this can never wipe another
            // registration's state.
            imp::teardown_signal();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
        #[cfg(not(windows))]
        {
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }
}

/// Install the observe-only low-level keyboard and mouse hooks on a dedicated
/// message-loop thread. `on_double_escape` is invoked on a worker thread when
/// the user presses Escape twice within the takeover window.
///
/// Only one registration may be active at a time. Registration and teardown
/// are serialized by an internal lock and are non-reentrant: the callback must
/// not call `register_input_hook` or drop an `InputHookGuard`. Returns an
/// error on non-Windows platforms or when the OS refuses either hook.
pub fn register_input_hook<F>(on_double_escape: F) -> Result<InputHookGuard, String>
where
    F: Fn() + Send + Sync + 'static,
{
    #[cfg(windows)]
    {
        imp::register(on_double_escape)
    }
    #[cfg(not(windows))]
    {
        let _ = on_double_escape;
        Err("hooks de teclado/mouse só estão disponíveis no Windows.".to_string())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::mpsc;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, PeekMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK,
        KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED,
        LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
        WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
        WM_XBUTTONUP,
    };

    /// Serializes hook registration and teardown.
    ///
    /// Race fixed (H3): `InputHookGuard::drop` could previously interleave with
    /// a concurrent `register_input_hook`, letting the old guard's cleanup
    /// clear the newer registration's `ACTIVE` flag/signal sender. Holding
    /// this lock across the entire register and drop sequences prevents that.
    /// Ownership of the static `ACTIVE` flag and signal sender lives strictly
    /// with holders of this lock: the hook thread only unhooks hooks on exit,
    /// and `register`/`InputHookGuard::drop` perform sender/`ACTIVE` cleanup
    /// after joining the hook thread (or on each failure path).
    ///
    /// Lock order: `REGISTRATION_LOCK` -> hook state / escape sender. Hook
    /// procedures only lock state/sender and never take `REGISTRATION_LOCK`,
    /// so no deadlock is possible. Registration/teardown is **not reentrant**:
    /// user callbacks run on the worker thread and must not call
    /// `register_input_hook` or drop an `InputHookGuard` (dropping holds this
    /// lock while joining the worker, which would deadlock).
    static REGISTRATION_LOCK: Mutex<()> = Mutex::new(());

    pub(super) fn lock_registration() -> std::sync::MutexGuard<'static, ()> {
        REGISTRATION_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct HookState {
        tracker: DoubleEscapeTracker,
        started: Instant,
    }

    fn state() -> &'static Mutex<HookState> {
        static STATE: OnceLock<Mutex<HookState>> = OnceLock::new();
        STATE.get_or_init(|| {
            Mutex::new(HookState {
                tracker: DoubleEscapeTracker::new(DEFAULT_ESCAPE_WINDOW_MS),
                started: Instant::now(),
            })
        })
    }

    type EscapeSignalSlot = Mutex<Option<mpsc::SyncSender<()>>>;

    fn escape_sender() -> &'static EscapeSignalSlot {
        static SENDER: OnceLock<EscapeSignalSlot> = OnceLock::new();
        SENDER.get_or_init(|| Mutex::new(None))
    }

    fn set_escape_sender(sender: Option<mpsc::SyncSender<()>>) {
        let mut slot = escape_sender()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = sender;
    }

    /// Non-blocking, bounded signal to the double-Esc worker. Duplicates while
    /// a signal is pending (or a missing worker) are dropped without blocking
    /// the hook procedure.
    fn try_signal_escape(slot: &EscapeSignalSlot) -> bool {
        let slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.as_ref()
            .is_some_and(|sender| sender.try_send(()).is_ok())
    }

    fn signal_escape_callback() {
        let _ = try_signal_escape(escape_sender());
    }

    static ACTIVE: AtomicBool = AtomicBool::new(false);

    /// Clears the static signal sender and releases the active-registration
    /// flag. Dropping the sender makes the worker's `recv()` return promptly.
    ///
    /// Callers must hold `REGISTRATION_LOCK` (only `register` failure paths and
    /// `InputHookGuard::drop` call this) so cleanup is owned by the current
    /// registration and cannot race with a newer one.
    pub(super) fn teardown_signal() {
        set_escape_sender(None);
        ACTIVE.store(false, Ordering::SeqCst);
    }

    fn handle_event(event: Option<HookEvent>) {
        match event {
            Some(HookEvent::UserInput { .. }) => request_takeover(),
            Some(HookEvent::DoubleEscape) => {
                request_takeover();
                signal_escape_callback();
            }
            None => {}
        }
    }

    fn keyboard_injected(flags: u32) -> bool {
        (flags & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0)) != 0
    }

    fn mouse_injected(flags: u32) -> bool {
        (flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED)) != 0
    }

    fn mouse_kind(message: u32) -> Option<InputKind> {
        match message {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                Some(InputKind::MouseDown)
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => Some(InputKind::MouseUp),
            WM_MOUSEMOVE => Some(InputKind::MouseMove),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Some(InputKind::MouseWheel),
            _ => None,
        }
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if code < 0 || lparam.0 == 0 {
                return;
            }
            // SAFETY: For low-level hook callbacks (`code >= 0`) Windows passes
            // a pointer to a `KBDLLHOOKSTRUCT` in `lparam` that stays valid for
            // the duration of this callback; we also checked it is non-null.
            // We only read the struct's flag/vk fields and never retain it.
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let injected = keyboard_injected(info.flags.0);
            let message = wparam.0 as u32;
            let is_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            let vk = (info.vkCode & 0xFFFF) as u16;
            let event = {
                let mut guard = state()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now_ms = guard.started.elapsed().as_millis() as u64;
                guard.tracker.observe_key(vk, is_down, injected, now_ms)
            };
            handle_event(event);
        }));
        // SAFETY: `CallNextHookEx` accepts any hook handle (None means the
        // next hook in the chain) and forwards the original, unmodified
        // `code`/`wparam`/`lparam` values from this hook invocation. Always
        // calling it keeps the hooks observe-only and never suppresses input.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if code < 0 || lparam.0 == 0 {
                return;
            }
            if mouse_kind(wparam.0 as u32).is_none() {
                return;
            }
            // SAFETY: For low-level hook callbacks (`code >= 0`) Windows passes
            // a pointer to an `MSLLHOOKSTRUCT` in `lparam` that stays valid for
            // the duration of this callback; we also checked it is non-null.
            // We only read the `flags` field and never retain the pointer.
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            // Mouse detection is intentionally lock-free: physical mouse input
            // sets the takeover flag directly without touching the keyboard
            // tracker state or dispatching the double-Esc callback.
            if !mouse_injected(info.flags) {
                request_takeover();
            }
        }));
        // SAFETY: `CallNextHookEx` accepts any hook handle (None means the
        // next hook in the chain) and forwards the original, unmodified
        // `code`/`wparam`/`lparam` values from this hook invocation. Always
        // calling it keeps the hooks observe-only and never suppresses input.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Owns the installed hooks on the hook thread. Dropping it (including on
    /// early return or unwind) unhooks both hooks. It intentionally does not
    /// touch `ACTIVE` or the static signal sender: that cleanup is owned by
    /// `REGISTRATION_LOCK` holders (`register` failure paths and
    /// `InputHookGuard::drop`) so an unexpected hook-thread exit cannot race
    /// with a newer registration.
    #[derive(Default)]
    struct HookThreadState {
        keyboard_hook: Option<HHOOK>,
        mouse_hook: Option<HHOOK>,
    }

    impl Drop for HookThreadState {
        fn drop(&mut self) {
            if let Some(hook) = self.mouse_hook.take() {
                // SAFETY: `hook` was returned by `SetWindowsHookExW` on this
                // same hook thread and is removed exactly once (taken out of
                // the Option). Errors are intentionally ignored during cleanup.
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
            if let Some(hook) = self.keyboard_hook.take() {
                // SAFETY: `hook` was returned by `SetWindowsHookExW` on this
                // same hook thread and is removed exactly once (taken out of
                // the Option). Errors are intentionally ignored during cleanup.
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
        }
    }

    pub(super) fn register<F>(on_double_escape: F) -> Result<InputHookGuard, String>
    where
        F: Fn() + Send + Sync + 'static,
    {
        // Hold the registration lock through ACTIVE CAS, worker spawn, sender
        // setup, hook thread spawn/readiness and every failure cleanup, so a
        // concurrent drop of an older guard cannot interleave (race H3).
        let registration_guard = lock_registration();
        if ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("hooks de teclado/mouse já estão ativos.".to_string());
        }
        {
            let mut guard = state()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.tracker = DoubleEscapeTracker::new(DEFAULT_ESCAPE_WINDOW_MS);
        }

        // Bounded single-slot channel so the hook proc never blocks; the
        // worker runs the user callback off the hook thread.
        let (signal_tx, signal_rx) = mpsc::sync_channel::<()>(1);
        let worker = match std::thread::Builder::new()
            .name("mda-input-hook-worker".to_string())
            .spawn(move || {
                while signal_rx.recv().is_ok() {
                    let _ = catch_unwind(AssertUnwindSafe(&on_double_escape));
                }
            }) {
            Ok(worker) => worker,
            Err(err) => {
                teardown_signal();
                return Err(format!(
                    "falha ao iniciar worker dos hooks de entrada: {err}"
                ));
            }
        };
        set_escape_sender(Some(signal_tx));

        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let spawn_result = std::thread::Builder::new()
            .name("mda-input-hooks".to_string())
            .spawn(move || {
                let mut hooks = HookThreadState::default();
                let mut msg = MSG::default();
                // SAFETY: `msg` is a valid, aligned, writable MSG for the
                // duration of the call; `PeekMessageW` with PM_NOREMOVE does
                // not remove messages. This creates the thread's message queue
                // before hooks are installed; its result is intentionally
                // ignored (it only reports whether a message was found).
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                let keyboard_hook = match unsafe {
                    // SAFETY: `keyboard_proc` is a valid `HOOKPROC` with the
                    // required `extern "system"` ABI; `WH_KEYBOARD_LL` is a
                    // global low-level hook and `hmod = None` is documented as
                    // valid for hooks installed by the current process. The
                    // hook is installed on the current (message-loop) thread.
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0)
                } {
                    Ok(hook) => hook,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "não foi possível instalar o hook de teclado: {err}"
                        )));
                        return;
                    }
                };
                hooks.keyboard_hook = Some(keyboard_hook);
                let mouse_hook = match unsafe {
                    // SAFETY: `mouse_proc` is a valid `HOOKPROC` with the
                    // required `extern "system"` ABI; `WH_MOUSE_LL` is a global
                    // low-level hook and `hmod = None` is documented as valid
                    // for hooks installed by the current process. The hook is
                    // installed on the current (message-loop) thread.
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0)
                } {
                    Ok(hook) => hook,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "não foi possível instalar o hook de mouse: {err}"
                        )));
                        return;
                    }
                };
                hooks.mouse_hook = Some(mouse_hook);
                // SAFETY: `GetCurrentThreadId` takes no arguments and always
                // returns the id of the calling thread.
                let thread_id = unsafe { GetCurrentThreadId() };
                if ready_tx.send(Ok(thread_id)).is_err() {
                    return;
                }
                loop {
                    // SAFETY: `msg` is a valid, aligned, writable MSG;
                    // `GetMessageW` is called on the thread that owns the
                    // message queue and the installed hooks. It returns 0 on
                    // WM_QUIT and a negative value on error, both ending the
                    // loop; the message content is not used.
                    let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if result.0 <= 0 {
                        break;
                    }
                }
            });
        let handle = match spawn_result {
            Ok(handle) => handle,
            Err(err) => {
                teardown_signal();
                let _ = worker.join();
                return Err(format!(
                    "falha ao iniciar thread dos hooks de entrada: {err}"
                ));
            }
        };
        let result = match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(InputHookGuard {
                thread_id,
                join: Some(handle),
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                teardown_signal();
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                teardown_signal();
                let _ = worker.join();
                Err("thread dos hooks de entrada encerrou inesperadamente.".to_string())
            }
        };
        drop(registration_guard);
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn injected_flags_cover_direct_and_lower_integrity_events() {
            assert!(keyboard_injected(LLKHF_INJECTED.0));
            assert!(keyboard_injected(LLKHF_LOWER_IL_INJECTED.0));
            assert!(keyboard_injected(
                LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0
            ));
            assert!(!keyboard_injected(0));

            assert!(mouse_injected(LLMHF_INJECTED));
            assert!(mouse_injected(LLMHF_LOWER_IL_INJECTED));
            assert!(mouse_injected(LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED));
            assert!(!mouse_injected(0));
        }

        #[test]
        fn escape_signal_is_bounded_and_non_blocking() {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let slot: EscapeSignalSlot = Mutex::new(Some(tx));
            assert!(try_signal_escape(&slot));
            // A pending signal causes duplicates to be dropped without blocking.
            assert!(!try_signal_escape(&slot));
            assert_eq!(rx.try_recv(), Ok(()));
            assert!(try_signal_escape(&slot));
            assert_eq!(rx.try_recv(), Ok(()));
            // Disconnected or missing senders are ignored.
            drop(rx);
            assert!(!try_signal_escape(&slot));
            *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            assert!(!try_signal_escape(&slot));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serializes tests that mutate the process-global takeover flag so
    /// parallel test threads cannot observe each other's intermediate state.
    static TAKEOVER_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn first_esc_is_input_and_second_within_window_is_double_escape() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 1_000),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 1_100), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 1_600),
            Some(HookEvent::DoubleEscape)
        );
        // Reset after double Esc: a third press starts a new sequence.
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 1_650), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 1_700),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 1_800), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 2_301),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
    }

    #[test]
    fn esc_held_auto_repeat_is_ignored() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 100),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        // Repeated key-down events while held are auto-repeat, not new presses.
        assert_eq!(tracker.observe_key(ESC_VK, true, false, 200), None);
        assert_eq!(tracker.observe_key(ESC_VK, true, false, 300), None);
        assert_eq!(tracker.observe_key(ESC_VK, true, false, 400), None);
        // Release then a fresh press within the window still counts.
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 450), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 500),
            Some(HookEvent::DoubleEscape)
        );
    }

    #[test]
    fn injected_events_do_not_mutate_esc_held_state() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 100),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        // Injected release/down must not clear or re-arm the held state.
        assert_eq!(tracker.observe_key(ESC_VK, false, true, 150), None);
        assert_eq!(tracker.observe_key(ESC_VK, true, true, 160), None);
        assert_eq!(tracker.observe_key(ESC_VK, true, false, 200), None);
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 250), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 300),
            Some(HookEvent::DoubleEscape)
        );
    }

    #[test]
    fn esc_after_window_is_not_double_escape() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 0),
            Some(HookEvent::UserInput { .. })
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 100), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 601),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 700), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 1_201),
            Some(HookEvent::DoubleEscape)
        );
    }

    #[test]
    fn saturating_clock_does_not_wrap() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 10_000),
            Some(HookEvent::UserInput { .. })
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 10_001), None);
        // A clock smaller than the previous sample saturates to zero elapsed
        // (within the window) instead of wrapping around.
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 0),
            Some(HookEvent::DoubleEscape)
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 1), None);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 0),
            Some(HookEvent::UserInput { .. })
        ));
    }

    #[test]
    fn injected_keyboard_events_are_ignored() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(tracker.observe_key(ESC_VK, true, true, 100), None);
        assert_eq!(tracker.observe_key(ESC_VK, true, true, 200), None);
        assert_eq!(tracker.observe_key(u16::from(b'A'), true, true, 300), None);
    }

    #[test]
    fn key_up_is_ignored() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 100), None);
        assert_eq!(
            tracker.observe_key(u16::from(b'A'), false, false, 200),
            None
        );
        // Key releases do not arm Esc tracking.
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 300),
            Some(HookEvent::UserInput { .. })
        ));
    }

    #[test]
    fn non_escape_key_down_is_user_input() {
        let mut tracker = DoubleEscapeTracker::new(600);
        assert_eq!(
            tracker.observe_key(u16::from(b'A'), true, false, 100),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(u16::from(b'A'))
            })
        );
        // Interleaved non-Esc input does not clear the Esc timestamp.
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 200),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(ESC_VK)
            })
        );
        assert_eq!(
            tracker.observe_key(u16::from(b'B'), true, false, 300),
            Some(HookEvent::UserInput {
                kind: InputKind::KeyDown(u16::from(b'B'))
            })
        );
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 400), None);
        assert_eq!(
            tracker.observe_key(ESC_VK, true, false, 500),
            Some(HookEvent::DoubleEscape)
        );
    }

    #[test]
    fn mouse_events_ignore_injected_and_report_physical() {
        let mut tracker = DoubleEscapeTracker::new(600);
        for kind in [
            InputKind::MouseDown,
            InputKind::MouseUp,
            InputKind::MouseMove,
            InputKind::MouseWheel,
        ] {
            assert_eq!(tracker.observe_mouse(kind, true), None);
            assert_eq!(
                tracker.observe_mouse(kind, false),
                Some(HookEvent::UserInput { kind })
            );
        }
    }

    #[test]
    fn takeover_flag_roundtrip() {
        let _guard = TAKEOVER_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        clear_takeover();
        assert!(!takeover_requested());
        request_takeover();
        assert!(takeover_requested());
        clear_takeover();
        assert!(!takeover_requested());
    }

    #[test]
    fn default_tracker_uses_600ms_window() {
        let mut tracker = DoubleEscapeTracker::default();
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 0),
            Some(HookEvent::UserInput { .. })
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 100), None);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 600),
            Some(HookEvent::DoubleEscape)
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 700), None);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 1_000),
            Some(HookEvent::UserInput { .. })
        ));
        assert_eq!(tracker.observe_key(ESC_VK, false, false, 1_100), None);
        assert!(matches!(
            tracker.observe_key(ESC_VK, true, false, 1_601),
            Some(HookEvent::UserInput { .. })
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn registration_fails_cleanly_off_windows() {
        let result = register_input_hook(|| {});
        assert!(matches!(result, Err(message) if message.contains("Windows")));
    }
}
