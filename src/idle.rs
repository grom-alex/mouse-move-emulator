//! Session idle time and the injection gate.

use std::mem::size_of;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

/// Raw tick of the last input event (user or synthetic) in this interactive session.
/// The value uses the same 32-bit tick clock as `GetLastInputInfo` and may wrap.
pub fn last_input_tick() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid LASTINPUTINFO with cbSize set as required by the API.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if ok == 0 {
        return None;
    }
    Some(info.dwTime)
}

/// Milliseconds since the last user/synthetic input in this interactive session.
/// Returns `None` if Windows refuses the query.
pub fn local_idle_ms() -> Option<u64> {
    let last_tick = last_input_tick()?;
    // GetLastInputInfo uses a 32-bit tick counter. Truncating the 64-bit counter preserves its
    // low 32 bits, and wrapping_sub handles the ~49.7-day rollover exactly like the OS counter.
    let now32 = unsafe { GetTickCount64() } as u32;
    Some(now32.wrapping_sub(last_tick) as u64)
}

/// Decide whether the idle gate opens. `since_injection_ms` and `now_ms` are milliseconds on the
/// same monotonic process clock. Requiring a full threshold since the last injection protects
/// against `GetLastInputInfo` not being refreshed by synthetic input or query failures; it also
/// guarantees we never spam bursts.
pub fn should_inject(
    local_idle_ms: u64,
    now_ms: u64,
    last_injection_ms: Option<u64>,
    threshold_ms: u64,
) -> bool {
    if local_idle_ms < threshold_ms {
        return false;
    }
    match last_injection_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= threshold_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_gate_opens_only_after_threshold() {
        assert!(!should_inject(149_999, 200_000, None, 150_000));
        assert!(should_inject(150_000, 200_000, None, 150_000));
    }

    #[test]
    fn idle_gate_does_not_retrigger_while_own_injection_is_recent() {
        assert!(!should_inject(500_000, 300_000, Some(200_000), 150_000));
        assert!(should_inject(500_000, 350_000, Some(200_000), 150_000));
    }

    #[test]
    fn tick_wraparound_is_handled() {
        let last = u32::MAX - 99;
        let now = 50u32;
        assert_eq!(now.wrapping_sub(last) as u64, 150);
    }
}
