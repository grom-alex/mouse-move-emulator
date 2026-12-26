//! UAC self-relaunch for the CLI's administrative autostart command.

use std::ffi::OsStr;
use std::iter;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(iter::once(0)).collect()
}

/// Relaunch this same CLI executable through the Shell `runas` verb (the usual UAC prompt) and
/// wait for the elevated process to finish. Returns its exit code. The user sees one UAC prompt;
/// no PowerShell or manual Task Scheduler steps are needed.
pub fn relaunch_current_exe_elevated(arguments: &str) -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
    let verb = wide(OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let parameters = wide(OsStr::new(arguments));

    // SAFETY: the wide strings live until ShellExecuteExW returns; the process handle is waited
    // on and closed exactly once when SEE_MASK_NOCLOSEPROCESS supplied it.
    unsafe {
        let hr = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let result = shell_execute_runas(&verb, &file, &parameters);
        if hr >= 0 {
            CoUninitialize();
        }
        result
    }
}

unsafe fn shell_execute_runas(
    verb: &[u16],
    file: &[u16],
    parameters: &[u16],
) -> Result<i32, String> {
    let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    if ShellExecuteExW(&mut info) == 0 {
        let code = GetLastError();
        if code == ERROR_CANCELLED {
            return Err("Запрос прав администратора отменён Windows (UAC).".to_string());
        }
        return Err(format!(
            "Windows не смогла запустить CLI с правами администратора (код ошибки {code})."
        ));
    }
    if info.hProcess.is_null() {
        return Err("Windows не вернула процесс установки после UAC.".to_string());
    }
    WaitForSingleObject(info.hProcess, INFINITE);
    let mut exit_code = 0u32;
    let got = GetExitCodeProcess(info.hProcess, &mut exit_code);
    CloseHandle(info.hProcess);
    if got == 0 {
        return Err("Не удалось получить код завершения повышенного процесса.".to_string());
    }
    Ok(exit_code as i32)
}
