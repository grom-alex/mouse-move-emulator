//! Per-user autostart through `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Only the GUI-subsystem background executable is registered, so Windows never flashes a console
//! window at sign-in. No elevation or scheduled task is required.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "TermideskMouseEmulator";
pub const BACKGROUND_EXE_NAME: &str = "tme.exe";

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
}
