//! Small dependency-free logger used by both the background binary and the CLI.

use crate::config::LogLevel;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub struct Logger {
    level: LogLevel,
    console: bool,
    file: Option<File>,
}

impl Logger {
    pub fn console(level: LogLevel) -> Self {
        Self {
            level,
            console: true,
            file: None,
        }
    }

    /// Open (append) the log file and rotate one previous file when it grows past 2 MiB.
    pub fn open_file(level: LogLevel, path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        if fs::metadata(path)
            .map(|m| m.len() >= MAX_LOG_BYTES)
            .unwrap_or(false)
        {
            let old_path = backup_path(path);
            if old_path.exists() {
                let _ = fs::remove_file(&old_path);
            }
            let _ = fs::rename(path, &old_path);
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            level,
            console: false,
            file: Some(file),
        })
    }

    pub fn level(&self) -> LogLevel {
        self.level
    }

    pub fn enabled(&self, level: LogLevel) -> bool {
        self.level.allows(level)
    }

    pub fn log(&mut self, level: LogLevel, message: &str) {
        if !self.level.allows(level) {
            return;
        }
        let line = format!("{} [{}] {}", timestamp(), level.label(), message);
        if self.console {
            if matches!(level, LogLevel::Error | LogLevel::Warn) {
                eprintln!("{line}");
            } else {
                println!("{line}");
            }
        }
        if let Some(file) = self.file.as_mut() {
            let result = writeln!(file, "{line}").and_then(|_| file.flush());
            if result.is_err() {
                self.file = None;
            }
        }
    }

    pub fn error(&mut self, message: impl AsRef<str>) {
        self.log(LogLevel::Error, message.as_ref());
    }

    pub fn warn(&mut self, message: impl AsRef<str>) {
        self.log(LogLevel::Warn, message.as_ref());
    }

    pub fn info(&mut self, message: impl AsRef<str>) {
        self.log(LogLevel::Info, message.as_ref());
    }

    pub fn debug(&mut self, message: impl AsRef<str>) {
        self.log(LogLevel::Debug, message.as_ref());
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mouse-emulator.log".to_string());
    path.with_file_name(format!("{file_name}.old"))
}

fn timestamp() -> String {
    let mut st = SYSTEMTIME::default();
    // SAFETY: GetLocalTime fills the provided SYSTEMTIME; it returns no error code.
    unsafe { GetLocalTime(&mut st) };
    if st.wYear == 0 {
        return "0000-00-00 00:00:00.000".to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}
