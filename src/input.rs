//! Win32 mouse input: cursor position, DPI awareness and `SendInput` wrappers.

use crate::geometry::{Point, Rect};
use std::fmt;
use std::mem::size_of;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// Switch this process to per-monitor DPI awareness so window, monitor and cursor coordinates are
/// all reported in physical pixels. Safe to call more than once; failure (for example if DPI
/// awareness was already set by the host) is intentionally ignored.
pub fn set_dpi_awareness() {
    // SAFETY: no pointers are involved; the call only changes process-wide DPI behaviour.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn cursor_position() -> Option<Point> {
    let mut point = windows_sys::Win32::Foundation::POINT::default();
    // SAFETY: `point` is a valid output structure for the duration of the call.
    let ok = unsafe { GetCursorPos(&mut point) };
    if ok != 0 {
        Some(Point::new(point.x, point.y))
    } else {
        None
    }
}

/// Move the cursor directly to a virtual-screen pixel (physical pixels because the process is
/// per-monitor DPI aware). This is positioning, not a mouse input event: it lets the next
/// relative `SendInput` series start inside the target window. Returns the Win32 error code on
/// failure.
pub fn set_cursor_position(point: Point) -> Result<(), InputError> {
    // SAFETY: SetCursorPos only changes the cursor position; it needs no pointers or handles.
    let ok = unsafe { SetCursorPos(point.x, point.y) };
    if ok != 0 {
        Ok(())
    } else {
        Err(InputError {
            code: unsafe { GetLastError() } as u32,
        })
    }
}

/// Bounding rectangle of the whole virtual desktop in physical pixels.
pub fn virtual_screen_rect() -> Option<Rect> {
    // SAFETY: GetSystemMetrics only reads process-independent system metrics.
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if width <= 0 || height <= 0 {
            None
        } else {
            Some(Rect::new(
                left,
                top,
                left.saturating_add(width),
                top.saturating_add(height),
            ))
        }
    }
}

/// Convert a virtual-screen pixel point to the 0..=65535 coordinate space used by
/// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`.
pub fn normalize_absolute(point: Point, screen: &Rect) -> (i32, i32) {
    let width = screen.width().max(1);
    let height = screen.height().max(1);
    let rel_x = (point.x as i64 - screen.left as i64).clamp(0, (width - 1) as i64);
    let rel_y = (point.y as i64 - screen.top as i64).clamp(0, (height - 1) as i64);
    let nx = if width <= 1 {
        0
    } else {
        rel_x * 65535 / (width - 1) as i64
    };
    let ny = if height <= 1 {
        0
    } else {
        rel_y * 65535 / (height - 1) as i64
    };
    (nx as i32, ny as i32)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputError {
    pub code: u32,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            5 => write!(
                f,
                "SendInput отклонён Windows (код 5, доступ запрещён). Окно Termidesk может быть запущено с более высокими правами — запустите эмулятор с тем же уровнем прав."
            ),
            0 => write!(f, "SendInput не выполнен"),
            code => write!(f, "SendInput не выполнен (код ошибки Windows {code})"),
        }
    }
}

impl std::error::Error for InputError {}

fn send_mouse(dx: i32, dy: i32, flags: u32) -> Result<(), InputError> {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one correctly-sized INPUT containing only a mouse move is passed to SendInput.
    // No button or wheel flags are ever set in this program.
    let sent = unsafe { SendInput(1, &input as *const INPUT, size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok(())
    } else {
        let code = unsafe { GetLastError() } as u32;
        Err(InputError { code })
    }
}

/// Synthesize a relative mouse move. Both values are in pointer units (not pixels if Windows
/// pointer acceleration is enabled). Never sends button or wheel events.
pub fn send_relative(dx: i32, dy: i32) -> Result<(), InputError> {
    if dx == 0 && dy == 0 {
        return Ok(());
    }
    send_mouse(dx, dy, MOUSEEVENTF_MOVE)
}

/// Synthesize an absolute mouse move over the virtual desktop. A zero delta relative to the
/// current pointer still costs one event, so callers use this only at trajectory endpoints if at
/// all. Never sends button or wheel events.
pub fn send_absolute(point: Point, screen: &Rect) -> Result<(), InputError> {
    let (nx, ny) = normalize_absolute(point, screen);
    send_mouse(
        nx,
        ny,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_structure_matches_native_layout() {
        let expected = if cfg!(target_pointer_width = "64") {
            40
        } else {
            28
        };
        assert_eq!(size_of::<INPUT>(), expected);
    }

    #[test]
    fn absolute_normalization_hits_both_corners() {
        let screen = Rect::new(0, 0, 1920, 1080);
        assert_eq!(normalize_absolute(Point::new(0, 0), &screen), (0, 0));
        assert_eq!(
            normalize_absolute(Point::new(1919, 1079), &screen),
            (65535, 65535)
        );
    }

    #[test]
    fn absolute_normalization_supports_negative_virtual_origin() {
        let screen = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(normalize_absolute(Point::new(-1920, 0), &screen), (0, 0));
        let last_left_monitor = (1919i64 * 65535 / 3839) as i32;
        assert_eq!(
            normalize_absolute(Point::new(-1, 1079), &screen),
            (last_left_monitor, 65535)
        );
        let first_right_monitor = (1920i64 * 65535 / 3839) as i32;
        assert_eq!(
            normalize_absolute(Point::new(0, 10), &screen).0,
            first_right_monitor
        );
        assert!(first_right_monitor > last_left_monitor);
    }

    #[test]
    fn absolute_normalization_clamps_outside_points() {
        let screen = Rect::new(0, 0, 100, 50);
        assert_eq!(normalize_absolute(Point::new(-999, -999), &screen), (0, 0));
        assert_eq!(
            normalize_absolute(Point::new(999, 999), &screen),
            (65535, 65535)
        );
    }
}
