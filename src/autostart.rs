//! Per-user autostart through `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Only the GUI-subsystem background executable is registered, so Windows never flashes a console
//! window at sign-in. No elevation or scheduled task is required.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "TermideskMouseEmulator";
pub const BACKGROUND_EXE_NAME: &str = "tme.exe";
pub const TASK_NAME: &str = "TermideskMouseEmulator";

pub fn build_run_value(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

/// Path to the windowless background binary that sits next to this CLI executable.
pub fn background_exe_path() -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
    let directory = current
        .parent()
        .ok_or_else(|| "не удалось определить папку программы".to_string())?;
    let background = directory.join(BACKGROUND_EXE_NAME);
    if !background.is_file() {
        return Err(format!(
            "Рядом с CLI не найден {BACKGROUND_EXE_NAME} (ожидался {}). Распакуйте архив целиком.",
            background.display()
        ));
    }
    Ok(background)
}

pub fn install(exe: &Path) -> Result<(), String> {
    let value = build_run_value(exe);
    let output = Command::new("reg.exe")
        .args([
            "add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &value, "/f",
        ])
        .output()
        .map_err(|error| format!("Не удалось запустить reg.exe: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "reg.exe add завершился с ошибкой: {}{}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

pub fn status() -> Result<Option<String>, String> {
    let output = Command::new("reg.exe")
        .args(["query", RUN_KEY, "/v", VALUE_NAME])
        .output()
        .map_err(|error| format!("Не удалось запустить reg.exe: {error}"))?;
    if !output.status.success() {
        // reg.exe returns a non-zero code when the value does not exist. Treat that as "not set".
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(VALUE_NAME) {
            let rest = rest.trim_start();
            if let Some(position) = rest.find("REG_SZ") {
                return Ok(Some(rest[position + "REG_SZ".len()..].trim().to_string()));
            }
        }
    }
    Ok(None)
}

/// Returns true if a value was actually removed.
pub fn uninstall() -> Result<bool, String> {
    if status()?.is_none() {
        return Ok(false);
    }
    let output = Command::new("reg.exe")
        .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
        .output()
        .map_err(|error| format!("Не удалось запустить reg.exe: {error}"))?;
    if output.status.success() {
        Ok(true)
    } else {
        Err(format!(
            "reg.exe delete завершился с ошибкой: {}{}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Current `DOMAIN\user` account for `/RU` (falling back to the bare user name).
pub fn current_user_account() -> Option<String> {
    let user = std::env::var("USERNAME").ok()?;
    let user = user.trim();
    if user.is_empty() {
        return None;
    }
    if let Ok(domain) = std::env::var("USERDOMAIN") {
        let domain = domain.trim();
        if !domain.is_empty() {
            return Some(format!("{domain}\\{user}"));
        }
    }
    Some(user.to_string())
}

/// Arguments for `schtasks.exe /Create`: an interactive logon task for the current user with the
/// highest run level. `/IT` lets a passwordless interactive-token task run only while the user is
/// logged on, so no password is stored or prompted for.
pub fn admin_task_create_args(exe: &Path, user: &str) -> Vec<String> {
    vec![
        "/Create".to_string(),
        "/TN".to_string(),
        TASK_NAME.to_string(),
        "/TR".to_string(),
        build_run_value(exe),
        "/SC".to_string(),
        "ONLOGON".to_string(),
        "/RU".to_string(),
        user.to_string(),
        "/IT".to_string(),
        "/RL".to_string(),
        "HIGHEST".to_string(),
        "/F".to_string(),
    ]
}

fn schtasks(args: &[String], operation: &str) -> Result<std::process::Output, String> {
    Command::new("schtasks.exe")
        .args(args)
        .output()
        .map_err(|error| format!("Не удалось запустить schtasks.exe ({operation}): {error}"))
}

fn schtasks_failure(output: &std::process::Output, operation: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let details = format!("{}{}", stdout.trim(), stderr.trim());
    if details.is_empty() {
        format!("schtasks.exe не смог {operation} (код {})", output.status)
    } else {
        format!("schtasks.exe не смог {operation}: {details}")
    }
}

/// Register the administrator task for the current user. Must be called from an elevated process.
pub fn install_admin(exe: &Path) -> Result<(), String> {
    let user = current_user_account()
        .ok_or_else(|| "Не удалось определить текущую учётную запись (USERNAME).".to_string())?;
    let args = admin_task_create_args(exe, &user);
    let output = schtasks(&args, "создать задачу")?;
    if !output.status.success() {
        return Err(schtasks_failure(&output, "создать задачу"));
    }
    if !admin_task_exists()? {
        return Err("Задача планировщика была создана, но не найдена при проверке.".to_string());
    }
    Ok(())
}

pub fn admin_task_exists() -> Result<bool, String> {
    let output = schtasks(
        &[
            "/Query".to_string(),
            "/TN".to_string(),
            TASK_NAME.to_string(),
        ],
        "проверить задачу",
    )?;
    Ok(output.status.success())
}

/// Delete the administrator task. Returns false when it does not exist.
pub fn uninstall_admin() -> Result<bool, String> {
    if !admin_task_exists()? {
        return Ok(false);
    }
    let output = schtasks(
        &[
            "/Delete".to_string(),
            "/TN".to_string(),
            TASK_NAME.to_string(),
            "/F".to_string(),
        ],
        "удалить задачу",
    )?;
    if output.status.success() {
        Ok(true)
    } else {
        Err(schtasks_failure(&output, "удалить задачу"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_value_quotes_path_with_spaces_and_adds_flag() {
        let value = build_run_value(Path::new(
            r"C:\Program Files\Termidesk Mouse Emulator\tme.exe",
        ));
        assert_eq!(
            value,
            r#""C:\Program Files\Termidesk Mouse Emulator\tme.exe" --autostart"#
        );
    }

    #[test]
    fn admin_task_uses_logon_trigger_interactive_user_and_highest_level() {
        let exe = Path::new(r"C:\Program Files\tme\tme.exe");
        let args = admin_task_create_args(exe, r"PC\Admin");
        assert!(args.contains(&"/Create".to_string()));
        assert!(args.contains(&"ONLOGON".to_string()));
        assert!(args.contains(&"/IT".to_string()));
        assert!(args.windows(2).any(|pair| pair == ["/RL", "HIGHEST"]));
        assert!(args.windows(2).any(|pair| pair == ["/RU", r"PC\Admin"]));
        assert!(args.contains(&r#""C:\Program Files\tme\tme.exe" --autostart"#.to_string()));
    }
}
