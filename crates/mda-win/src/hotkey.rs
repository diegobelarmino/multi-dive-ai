//! Global stop hotkey (`Ctrl+Alt+Q`) registered through `RegisterHotKey`.
//!
//! The hotkey works while MultiDive is unfocused and invokes a callback on a
//! dedicated message-loop thread. Registration failure (for example when the
//! shortcut is already taken by another app) is reported to the caller so the
//! UI can still rely on the tray menu. Automated tests do not register real
//! OS hotkeys.

use std::thread::JoinHandle;

pub const STOP_HOTKEY_LABEL: &str = "Ctrl+Alt+Q";
const STOP_HOTKEY_ID: i32 = 0x4D44;

/// Handle that keeps the hotkey registered; dropping it unregisters the
/// shortcut and stops the message-loop thread.
pub struct GlobalStopHotkey {
    #[cfg(windows)]
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl GlobalStopHotkey {
    pub fn label() -> &'static str {
        STOP_HOTKEY_LABEL
    }
}

impl Drop for GlobalStopHotkey {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // Best-effort wake the message loop. The queue exists because the
            // thread called PeekMessageW before reporting readiness.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    self.thread_id,
                    windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Register the global stop hotkey and call `on_trigger` on the hotkey thread
/// whenever `Ctrl+Alt+Q` is pressed. Returns an error on non-Windows platforms
/// or when the OS refuses the shortcut (for example, already registered).
pub fn register_global_stop_hotkey<F>(on_trigger: F) -> Result<GlobalStopHotkey, String>
where
    F: Fn() + Send + 'static,
{
    #[cfg(windows)]
    {
        imp::register(on_trigger)
    }
    #[cfg(not(windows))]
    {
        let _ = on_trigger;
        Err("o atalho global Ctrl+Alt+Q só está disponível no Windows.".to_string())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::mpsc;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        VK_Q,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, PeekMessageW, MSG, PM_NOREMOVE, WM_HOTKEY,
    };

    pub(super) fn register<F>(on_trigger: F) -> Result<GlobalStopHotkey, String>
    where
        F: Fn() + Send + 'static,
    {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let handle = std::thread::Builder::new()
            .name("mda-hotkey".to_string())
            .spawn(move || {
                let mut msg = MSG::default();
                // Create the thread message queue before posting/registering.
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                let modifiers = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
                if let Err(err) =
                    unsafe { RegisterHotKey(None, STOP_HOTKEY_ID, modifiers, u32::from(VK_Q.0)) }
                {
                    let _ = ready_tx.send(Err(format!(
                        "não foi possível registrar {STOP_HOTKEY_LABEL} (atalho em uso?): {err}"
                    )));
                    return;
                }
                let thread_id = unsafe { GetCurrentThreadId() };
                if ready_tx.send(Ok(thread_id)).is_err() {
                    unsafe {
                        let _ = UnregisterHotKey(None, STOP_HOTKEY_ID);
                    }
                    return;
                }
                loop {
                    let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if result.0 <= 0 {
                        break;
                    }
                    if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == STOP_HOTKEY_ID {
                        on_trigger();
                    }
                }
                unsafe {
                    let _ = UnregisterHotKey(None, STOP_HOTKEY_ID);
                }
            })
            .map_err(|err| format!("falha ao iniciar thread do atalho global: {err}"))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(GlobalStopHotkey {
                thread_id,
                join: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err("thread do atalho global encerrou inesperadamente.".to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_label_is_stable() {
        assert_eq!(GlobalStopHotkey::label(), "Ctrl+Alt+Q");
        assert_eq!(STOP_HOTKEY_LABEL, "Ctrl+Alt+Q");
    }
}
