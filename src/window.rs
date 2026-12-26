//! Viewer-window discovery, matching and per-frame safety checks.

use crate::config::Config;
use crate::geometry::Rect;
use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WindowFromPoint,
    GA_ROOT,
};

const EXPOSURE_FRACTIONS: [f64; 5] = [0.1, 0.3, 0.5, 0.7, 0.9];
const EXPOSURE_MIN_HITS: u32 = 13; // majority of the 5x5 sample grid

/// Snapshot of a visible top-level window. Coordinates are physical virtual-screen pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    pub rect: Rect,
    pub monitor_rect: Option<Rect>,
    pub visible: bool,
    pub minimized: bool,
    pub foreground: bool,
    pub fullscreen: bool,
    /// True when hit-testing a 5x5 grid inside this window's rectangle returns this window
    /// (or one of its child windows) at a majority of points. This is the per-monitor notion of
    /// "on top": the window is visibly frontmost on its own monitor even when the single global
    /// Windows foreground window belongs to another monitor.
    pub frontmost_on_monitor: bool,
}

impl WindowInfo {
    pub fn summary(&self) -> String {
        let title = if self.title.trim().is_empty() {
            "(без заголовка)"
        } else {
            self.title.as_str()
        };
        format!("{} — «{}»", self.process_name, title)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    /// Matching viewer that is frontmost on its own monitor (global foreground or visibly on top)
    /// and also satisfies the fullscreen requirement.
    Active(WindowInfo),
    /// A matching window is visible/frontmost but does not cover its monitor.
    ForegroundNotFullscreen(WindowInfo),
    /// A matching window exists, but none is visible/frontmost on its monitor.
    Inactive(WindowInfo),
    NotFound,
}

impl TargetState {
    pub fn active_window(&self) -> Option<&WindowInfo> {
        match self {
            TargetState::Active(window) => Some(window),
            _ => None,
        }
    }

    pub fn wait_reason(&self) -> Option<&'static str> {
        match self {
            TargetState::Active(_) => None,
            TargetState::ForegroundNotFullscreen(_) => {
                Some("окно Termidesk Viewer на переднем плане, но не занимает весь монитор")
            }
            TargetState::Inactive(_) => {
                Some("окно Termidesk Viewer найдено, но оно не видно на переднем плане (свёрнуто или перекрыто)")
            }
            TargetState::NotFound => {
                Some("активное полноэкранное окно Termidesk Viewer не найдено")
            }
        }
    }
}

/// Lower-case process name without directory or `.exe` suffix.
pub fn normalize_process_name(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let lower = base.to_lowercase();
    lower
        .strip_suffix(".exe")
        .unwrap_or(lower.as_str())
        .to_string()
}

pub fn process_matches(process_name: &str, cfg: &Config) -> bool {
    let candidate = normalize_process_name(process_name);
    !candidate.is_empty()
        && cfg
            .process_names
            .iter()
            .any(|configured| normalize_process_name(configured) == candidate)
}

pub fn title_matches(title: &str, cfg: &Config) -> bool {
    if cfg.window_title_contains.is_empty() {
        return true;
    }
    let lower_title = title.to_lowercase();
    cfg.window_title_contains
        .iter()
        .any(|needle| !needle.is_empty() && lower_title.contains(&needle.to_lowercase()))
}

/// Process/title/visibility match, independent of foreground and fullscreen state.
pub fn matches_target(info: &WindowInfo, cfg: &Config) -> bool {
    info.visible
        && !info.minimized
        && process_matches(&info.process_name, cfg)
        && title_matches(&info.title, cfg)
}

pub fn is_active_target(info: &WindowInfo, cfg: &Config) -> bool {
    matches_target(info, cfg)
        && (!cfg.require_fullscreen || info.fullscreen)
        && (info.foreground || info.frontmost_on_monitor)
}

