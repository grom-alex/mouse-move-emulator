//! JSON configuration, defaults and validation.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MovementMode {
    /// Relative mouse deltas (`MOUSEEVENTF_MOVE`). Best for captured/remote mouse input.
    Relative,
    /// Absolute pointer positions over the whole virtual desktop.
    Absolute,
}

impl fmt::Display for MovementMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            MovementMode::Relative => "relative",
            MovementMode::Absolute => "absolute",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Off,
}

impl LogLevel {
    pub fn label(self) -> &'static str {
        match self {
            LogLevel::Error => "ERROR",
            LogLevel::Warn => "WARN",
            LogLevel::Info => "INFO",
            LogLevel::Debug => "DEBUG",
            LogLevel::Off => "OFF",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => Some(LogLevel::Error),
            "warn" | "warning" => Some(LogLevel::Warn),
            "info" => Some(LogLevel::Info),
            "debug" => Some(LogLevel::Debug),
            "off" | "none" | "silent" => Some(LogLevel::Off),
            _ => None,
        }
    }

    /// Whether a message of severity `message` should be written at this threshold.
    pub fn allows(self, message: LogLevel) -> bool {
        self != LogLevel::Off && message != LogLevel::Off && message <= self
    }
}

/// All tunables of the emulator. Unknown JSON keys are rejected to catch typos.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Executable names (case-insensitive, `.exe` optional) of Termidesk Viewer.
    pub process_names: Vec<String>,
    /// If non-empty, the window title must contain at least one of these substrings.
    pub window_title_contains: Vec<String>,
    /// Require the viewer window to cover its entire monitor (F11 full screen).
    pub require_fullscreen: bool,
    /// Local idle time before a burst. Must stay safely below the remote lock timeout (5 min).
    pub idle_threshold_seconds: u64,
    /// `relative` (default) or `absolute`.
    pub movement_mode: MovementMode,
    pub min_distance_pixels: i32,
    pub max_distance_pixels: i32,
    pub move_duration_min_ms: u64,
    pub move_duration_max_ms: u64,
    /// Interval between planned trajectory frames.
    pub step_interval_ms: u64,
    /// Safe inset from the viewer window edges. A pointer outside the active window's inset is
    /// first moved into this safe interior (from another monitor/window or from the edge zone).
    /// The same margin bounds the normal wiggle trajectory.
    pub margin_pixels: i32,
    /// Retrace the local wiggle backwards. A relocation from outside/edge is intentionally kept
    /// in the active window; its saved pre-idle origin is restored on real user activity.
    pub return_to_origin: bool,
    /// Pause at the far point when returning.
    pub turnaround_pause_ms: u64,
    pub log_level: LogLevel,
    /// `null`/omitted: `%LOCALAPPDATA%\TermideskMouseEmulator\mouse-emulator.log`.
    /// A relative path is resolved against the directory containing config.json.
    pub log_file: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            process_names: vec!["vdi-viewer".to_string(), "termidesk-viewer".to_string()],
            window_title_contains: Vec::new(),
            require_fullscreen: true,
            idle_threshold_seconds: 150,
            movement_mode: MovementMode::Relative,
            min_distance_pixels: 60,
            max_distance_pixels: 200,
            move_duration_min_ms: 550,
            move_duration_max_ms: 950,
            step_interval_ms: 15,
            margin_pixels: 48,
            return_to_origin: true,
            turnaround_pause_ms: 120,
            log_level: LogLevel::Info,
            log_file: None,
        }
    }
}

