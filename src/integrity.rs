//! Process-integrity (UIPI) diagnostics.
//!
//! A lower-integrity process cannot move the pointer while the foreground window belongs to a
//! higher-integrity process. `SendInput` may still report success and `SetCursorPos` may simply
//! return false with error 0, so the emulator compares the token integrity levels explicitly.

use std::mem::size_of;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Integrity RID of a process token (for example 0x2000 = Medium, 0x3000 = High).
/// `None` means the token could not be opened or its mandatory label could not be read; this
/// happens, for example, for an elevated/protected process seen from a lower-integrity process.
pub fn process_integrity_rid(pid: u32) -> Option<u32> {
    // SAFETY: all handles are closed on every path. The token buffer is aligned for
    // TOKEN_MANDATORY_LABEL and at least as large as the size reported by Windows.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut token: HANDLE = ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        CloseHandle(process);
        if opened == 0 || token.is_null() {
            return None;
        }
        let mut needed = 0u32;
        let sized =
            GetTokenInformation(token, TokenIntegrityLevel, ptr::null_mut(), 0, &mut needed);
        if sized != 0 || needed == 0 {
            CloseHandle(token);
            return None;
        }
        let words = needed as usize / size_of::<usize>() + 1;
        let mut buffer = vec![0usize; words];
        let ok = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            (words * size_of::<usize>()) as u32,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        if sid.is_null() {
            return None;
        }
        let count = *GetSidSubAuthorityCount(sid) as u32;
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, count - 1))
    }
}

/// Human-readable name for the standard Windows integrity levels.
pub fn integrity_name(rid: u32) -> &'static str {
    match rid {
        0x0000 => "Untrusted",
        0x1000 => "Low",
        0x2000 => "Medium",
        0x2100 => "Medium Plus",
        0x3000 => "High",
        0x4000 => "System",
        0x5000 => "Protected",
        _ => "unknown",
    }
}

/// Whether the token of `pid` has the UAC elevation flag. `None` when the token cannot be read.
pub fn process_is_elevated(pid: u32) -> Option<bool> {
    // SAFETY: handles are closed on every path; TOKEN_ELEVATION is a fixed-size output structure.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut token: HANDLE = ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        CloseHandle(process);
        if opened == 0 || token.is_null() {
            return None;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        if ok == 0 {
            None
        } else {
            Some(elevation.TokenIsElevated != 0)
        }
    }
}

pub fn current_process_is_elevated() -> bool {
    process_is_elevated(std::process::id()).unwrap_or(false)
}

fn own_integrity_rid() -> Option<u32> {
    process_integrity_rid(std::process::id())
}

/// Non-empty explanation when Windows UIPI can block this process's input to `target_pid`.
pub fn blocking_reason(target_pid: u32) -> Option<String> {
    let own = own_integrity_rid()?;
    // UIPI keys on the foreground window's integrity level. The selected Termidesk window may be
    // frontmost on its own monitor via the per-monitor logic while another elevated window still
    // holds the global foreground; report that too.
    if let Some(foreground_pid) = crate::window::foreground_pid() {
        if foreground_pid != target_pid {
            if let Some(reason) =
                mismatch_reason(own, process_integrity_rid(foreground_pid), "Активное окно")
            {
                return Some(reason);
            }
        }
    }
    mismatch_reason(own, process_integrity_rid(target_pid), "Termidesk Viewer")
}

fn mismatch_reason(own: u32, theirs: Option<u32>, who: &str) -> Option<String> {
    match theirs {
        Some(theirs) if theirs > own => Some(format!(
            "{who} работает с более высокими правами: уровень целостности {} (0x{:X}) против {} (0x{:X}) у эмулятора. Windows UIPI блокирует синтетический ввод и SetCursorPos. Перезапустите tme.exe от имени администратора или запустите Termidesk без повышения прав.",
            integrity_name(theirs),
            theirs,
            integrity_name(own),
            own
        )),
        Some(_) => None,
        None => Some(format!(
            "Не удалось прочитать уровень целостности процесса: {who} (вероятно, он запущен от имени администратора). Windows UIPI может блокировать ввод. Запустите tme.exe с тем же уровнем прав или Termidesk без повышения прав."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_integrity_levels_have_names() {
        assert_eq!(integrity_name(0x1000), "Low");
        assert_eq!(integrity_name(0x2000), "Medium");
        assert_eq!(integrity_name(0x3000), "High");
        assert_eq!(integrity_name(0x9999), "unknown");
    }

    #[test]
    fn own_process_integrity_is_readable() {
        let rid = process_integrity_rid(std::process::id()).expect("own token integrity");
        assert!(rid >= 0x1000);
    }

    #[test]
    fn higher_integrity_is_reported() {
        let reason = mismatch_reason(0x2000, Some(0x3000), "Termidesk Viewer").expect("reason");
        assert!(reason.contains("0x3000"));
        assert!(mismatch_reason(0x3000, Some(0x3000), "Termidesk Viewer").is_none());
        assert!(mismatch_reason(0x2000, None, "Termidesk Viewer").is_some());
    }

    #[test]
    fn elevation_flag_is_readable_for_own_process() {
        let elevated = process_is_elevated(std::process::id()).expect("own token elevation");
        assert_eq!(
            elevated,
            process_integrity_rid(std::process::id()).is_some_and(|rid| rid >= 0x3000)
        );
    }
}