/// Pure classification used by tests and by the discovery command.
pub fn classify_targets(windows: &[WindowInfo], cfg: &Config) -> TargetState {
    // Prefer the real global foreground window when it is a matching, eligible Termidesk window.
    if let Some(info) = windows
        .iter()
        .find(|w| w.foreground && matches_target(w, cfg))
    {
        if !cfg.require_fullscreen || info.fullscreen {
            return TargetState::Active(info.clone());
        }
    }

    // Windows only has one global foreground window, but each monitor has its own frontmost
    // window. A fullscreen Termidesk viewer that is visibly on top of its monitor stays a valid
    // target even if global keyboard focus is on another monitor/app. EnumWindows supplies the
    // windows in Z order, so the first exposed candidate is the highest in that order.
    if let Some(info) = windows.iter().find(|w| {
        matches_target(w, cfg)
            && w.frontmost_on_monitor
            && (!cfg.require_fullscreen || w.fullscreen)
    }) {
        return TargetState::Active(info.clone());
    }

    // A matching window is visibly frontmost/foreground but fails the fullscreen requirement.
    if let Some(info) = windows
        .iter()
        .find(|w| matches_target(w, cfg) && (w.foreground || w.frontmost_on_monitor))
    {
        return TargetState::ForegroundNotFullscreen(info.clone());
    }

    if let Some(info) = windows.iter().find(|w| matches_target(w, cfg)) {
        return TargetState::Inactive(info.clone());
    }
    TargetState::NotFound
}

/// Points on a 10%..90% grid inside `rect`, used for per-monitor hit-testing.
fn exposure_sample_points(rect: &Rect) -> Vec<POINT> {
    let width = rect.width();
    let height = rect.height();
    if width < 8 || height < 8 {
        return Vec::new();
    }
    let mut points = Vec::with_capacity(25);
    for fy in EXPOSURE_FRACTIONS {
        for fx in EXPOSURE_FRACTIONS {
            let x = (rect.left as f64 + fx * width as f64).floor() as i32;
            let y = (rect.top as f64 + fy * height as f64).floor() as i32;
            points.push(POINT { x, y });
        }
    }
    points
}

/// True when hit-testing sample points across the rectangle returns this top-level window at a
/// majority of points. `WindowFromPoint` descends into child windows, so compare the root ancestor.
fn is_exposed_window(hwnd: HWND, rect: &Rect) -> bool {
    let points = exposure_sample_points(rect);
    if points.is_empty() {
        return false;
    }
    let total = points.len() as u32;
    let mut hits = 0u32;
    // SAFETY: WindowFromPoint and GetAncestor are read-only hit-testing queries using valid point
    // coordinates; returned handles are only compared, not dereferenced or modified.
    unsafe {
        for point in points {
            let hit = WindowFromPoint(point);
            if hit.is_null() {
                continue;
            }
            if GetAncestor(hit, GA_ROOT) == hwnd {
                hits += 1;
            }
        }
    }
    hits >= EXPOSURE_MIN_HITS && hits * 2 >= total
}

unsafe extern "system" fn enum_windows_callback(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: `lparam` is the pointer to the Vec<HWND> supplied by `enumerate_windows` below.
    let handles = &mut *(lparam as *mut Vec<HWND>);
    if IsWindowVisible(hwnd) != 0 {
        handles.push(hwnd);
    }
    1
}

/// Enumerate visible top-level windows. Used for target discovery and `--list-windows`.
pub fn enumerate_windows() -> Vec<WindowInfo> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: callback only accesses the Vec pointer passed as lparam for the duration of this
    // synchronous EnumWindows call, and always returns 1 so enumeration is not cut short.
    unsafe {
        EnumWindows(
            Some(enum_windows_callback),
            (&mut handles as *mut Vec<HWND>) as LPARAM,
        );
    }

    // SAFETY: GetForegroundWindow is a simple user32 query.
    let foreground = unsafe { GetForegroundWindow() };
    let mut process_names: HashMap<u32, String> = HashMap::new();
    let mut result = Vec::with_capacity(handles.len());

    for hwnd in handles {
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out-pointer; hwnd came from EnumWindows.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            continue;
        }
        let process_name = process_names
            .entry(pid)
            .or_insert_with(|| process_name_for_pid(pid))
            .clone();
        let Some(rect) = window_rect(hwnd) else {
            continue;
        };
        let monitor_rect = monitor_rect_for_window(hwnd);
        let fullscreen = monitor_rect.is_some_and(|monitor| rect.covers(&monitor, 2));
        // SAFETY: IsIconic is a simple read-only query for a live window handle.
        let minimized = unsafe { IsIconic(hwnd) != 0 };
        let frontmost_on_monitor = !minimized && is_exposed_window(hwnd, &rect);
        result.push(WindowInfo {
            hwnd: hwnd as isize,
            pid,
            process_name,
            title: window_title(hwnd),
            rect,
            monitor_rect,
            visible: true,
            minimized,
            foreground: hwnd == foreground,
            fullscreen,
            frontmost_on_monitor,
        });
    }
    result
}

