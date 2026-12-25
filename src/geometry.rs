//! Small, platform-independent geometry types used by the path and window logic.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Point) -> f64 {
        let dx = (self.x as f64) - (other.x as f64);
        let dy = (self.y as f64) - (other.y as f64);
        (dx * dx + dy * dy).sqrt()
    }
}

/// Half-open rectangle in virtual-screen pixels: `left..right`, `top..bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(&self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn contains(&self, point: Point) -> bool {
        !self.is_empty()
            && point.x >= self.left
            && point.x < self.right
            && point.y >= self.top
            && point.y < self.bottom
    }

    /// Shrink all sides by `margin` pixels. The result can be empty; callers must check.
    pub fn inset(&self, margin: i32) -> Rect {
        Rect {
            left: self.left.saturating_add(margin),
            top: self.top.saturating_add(margin),
            right: self.right.saturating_sub(margin),
            bottom: self.bottom.saturating_sub(margin),
        }
    }

    /// Clamp a point into the half-open rectangle. Returns `None` for an empty rectangle.
    pub fn clamp_point(&self, point: Point) -> Option<Point> {
        if self.is_empty() {
            return None;
        }
        Some(Point {
            x: point.x.clamp(self.left, self.right - 1),
            y: point.y.clamp(self.top, self.bottom - 1),
        })
    }

    /// True when `self` covers the whole `other` rectangle, allowing `tolerance` pixels of
    /// overshoot/undershoot. Used to recognise a viewer window that fills its monitor.
    pub fn covers(&self, other: &Rect, tolerance: i32) -> bool {
        self.left <= other.left.saturating_add(tolerance)
            && self.top <= other.top.saturating_add(tolerance)
            && self.right >= other.right.saturating_sub(tolerance)
            && self.bottom >= other.bottom.saturating_sub(tolerance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_dimensions_and_contains_are_half_open() {
        let r = Rect::new(10, 20, 30, 40);
        assert_eq!(r.width(), 20);
        assert_eq!(r.height(), 20);
        assert!(r.contains(Point::new(10, 20)));
        assert!(r.contains(Point::new(29, 39)));
        assert!(!r.contains(Point::new(30, 39)));
        assert!(!r.contains(Point::new(29, 40)));
    }

    #[test]
    fn inset_can_become_empty() {
        let r = Rect::new(0, 0, 100, 100).inset(60);
        assert!(r.is_empty());
        assert_eq!(r.clamp_point(Point::new(1, 1)), None);
    }

    #[test]
    fn clamp_uses_last_inside_pixel() {
        let r = Rect::new(-100, -50, 100, 50);
        assert_eq!(
            r.clamp_point(Point::new(-999, 999)),
            Some(Point::new(-100, 49))
        );
    }

    #[test]
    fn covers_handles_tolerance_and_oversized_window() {
        let monitor = Rect::new(0, 0, 1920, 1080);
        assert!(Rect::new(0, 0, 1920, 1080).covers(&monitor, 2));
        assert!(Rect::new(-8, -8, 1928, 1088).covers(&monitor, 2));
        assert!(Rect::new(0, 0, 1919, 1079).covers(&monitor, 2));
        assert!(!Rect::new(0, 0, 1920, 1040).covers(&monitor, 2));
        assert!(!Rect::new(100, 0, 2020, 1080).covers(&monitor, 2));
    }

    #[test]
    fn distance_uses_euclidean_metric() {
        assert!((Point::new(0, 0).distance(Point::new(3, 4)) - 5.0).abs() < 1e-12);
    }
}