impl Config {
    /// Trim user-provided strings and discard empty list items.
    pub fn normalize(&mut self) {
        for name in &mut self.process_names {
            *name = name.trim().to_string();
        }
        self.process_names.retain(|name| !name.is_empty());
        for title in &mut self.window_title_contains {
            *title = title.trim().to_string();
        }
        self.window_title_contains.retain(|title| !title.is_empty());
        if let Some(path) = &self.log_file {
            let trimmed = path.trim();
            self.log_file = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
    }

    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.process_names.is_empty() {
            errors.push("process_names: нужен хотя бы один процесс (например, vdi-viewer).".into());
        }
        if self.process_names.iter().any(|name| name.trim().is_empty()) {
            errors.push("process_names: пустые имена не допускаются.".into());
        }
        if self
            .window_title_contains
            .iter()
            .any(|title| title.trim().is_empty())
        {
            errors.push("window_title_contains: пустые строки не допускаются.".into());
        }
        if !(10..=240).contains(&self.idle_threshold_seconds) {
            errors.push("idle_threshold_seconds: допустимо 10..240 (меньше 5-минутного таймаута блокировки).".into());
        }
        if !(10..=2000).contains(&self.min_distance_pixels) {
            errors.push("min_distance_pixels: допустимо 10..2000.".into());
        }
        if !(10..=2000).contains(&self.max_distance_pixels)
            || self.max_distance_pixels < self.min_distance_pixels
        {
            errors.push("max_distance_pixels: должно быть в диапазоне 10..2000 и не меньше min_distance_pixels.".into());
        }
        if !(100..=30000).contains(&self.move_duration_min_ms) {
            errors.push("move_duration_min_ms: допустимо 100..30000.".into());
        }
        if !(100..=30000).contains(&self.move_duration_max_ms)
            || self.move_duration_max_ms < self.move_duration_min_ms
        {
            errors.push("move_duration_max_ms: должно быть в диапазоне 100..30000 и не меньше move_duration_min_ms.".into());
        }
        if !(5..=250).contains(&self.step_interval_ms) {
            errors.push("step_interval_ms: допустимо 5..250.".into());
        }
        if self.move_duration_min_ms < self.step_interval_ms.saturating_mul(4) {
            errors.push(
                "move_duration_min_ms: должно быть не меньше четырёх интервалов шага.".into(),
            );
        }
        if !(8..=400).contains(&self.margin_pixels) {
            errors.push("margin_pixels: допустимо 8..400.".into());
        }
        if self.turnaround_pause_ms > 2000 {
            errors.push("turnaround_pause_ms: допустимо не более 2000.".into());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub source_path: Option<PathBuf>,
}

pub fn default_config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("config.json")
}

/// Load `explicit` (must exist) or `config.json` next to the current EXE. If neither exists,
/// built-in defaults are used. Errors are returned as human-readable Russian text.
pub fn load_config(explicit: Option<&Path>) -> Result<LoadedConfig, String> {
    let chosen = match explicit {
        Some(path) => Some((path.to_path_buf(), true)),
        None => {
            let default = default_config_path();
            if default.is_file() {
                Some((default, false))
            } else {
                None
            }
        }
    };

    let Some((path, was_explicit)) = chosen else {
        let config = Config::default();
        if let Err(errors) = config.validate() {
            return Err(format!(
                "Встроенная конфигурация некорректна:\n{}",
                errors.join("\n")
            ));
        }
        return Ok(LoadedConfig {
            config,
            source_path: None,
        });
    };

    let raw = fs::read_to_string(&path).map_err(|error| {
        format!(
            "Не удалось прочитать конфигурацию {}: {error}",
            path.display()
        )
    })?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut config: Config = serde_json::from_str(raw)
        .map_err(|error| format!("Ошибка JSON в {}: {error}", path.display()))?;
    config.normalize();
    if let Err(errors) = config.validate() {
        return Err(format!(
            "Ошибки конфигурации {}:\n{}",
            path.display(),
            errors.join("\n")
        ));
    }
    // If an explicitly supplied default-like file exists, remember it. For an explicit path that
    // is missing, the read above already produced an error, so `was_explicit` only documents intent.
    let _ = was_explicit;
    Ok(LoadedConfig {
        config,
        source_path: Some(path),
    })
}

/// Resolve the log file path: explicit path -> config-relative -> %LOCALAPPDATA% fallback.
pub fn resolve_log_path(cfg: &Config, config_source: Option<&Path>) -> PathBuf {
    if let Some(raw) = &cfg.log_file {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            return path;
        }
        let base = config_source
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        return base.join(path);
    }

    let mut dir = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            config_source
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        });
    dir.push("TermideskMouseEmulator");
    dir.join("mouse-emulator.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert!(Config::default().validate().is_ok());
    }

    #[test]
    fn default_threshold_leaves_two_and_a_half_minutes_of_margin() {
        assert_eq!(Config::default().idle_threshold_seconds, 150);
        assert!(Config::default().idle_threshold_seconds < 300);
    }

    #[test]
    fn partial_json_uses_defaults_for_missing_fields() {
        let mut cfg: Config = serde_json::from_str(r#"{"idle_threshold_seconds": 120}"#).unwrap();
        cfg.normalize();
        assert_eq!(cfg.idle_threshold_seconds, 120);
        assert_eq!(cfg.process_names, Config::default().process_names);
        assert_eq!(cfg.movement_mode, MovementMode::Relative);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn unknown_json_key_is_rejected() {
        let result: Result<Config, _> = serde_json::from_str(r#"{"idle_threshold_second": 120}"#);
        assert!(result.is_err());
    }

    #[test]
    fn validation_catches_dangerous_or_nonsensical_values() {
        let mut cfg = Config::default();
        cfg.idle_threshold_seconds = 300;
        cfg.min_distance_pixels = 500;
        cfg.max_distance_pixels = 100;
        cfg.process_names.clear();
        let errors = cfg.validate().unwrap_err();
        assert!(errors.iter().any(|e| e.contains("idle_threshold_seconds")));
        assert!(errors.iter().any(|e| e.contains("max_distance_pixels")));
        assert!(errors.iter().any(|e| e.contains("process_names")));
    }

    #[test]
    fn normalize_trims_lists_and_log_path() {
        let mut cfg = Config::default();
        cfg.process_names = vec!["  vdi-viewer ".into(), "  ".into()];
        cfg.window_title_contains = vec![" Termidesk ".into(), "".into()];
        cfg.log_file = Some("  ".into());
        cfg.normalize();
        assert_eq!(cfg.process_names, vec!["vdi-viewer"]);
        assert_eq!(cfg.window_title_contains, vec!["Termidesk"]);
        assert_eq!(cfg.log_file, None);
    }

    #[test]
    fn log_level_parsing_and_filtering() {
        assert_eq!(LogLevel::parse("INFO"), Some(LogLevel::Info));
        assert_eq!(LogLevel::parse("wat"), None);
        assert!(LogLevel::Info.allows(LogLevel::Warn));
        assert!(LogLevel::Info.allows(LogLevel::Info));
        assert!(!LogLevel::Info.allows(LogLevel::Debug));
        assert!(!LogLevel::Off.allows(LogLevel::Error));
    }

    #[test]
    fn relative_log_path_is_resolved_next_to_config() {
        let mut cfg = Config::default();
        cfg.log_file = Some("logs/tme.log".into());
        let p = resolve_log_path(&cfg, Some(Path::new("C:/app/config.json")));
        assert_eq!(p, PathBuf::from("C:/app/logs/tme.log"));
    }
}