/// Query the current desktop state and classify the best matching viewer window.
pub fn find_target(cfg: &Config) -> TargetState {
    let windows = enumerate_windows();
    classify_targets(&windows, cfg)
}

/// Fast guard called before every injected frame. Aborts if the window is gone, hidden,
/// minimized, covered by another window on its monitor, or (when required) no longer covers its
/// monitor. Global foreground is intentionally not required: another monitor can hold global
/// focus while this viewer is still visibly frontmost on its own monitor.
pub fn still_active(hwnd: isize, cfg: &Config) -> Result<(), &'static str> {
    let handle = hwnd as HWND;
    // SAFETY: all calls below are read-only queries for a handle previously returned by
    // EnumWindows. A destroyed handle is detected by IsWindow before inspecting further.
    unsafe {
        if IsWindow(handle) == 0 {
            return Err("окно Termidesk закрыто");
        }
        if IsWindowVisible(handle) == 0 {
            return Err("окно Termidesk скрыто");
        }
        if IsIconic(handle) != 0 {
            return Err("окно Termidesk свёрнуто");
        }
    }
    let Some(rect) = window_rect(handle) else {
        return Err("не удалось получить размеры окна Termidesk");
    };
    if cfg.require_fullscreen {
        let Some(monitor) = monitor_rect_for_window(handle) else {
            return Err("не удалось определить монитор окна Termidesk");
        };
        if !rect.covers(&monitor, 2) {
            return Err("окно Termidesk больше не занимает весь монитор");
        }
    }
    if !is_exposed_window(handle, &rect) {
        return Err("окно Termidesk перекрыто другим окном на своём мониторе");
    }
    Ok(())
}

/// One-line description of the actual foreground window, for diagnostics/debug logs.
pub fn describe_foreground() -> String {
    match enumerate_windows()
        .into_iter()
        .find(|window| window.foreground)
    {
        Some(window) => format!(
            "{} (pid {}, {}x{} @ {},{}; полноэкранное: {})",
            window.summary(),
            window.pid,
            window.rect.width(),
            window.rect.height(),
            window.rect.left,
            window.rect.top,
            if window.fullscreen { "да" } else { "нет" }
        ),
        None => "не удалось определить активное окно".to_string(),
    }
}

/// PID of the actual global foreground window, if there is one.
pub fn foreground_pid() -> Option<u32> {
    // SAFETY: both calls are read-only user32 queries; pid is a valid out pointer.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        (pid != 0).then_some(pid)
    }
}

fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output buffer and hwnd is a live top-level window handle.
    let ok = unsafe { GetWindowRect(hwnd, &mut rect) };
    if ok == 0 {
        None
    } else {
        Some(Rect::new(rect.left, rect.top, rect.right, rect.bottom))
    }
}

fn monitor_rect_for_window(hwnd: HWND) -> Option<Rect> {
    // SAFETY: Both calls are read-only queries. MONITORINFO has its cbSize initialised as the
    // Win32 contract requires; the handle is only used within this function.
    unsafe {
        let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT::default(),
            rcWork: RECT::default(),
            dwFlags: 0,
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        Some(Rect::new(
            info.rcMonitor.left,
            info.rcMonitor.top,
            info.rcMonitor.right,
            info.rcMonitor.bottom,
        ))
    }
}

