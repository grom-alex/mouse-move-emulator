//! Background-binary plumbing: single instance, named stop event and startup.

use crate::config::{self, Config, LogLevel};
use crate::engine::{self, RunOptions, StopReason};
use crate::input;
use crate::logging::Logger;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

pub const MUTEX_NAME: &str = "Local\\TermideskMouseEmulator.SingleInstance.v1";
pub const STOP_EVENT_NAME: &str = "Local\\TermideskMouseEmulator.Stop.v1";

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A session-local named mutex that prevents two background emulators from running at once.
pub struct InstanceMutex {
    handle: HANDLE,
}

impl InstanceMutex {
    /// Returns `Ok(None)` when another instance already owns the mutex.
    pub fn acquire() -> Result<Option<Self>, String> {
        let name = wide(MUTEX_NAME);
        // SAFETY: valid NUL-terminated wide string; null security attributes requests default ACL.
        let handle = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
        if handle.is_null() {
            return Err(format!("CreateMutexW: {}", std::io::Error::last_os_error()));
        }
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_exists {
            unsafe { CloseHandle(handle) };
            Ok(None)
        } else {
            Ok(Some(Self { handle }))
        }
    }
}

impl Drop for InstanceMutex {
    fn drop(&mut self) {
        // SAFETY: handle was created by CreateMutexW and is closed exactly once here.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Manual-reset named event owned by the background instance. The CLI opens the same event by
/// name and signals it to request a graceful shutdown.
pub struct StopEvent {
    handle: HANDLE,
}

impl StopEvent {
    pub fn create() -> Result<Self, String> {
        let name = wide(STOP_EVENT_NAME);
        // SAFETY: valid NUL-terminated name, manual-reset event, initially non-signalled.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        if handle.is_null() {
            Err(format!("CreateEventW: {}", std::io::Error::last_os_error()))
        } else {
            Ok(Self { handle })
        }
    }

    pub fn is_signaled(&self) -> bool {
        // SAFETY: zero-timeout wait on a valid event handle; manual-reset means it stays signalled.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        // SAFETY: handle is owned by this struct and closed exactly once.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Ask a running background instance to stop. Returns false when no background instance owns the
/// named stop event.
pub fn signal_stop() -> bool {
    let name = wide(STOP_EVENT_NAME);
    // SAFETY: OpenEventW only opens an existing object; it never creates a new event here.
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    let signalled = unsafe { SetEvent(handle) != 0 };
    unsafe { CloseHandle(handle) };
    signalled
}

fn stop_reason_text(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stopped => "команда остановки",
        StopReason::DurationReached => "истекло время работы",
        StopReason::OnceDone => "одиночная серия выполнена",
        StopReason::OnceFailed => "одиночная серия не выполнена",
    }
}

fn write_startup_error(message: &str) {
    // The GUI binary has no console. If config parsing failed, try to leave a note in the normal
    // log location so a silent autostart failure is still diagnosable.
    let fallback = Config::default();
    let path = config::resolve_log_path(&fallback, None);
    if let Ok(mut logger) = Logger::open_file(LogLevel::Error, &path) {
        logger.error(message);
    }
}

/// Entry point of `tme.exe` (Windows GUI subsystem: no console window).
pub fn run_background() -> i32 {
    input::set_dpi_awareness();

    let loaded = match config::load_config(None) {
        Ok(loaded) => loaded,
        Err(error) => {
            write_startup_error(&format!("Ошибка запуска: {error}"));
            return 1;
        }
    };
    let cfg = loaded.config;
    let log_path = config::resolve_log_path(&cfg, loaded.source_path.as_deref());
    let mut logger = match Logger::open_file(cfg.log_level, &log_path) {
        Ok(logger) => logger,
        Err(error) => {
            write_startup_error(&format!(
                "Не удалось открыть лог {}: {error}",
                log_path.display()
            ));
            return 1;
        }
    };

    let _instance = match InstanceMutex::acquire() {
        Ok(Some(mutex)) => mutex,
        Ok(None) => {
            logger.info("Экземпляр уже запущен — повторный запуск не требуется.");
            return 0;
        }
        Err(error) => {
            logger.error(format!(
                "Не удалось создать мьютекс единственного экземпляра: {error}"
            ));
            return 1;
        }
    };

    let stop_event = match StopEvent::create() {
        Ok(event) => event,
        Err(error) => {
            logger.error(format!("Не удалось создать событие остановки: {error}"));
            return 1;
        }
    };

    let source = loaded
        .source_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "встроенные значения".to_string());
    logger.info(format!(
        "TermideskMouseEmulator {} запущен. Конфигурация: {}. Лог: {}.",
        crate::version(),
        source,
        log_path.display()
    ));

    let summary = engine::run(&cfg, &mut logger, RunOptions::default(), &|| {
        stop_event.is_signaled()
    });
    logger.info(format!(
        "Эмулятор остановлен ({}); серий выполнено: {}.",
        stop_reason_text(summary.reason),
        summary.bursts
    ));
    0
}
