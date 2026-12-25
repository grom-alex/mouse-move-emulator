//! Physical user-activity monitoring via low-level input hooks.
//!
//! `SendInput` events carry the injected flag; a per-thread hook message loop increments a
//! generation counter only for input that did not come from an injector. The engine records the
//! generation at programmatic actions and restores the saved cursor position when it changes.

use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED,
    LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL,
};

static GENERATION: AtomicU64 = AtomicU64::new(0);
static STARTED: OnceLock<bool> = OnceLock::new();

/// Monotonic counter of non-injected mouse/keyboard events. It never resets during the process.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Install global low-level mouse and keyboard hooks on a dedicated message-loop thread.
/// Returns true when both hooks were installed; false means the caller should use its polling
/// fallback (GetLastInputInfo/cursor position). Installation is attempted only once per process.
pub fn start_monitor() -> bool {
    *STARTED.get_or_init(|| {
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("tme-activity-monitor".to_string())
            .spawn(move || {
                // SAFETY: the hook callbacks are valid static function pointers. Low-level hooks
                // are called in this thread's context; the message loop below services them.
                unsafe {
                    let module = GetModuleHandleW(ptr::null());
                    let mouse_hook =
                        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), module, 0);
                    let keyboard_hook =
                        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), module, 0);
                    if mouse_hook.is_null() || keyboard_hook.is_null() {
                        if !mouse_hook.is_null() {
                            UnhookWindowsHookEx(mouse_hook);
                        }
                        if !keyboard_hook.is_null() {
                            UnhookWindowsHookEx(keyboard_hook);
                        }
                        let _ = ready_tx.send(false);
                        return;
                    }
                    let _ = ready_tx.send(true);
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    UnhookWindowsHookEx(keyboard_hook);
                    UnhookWindowsHookEx(mouse_hook);
                }
            });
        if spawned.is_err() {
            return false;
        }
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or(false)
    })
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: for code >= 0 the OS supplies a pointer to MSLLHOOKSTRUCT in lparam.
    if code >= 0 && lparam != 0 {
        let info = &*(lparam as *const MSLLHOOKSTRUCT);
        let injected = info.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0;
        if !injected {
            GENERATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn keyboard_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: for code >= 0 the OS supplies a pointer to KBDLLHOOKSTRUCT in lparam.
    if code >= 0 && lparam != 0 {
        let info = &*(lparam as *const KBDLLHOOKSTRUCT);
        let injected = info.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0;
        if !injected {
            GENERATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    CallNextHookEx(ptr::null_mut(), code, wparam, lparam)
}