fn window_title(hwnd: HWND) -> String {
    // SAFETY: Bounds are obtained from GetWindowTextLengthW; the vector is large enough for the
    // resulting UTF-16 text plus a terminating NUL.
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
        if copied <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buffer[..copied as usize])
        }
    }
}

fn process_name_for_pid(pid: u32) -> String {
    // SAFETY: OpenProcess returns a kernel handle or null. The handle is closed exactly once at
    // the end; QueryFullProcessImageNameW receives a valid buffer and its current length.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        );
        CloseHandle(process);
        if ok == 0 || length == 0 {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Path::new(&path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::geometry::Rect;

    fn window(process: &str, title: &str, foreground: bool, fullscreen: bool) -> WindowInfo {
        WindowInfo {
            hwnd: 100,
            pid: 42,
            process_name: process.to_string(),
            title: title.to_string(),
            rect: Rect::new(0, 0, 1920, 1080),
            monitor_rect: Some(Rect::new(0, 0, 1920, 1080)),
            visible: true,
            minimized: false,
            foreground,
            fullscreen,
            frontmost_on_monitor: foreground,
        }
    }

    #[test]
    fn process_names_ignore_case_path_and_exe_suffix() {
        assert_eq!(
            normalize_process_name(" C:\\Program Files\\UVEON\\VDI-Viewer.EXE "),
            "vdi-viewer"
        );
        assert_eq!(normalize_process_name("vdi-viewer"), "vdi-viewer");
    }

    #[test]
    fn process_filter_supports_exe_in_config() {
        let mut cfg = Config::default();
        cfg.process_names = vec!["VDI-Viewer.exe".into()];
        assert!(process_matches("vdi-viewer", &cfg));
        assert!(!process_matches("notepad", &cfg));
        assert!(!process_matches("", &cfg));
    }

    #[test]
    fn empty_title_filter_matches_any_title() {
        let cfg = Config::default();
        assert!(title_matches("", &cfg));
        assert!(title_matches("Termidesk Viewer", &cfg));
    }

    #[test]
    fn title_filter_is_case_insensitive_and_any_of() {
        let mut cfg = Config::default();
        cfg.window_title_contains = vec!["Termidesk".into(), "VDI".into()];
        assert!(title_matches("termidesk viewer - session", &cfg));
        assert!(title_matches("My vdi screen", &cfg));
        assert!(!title_matches("Notepad", &cfg));
    }

    #[test]
    fn classify_requires_foreground_and_fullscreen() {
        let cfg = Config::default();
        let active = window("vdi-viewer", "Termidesk Viewer", true, true);
        assert!(matches!(
            classify_targets(&[active], &cfg),
            TargetState::Active(_)
        ));

        let not_full = window("vdi-viewer", "Termidesk Viewer", true, false);
        assert!(matches!(
            classify_targets(&[not_full], &cfg),
            TargetState::ForegroundNotFullscreen(_)
        ));

        let inactive = window("vdi-viewer", "Termidesk Viewer", false, true);
        assert!(matches!(
            classify_targets(&[inactive], &cfg),
            TargetState::Inactive(_)
        ));

        let other = window("notepad", "Блокнот", true, true);
        assert_eq!(classify_targets(&[other], &cfg), TargetState::NotFound);
    }

    #[test]
    fn fullscreen_requirement_can_be_disabled() {
        let mut cfg = Config::default();
        cfg.require_fullscreen = false;
        let not_full = window("vdi-viewer", "Termidesk Viewer", true, false);
        assert!(matches!(
            classify_targets(&[not_full], &cfg),
            TargetState::Active(_)
        ));
    }

    #[test]
    fn minimized_or_hidden_windows_do_not_match() {
        let cfg = Config::default();
        let mut minimized = window("vdi-viewer", "Termidesk Viewer", true, true);
        minimized.minimized = true;
        assert_eq!(classify_targets(&[minimized], &cfg), TargetState::NotFound);

        let mut hidden = window("vdi-viewer", "Termidesk Viewer", true, true);
        hidden.visible = false;
        assert_eq!(classify_targets(&[hidden], &cfg), TargetState::NotFound);
    }

    #[test]
    fn foreground_other_is_not_a_target() {
        let cfg = Config::default();
        let viewer = window("vdi-viewer", "Termidesk Viewer", false, true);
        let other = window("notepad", "Блокнот", true, true);
        assert!(matches!(
            classify_targets(&[viewer, other], &cfg),
            TargetState::Inactive(_)
        ));
    }

    #[test]
    fn active_state_returns_window_and_wait_reasons_differ() {
        let cfg = Config::default();
        let active = window("vdi-viewer", "Termidesk Viewer", true, true);
        let state = classify_targets(&[active], &cfg);
        assert_eq!(state.wait_reason(), None);
        assert_eq!(state.active_window().unwrap().pid, 42);
        assert!(TargetState::NotFound.wait_reason().is_some());
    }

    #[test]
    fn two_viewer_windows_select_the_foreground_one() {
        let cfg = Config::default();
        let mut left = window("vdi-viewer", "VARM Developer Sigma Win", false, true);
        left.hwnd = 10;
        left.rect = Rect::new(0, 0, 3840, 2160);
        left.monitor_rect = Some(Rect::new(0, 0, 3840, 2160));
        let mut right = window("vdi-viewer", "VARM Developer Sigma Win", true, true);
        right.hwnd = 20;
        right.rect = Rect::new(3840, 0, 7680, 2160);
        right.monitor_rect = Some(Rect::new(3840, 0, 7680, 2160));

        match classify_targets(&[left, right], &cfg) {
            TargetState::Active(active) => assert_eq!(active.hwnd, 20),
            other => panic!("expected foreground right viewer, got {other:?}"),
        }
    }

    #[test]
    fn exposed_viewer_without_global_foreground_is_active() {
        let cfg = Config::default();
        let terminal = window("windowsterminal", "Windows PowerShell", true, false);
        let mut viewer = window("vdi-viewer", "VARM Developer Sigma Win", false, true);
        viewer.hwnd = 30;
        viewer.frontmost_on_monitor = true;

        match classify_targets(&[terminal, viewer], &cfg) {
            TargetState::Active(active) => assert_eq!(active.hwnd, 30),
            other => panic!("expected exposed viewer to be active, got {other:?}"),
        }
    }

    #[test]
    fn exposed_fullscreen_viewer_wins_over_foreground_windowed_viewer() {
        let cfg = Config::default();
        let mut windowed_fg = window("vdi-viewer", "VARM Developer Sigma Win", true, false);
        windowed_fg.hwnd = 10;
        let mut exposed_fullscreen = window("vdi-viewer", "VARM Developer Sigma Win", false, true);
        exposed_fullscreen.hwnd = 20;
        exposed_fullscreen.frontmost_on_monitor = true;

        match classify_targets(&[windowed_fg, exposed_fullscreen], &cfg) {
            TargetState::Active(active) => assert_eq!(active.hwnd, 20),
            other => panic!("expected exposed fullscreen viewer, got {other:?}"),
        }
    }

    #[test]
    fn multiple_exposed_viewers_use_enumeration_order_without_global_foreground() {
        let cfg = Config::default();
        let other = window("notepad", "Блокнот", true, false);
        let mut first = window("vdi-viewer", "VARM Developer Sigma Win", false, true);
        first.hwnd = 10;
        first.frontmost_on_monitor = true;
        let mut second = window("vdi-viewer", "VARM Developer Sigma Win", false, true);
        second.hwnd = 20;
        second.frontmost_on_monitor = true;

        match classify_targets(&[other, first, second], &cfg) {
            TargetState::Active(active) => assert_eq!(active.hwnd, 10),
            other => panic!("expected first exposed viewer, got {other:?}"),
        }
    }

    #[test]
    fn exposure_grid_is_inside_the_rectangle() {
        let rect = Rect::new(3840, 0, 7680, 2160);
        let points = exposure_sample_points(&rect);
        assert_eq!(points.len(), 25);
        assert!(points
            .iter()
            .all(|p| rect.contains(crate::geometry::Point::new(p.x, p.y))));
        assert!(exposure_sample_points(&Rect::new(0, 0, 1, 1)).is_empty());
    }
}
