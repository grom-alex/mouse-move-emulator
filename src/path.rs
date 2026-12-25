//! Smooth, bounded, human-like pointer trajectories.
//!
//! A burst is generated from the current pointer position and stays inside the viewer window.
//! When `return_to_origin` is enabled the return leg retraces the outbound path in reverse: with
//! relative input the return deltas are exact negations of the outbound deltas in reverse order.

use crate::config::Config;
use crate::geometry::{Point, Rect};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Small self-contained PRNG (SplitMix64). Avoids an extra dependency and is deterministic
/// for unit tests when seeded explicitly.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn from_entropy() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let stack_marker = 0u8;
        let address = (&stack_marker as *const u8) as u64;
        let seed = now ^ (std::process::id() as u64).rotate_left(17) ^ address.rotate_left(33);
        Self::new(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn range_f64(&mut self, low: f64, high: f64) -> f64 {
        debug_assert!(high >= low);
        low + (high - low) * self.next_f64()
    }

    /// Uniform integer in the inclusive range `[low, high]`.
    pub fn range_u64(&mut self, low: u64, high: u64) -> u64 {
        if high <= low {
            return low;
        }
        let span = (high - low) as u128 + 1;
        low + (self.next_u64() as u128 % span) as u64
    }

    /// Uniform integer in the inclusive range `[low, high]`.
    pub fn range_i32(&mut self, low: i32, high: i32) -> i32 {
        debug_assert!(high >= low);
        let span = (high as i64 - low as i64) as u64 + 1;
        (low as i64 + (self.next_u64() % span) as i64) as i32
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Milliseconds since the beginning of the burst.
    pub at_ms: u64,
    /// Desired absolute pointer position in virtual-screen pixels.
    pub point: Point,
}

#[derive(Debug, Clone)]
pub struct BurstPlan {
    pub start: Point,
    pub peak: Point,
    pub peak_distance: f64,
    /// Absolute positions at strictly increasing times. No two consecutive points are equal.
    pub frames: Vec<Frame>,
    /// Number of frames belonging to the outbound leg.
    pub outbound_moves: usize,
    pub outbound_ms: u64,
    pub return_ms: Option<u64>,
    pub total_ms: u64,
}

impl BurstPlan {
    pub fn returns_to_origin(&self) -> bool {
        self.return_ms.is_some()
    }

    pub fn last_point(&self) -> Option<Point> {
        self.frames.last().map(|frame| frame.point)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    WindowTooSmall { width: i32, height: i32 },
    CursorOutsideWindow { start: Point },
    NoRoom { start: Point },
    RelocationUnavailable { from: Point, to: Point },
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::WindowTooSmall { width, height } => {
                write!(
                    f,
                    "окно слишком мало для безопасного движения ({width}x{height})"
                )
            }
            PathError::CursorOutsideWindow { start } => write!(
                f,
                "курсор ({}, {}) вне окна Termidesk — серия пропущена",
                start.x, start.y
            ),
            PathError::NoRoom { start } => write!(
                f,
                "в окне нет места для движения из точки ({}, {})",
                start.x, start.y
            ),
            PathError::RelocationUnavailable { from, to } => write!(
                f,
                "не удалось рассчитать перемещение из ({}, {}) в ({}, {})",
                from.x, from.y, to.x, to.y
            ),
        }
    }
}

fn smootherstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn cubic_bezier(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    s: f64,
) -> (f64, f64) {
    let u = 1.0 - s;
    let a = u * u * u;
    let b = 3.0 * u * u * s;
    let c = 3.0 * u * s * s;
    let d = s * s * s;
    (
        a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
        a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
    )
}

fn clamp_f64_point(point: (f64, f64), bounds: &Rect) -> (f64, f64) {
    let max_x = (bounds.right - 1) as f64;
    let max_y = (bounds.bottom - 1) as f64;
    (
        point.0.clamp(bounds.left as f64, max_x),
        point.1.clamp(bounds.top as f64, max_y),
    )
}

/// Pick a target in the inner rectangle. Returns `None` only if the safe area is effectively a
/// single point or every sample coincides with the start.
fn choose_target(
    rng: &mut Rng,
    start: Point,
    safe: &Rect,
    min_d: f64,
    max_d: f64,
) -> Option<Point> {
    if safe.is_empty() {
        return None;
    }
    let mut feasible_count: u64 = 0;
    let mut chosen: Option<Point> = None;
    let mut best_fallback: Option<(f64, Point)> = None;

    // Sample directions and radii directly. This keeps the configured distance range achievable
    // even on a 4K/8K desktop where a tiny-movement configuration would almost never be hit by
    // uniform rectangle sampling.
    for _ in 0..512 {
        let angle = rng.range_f64(0.0, std::f64::consts::TAU);
        let radius = rng.range_f64(min_d, max_d);
        let raw = Point::new(
            (start.x as f64 + angle.cos() * radius).round() as i32,
            (start.y as f64 + angle.sin() * radius).round() as i32,
        );
        let Some(candidate) = safe.clamp_point(raw) else {
            continue;
        };
        let distance = start.distance(candidate);
        if candidate == raw && distance >= min_d && distance <= max_d {
            feasible_count += 1;
            if rng.range_u64(0, feasible_count - 1) == 0 {
                chosen = Some(candidate);
            }
        }
    }
    if chosen.is_some() {
        return chosen;
    }

    // The pointer is near an edge or the window is too small for the requested distance. Sample
    // uniformly over the safe rectangle and use the candidate closest to the configured interval.
    for _ in 0..1024 {
        let x = rng.range_i32(safe.left, safe.right - 1);
        let y = rng.range_i32(safe.top, safe.bottom - 1);
        let candidate = Point::new(x, y);
        let distance = start.distance(candidate);
        if distance < 1.0 {
            continue;
        }
        let deviation = if distance < min_d {
            min_d - distance
        } else if distance > max_d {
            distance - max_d
        } else {
            0.0
        };
        if deviation < best_fallback.map_or(f64::INFINITY, |(best_dev, _)| best_dev) {
            best_fallback = Some((deviation, candidate));
        }
    }
    match best_fallback {
        Some((_, point)) if start.distance(point) >= 3.0 => Some(point),
        _ => None,
    }
}

/// True when the pointer is far enough from every edge of the fullscreen viewer window. Points
/// outside the window are never safe. `margin_pixels` is the same safety inset used by paths.
pub fn is_safely_inside(window: &Rect, point: Point, margin_pixels: i32) -> bool {
    window.inset(margin_pixels).contains(point)
}

fn random_point_in_rect(rng: &mut Rng, rect: &Rect) -> Option<Point> {
    if rect.is_empty() {
        return None;
    }
    Some(Point::new(
        rng.range_i32(rect.left, rect.right - 1),
        rng.range_i32(rect.top, rect.bottom - 1),
    ))
}

/// Pick a safe interior parking point for a pointer that is outside the active viewer window or
/// inside its edge guard zone. For an inside-but-near-edge start, this uses a short inward move
/// (same distance range as a normal burst); for a pointer in another window/monitor it targets the
/// nearest safe entry point moved some way toward the window center.
pub fn choose_parking_point(
    rng: &mut Rng,
    from: Point,
    window: Rect,
    cfg: &Config,
) -> Option<Point> {
    if window.is_empty() || window.width() < 64 || window.height() < 64 {
        return None;
    }
    let safe = window.inset(cfg.margin_pixels);
    if safe.width() < 4 || safe.height() < 4 {
        return None;
    }

    if window.contains(from) {
        if let Some(target) = choose_target(
            rng,
            from,
            &safe,
            cfg.min_distance_pixels as f64,
            cfg.max_distance_pixels as f64,
        ) {
            return Some(target);
        }
        // Extreme config fallback: use any interior point different from the start.
        for _ in 0..16 {
            if let Some(candidate) = random_point_in_rect(rng, &safe) {
                if candidate != from {
                    return Some(candidate);
                }
            }
        }
        return None;
    }

    // The pointer is in another Termidesk window or on another monitor. Enter through the nearest
    // side of the active window, then move partway toward its center so the pointer is clearly
    // away from the edge and the remote viewer is guaranteed to get an in-window event.
    let entry = safe.clamp_point(from)?;
    let center = Point::new(safe.left + safe.width() / 2, safe.top + safe.height() / 2);
    let fraction = rng.range_f64(0.18, 0.38);
    let x = (entry.x as f64 + (center.x - entry.x) as f64 * fraction).round() as i32;
    let y = (entry.y as f64 + (center.y - entry.y) as f64 * fraction).round() as i32;
    let candidate = Point::new(
        x.clamp(safe.left, safe.right - 1),
        y.clamp(safe.top, safe.bottom - 1),
    );
    if candidate == from {
        None
    } else {
        Some(candidate)
    }
}

/// One-way desired waypoints from the current pointer location to a parking point inside the active
/// window. The engine follows them with relative `SendInput` and cursor-position feedback, which
/// also lets it cross monitor boundaries when absolute injection is ignored by the foreground
/// viewer. The final desired point is exactly `to`.
#[derive(Debug, Clone)]
pub struct RelocationPlan {
    pub from: Point,
    pub to: Point,
    pub frames: Vec<Frame>,
    pub total_ms: u64,
}

impl RelocationPlan {
    pub fn last_point(&self) -> Option<Point> {
        self.frames.last().map(|frame| frame.point)
    }
}

pub fn generate_relocation(
    rng: &mut Rng,
    from: Point,
    to: Point,
    virtual_screen: Rect,
    step_ms: u64,
) -> Result<RelocationPlan, PathError> {
    let bounds = virtual_screen.inset(1);
    // The pointer may legitimately sit on the outermost virtual-desktop pixel (for example x=0
    // of the left monitor). `bounds` is inset only for curve control/sample clamping; the start
    // point must be validated against the full virtual desktop, not against the inset rectangle.
    if virtual_screen.is_empty()
        || bounds.is_empty()
        || !virtual_screen.contains(from)
        || !bounds.contains(to)
    {
        return Err(PathError::RelocationUnavailable { from, to });
    }
    let distance = from.distance(to);
    if distance < 3.0 {
        return Err(PathError::RelocationUnavailable { from, to });
    }

    let base_ms = (320.0 + distance * 0.12).min(900.0);
    let duration_ms = base_ms * rng.range_f64(0.90, 1.10);
    let step_ms = step_ms.max(5);
    let steps = (((duration_ms / step_ms as f64).round() as u64).max(4)) as usize;

    let (vx, vy) = ((to.x - from.x) as f64, (to.y - from.y) as f64);
    let (nx, ny) = (-vy / distance, vx / distance);
    let sign = if rng.next_u64() & 1 == 0 { 1.0 } else { -1.0 };
    let bend = (distance * rng.range_f64(0.035, 0.09)).min(160.0) * sign;
    let p0 = (from.x as f64, from.y as f64);
    let p3 = (to.x as f64, to.y as f64);
    let c1 = clamp_f64_point(
        (p0.0 + vx * 0.30 + nx * bend, p0.1 + vy * 0.30 + ny * bend),
        &bounds,
    );
    let c2 = clamp_f64_point(
        (
            p0.0 + vx * 0.68 + nx * bend * 0.65,
            p0.1 + vy * 0.68 + ny * bend * 0.65,
        ),
        &bounds,
    );

    let mut frames = Vec::with_capacity(steps);
    let mut last = from;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let s = smootherstep(t);
        let (x, y) = cubic_bezier(p0, c1, c2, p3, s);
        let rounded = Point::new(x.round() as i32, y.round() as i32);
        let point = if i == steps {
            to
        } else {
            bounds.clamp_point(rounded).unwrap_or(to)
        };
        if point != last {
            frames.push(Frame {
                at_ms: i as u64 * step_ms,
                point,
            });
            last = point;
        }
    }
    if last != to || frames.is_empty() {
        return Err(PathError::RelocationUnavailable { from, to });
    }
    let total_ms = frames.last().map(|frame| frame.at_ms).unwrap_or(0);
    Ok(RelocationPlan {
        from,
        to,
        frames,
        total_ms,
    })
}

/// Generate a complete movement burst.
pub fn generate_burst(
    rng: &mut Rng,
    start: Point,
    window: Rect,
    cfg: &Config,
) -> Result<BurstPlan, PathError> {
    if window.is_empty() || window.width() < 64 || window.height() < 64 {
        return Err(PathError::WindowTooSmall {
            width: window.width(),
            height: window.height(),
        });
    }
    if !window.contains(start) {
        return Err(PathError::CursorOutsideWindow { start });
    }

    let safe = window.inset(cfg.margin_pixels);
    if safe.width() < 4 || safe.height() < 4 {
        return Err(PathError::WindowTooSmall {
            width: window.width(),
            height: window.height(),
        });
    }

    let target = choose_target(
        rng,
        start,
        &safe,
        cfg.min_distance_pixels as f64,
        cfg.max_distance_pixels as f64,
    )
    .ok_or(PathError::NoRoom { start })?;

    let distance = start.distance(target);
    let (vx, vy) = ((target.x - start.x) as f64, (target.y - start.y) as f64);
    let (nx, ny) = (-vy / distance, vx / distance);

    // For a start point inside the safe area, constraining both Bezier control points to that
    // convex rectangle keeps the whole curve inside it. If the pointer happens to be in the edge
    // margin, the curve still stays inside the window because start, controls and target do.
    let control_bounds = safe;
    let bend_sign = if rng.next_u64() & 1 == 0 { 1.0 } else { -1.0 };
    let bend = distance * rng.range_f64(0.06, 0.20) * bend_sign;
    let c1 = clamp_f64_point(
        (
            start.x as f64 + vx * 0.30 + nx * bend,
            start.y as f64 + vy * 0.30 + ny * bend,
        ),
        &control_bounds,
    );
    let c2 = clamp_f64_point(
        (
            start.x as f64 + vx * 0.68 + nx * bend * 0.72,
            start.y as f64 + vy * 0.68 + ny * bend * 0.72,
        ),
        &control_bounds,
    );

    let duration_ms = rng.range_u64(cfg.move_duration_min_ms, cfg.move_duration_max_ms);
    let step_ms = cfg.step_interval_ms;
    let steps = (((duration_ms + step_ms / 2) / step_ms).max(4)) as usize;
    let outbound_ms = steps as u64 * step_ms;
    let phase1 = rng.range_f64(0.0, std::f64::consts::TAU);
    let phase2 = rng.range_f64(0.0, std::f64::consts::TAU);
    let tremor_amp = rng.range_f64(0.30, 0.85);

    let p0 = (start.x as f64, start.y as f64);
    let p3 = (target.x as f64, target.y as f64);
    let mut raw_outbound: Vec<Point> = Vec::with_capacity(steps);
    let rounding_bounds = if safe.contains(start) {
        safe
    } else {
        window.inset(1)
    };
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let s = smootherstep(t);
        let (mut x, mut y) = cubic_bezier(p0, c1, c2, p3, s);
        let envelope = (std::f64::consts::PI * t).sin();
        let tremor = envelope
            * (tremor_amp * (std::f64::consts::TAU * 1.10 * t + phase1).sin()
                + tremor_amp * 0.45 * (std::f64::consts::TAU * 2.30 * t + phase2).sin());
        x += nx * tremor;
        y += ny * tremor;
        let rounded = Point::new(x.round() as i32, y.round() as i32);
        let bounded = rounding_bounds.clamp_point(rounded).unwrap_or(target);
        raw_outbound.push(if i == steps { target } else { bounded });
    }
    raw_outbound[steps - 1] = target;

    let mut frames: Vec<Frame> = Vec::with_capacity(steps * 2);
    let mut last = start;
    for (index, point) in raw_outbound.iter().enumerate() {
        if *point != last {
            frames.push(Frame {
                at_ms: (index as u64 + 1) * step_ms,
                point: *point,
            });
            last = *point;
        }
    }
    let outbound_moves = frames.len();
    if outbound_moves == 0 || frames.last().map(|f| f.point) != Some(target) {
        return Err(PathError::NoRoom { start });
    }

    let (return_ms, total_ms) = if cfg.return_to_origin {
        let return_duration = ((outbound_ms as f64) * rng.range_f64(0.92, 1.12)).round() as u64;
        let return_duration = return_duration.max(steps as u64).max(1);
        let pause = cfg.turnaround_pause_ms;
        let return_start = outbound_ms + pause;
        for k in 1..=steps {
            // Return after Q_steps: Q_(steps-1), ..., Q_1, Q_0 (start).
            let point = if k == steps {
                start
            } else {
                raw_outbound[steps - 1 - k]
            };
            if point != last {
                let at_ms = return_start + (return_duration * k as u64) / steps as u64;
                frames.push(Frame { at_ms, point });
                last = point;
            }
        }
        debug_assert_eq!(last, start);
        // If the first outbound sample already rounded to `start` (or a trailing duplicate was
        // skipped), the last emitted frame can be earlier than the nominal return end. Report the
        // real frame timeline so `total_ms` always equals the final frame's timestamp.
        let actual_last_ms = frames.last().map(|f| f.at_ms).unwrap_or(outbound_ms);
        debug_assert!(actual_last_ms >= return_start);
        (Some(actual_last_ms - return_start), actual_last_ms)
    } else {
        // The final one or two samples can round to the same point and be skipped; report the
        // timestamp of the last frame actually emitted.
        (None, frames.last().map(|frame| frame.at_ms).unwrap_or(0))
    };

    Ok(BurstPlan {
        start,
        peak: target,
        peak_distance: distance,
        frames,
        outbound_moves,
        outbound_ms,
        return_ms,
        total_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_window() -> Rect {
        Rect::new(0, 0, 1920, 1080)
    }

    fn center() -> Point {
        Point::new(960, 540)
    }

    fn run(seed: u64, cfg: &Config, start: Point, window: Rect) -> BurstPlan {
        let mut rng = Rng::new(seed);
        generate_burst(&mut rng, start, window, cfg).expect("plan")
    }

    #[test]
    fn burst_is_deterministic_for_same_seed() {
        let cfg = Config::default();
        let a = run(42, &cfg, center(), default_window());
        let b = run(42, &cfg, center(), default_window());
        assert_eq!(a.frames.len(), b.frames.len());
        assert_eq!(a.peak, b.peak);
        for (fa, fb) in a.frames.iter().zip(b.frames.iter()) {
            assert_eq!(fa.at_ms, fb.at_ms);
            assert_eq!(fa.point, fb.point);
        }
    }

    #[test]
    fn frames_are_inside_window_with_increasing_times() {
        let cfg = Config::default();
        let window = default_window();
        for seed in 0..64 {
            let plan = run(seed, &cfg, center(), window);
            let mut prev_time = 0;
            let mut prev_point = plan.start;
            for frame in &plan.frames {
                assert!(
                    window.contains(frame.point),
                    "seed {seed}: {:?}",
                    frame.point
                );
                assert!(frame.at_ms > prev_time);
                assert_ne!(frame.point, prev_point, "duplicate frame for seed {seed}");
                prev_time = frame.at_ms;
                prev_point = frame.point;
            }
        }
    }

    #[test]
    fn return_leg_is_exact_reverse_and_ends_at_start() {
        let cfg = Config::default();
        let window = default_window();
        for seed in 0..64 {
            let plan = run(seed, &cfg, center(), window);
            assert!(plan.outbound_moves > 0);
            assert_eq!(plan.frames.last().unwrap().point, plan.start);
            assert_eq!(plan.total_ms, plan.frames.last().unwrap().at_ms);

            let outbound = &plan.frames[..plan.outbound_moves];
            let returning = &plan.frames[plan.outbound_moves..];
            assert_eq!(returning.len(), outbound.len());

            let mut prev = plan.start;
            let mut out_deltas = Vec::new();
            for frame in outbound {
                out_deltas.push((frame.point.x - prev.x, frame.point.y - prev.y));
                prev = frame.point;
            }
            assert_eq!(prev, plan.peak);
            let mut ret_deltas = Vec::new();
            for frame in returning {
                ret_deltas.push((frame.point.x - prev.x, frame.point.y - prev.y));
                prev = frame.point;
            }
            assert_eq!(prev, plan.start);
            out_deltas.reverse();
            for (out, ret) in out_deltas.iter().zip(ret_deltas.iter()) {
                assert_eq!((-out.0, -out.1), *ret, "asymmetry for seed {seed}");
            }
        }
    }

    #[test]
    fn peak_distance_respects_configured_range() {
        let cfg = Config::default();
        for seed in 0..64 {
            let plan = run(seed, &cfg, center(), default_window());
            assert!(plan.peak_distance >= cfg.min_distance_pixels as f64 - 1e-9);
            assert!(plan.peak_distance <= cfg.max_distance_pixels as f64 + 1e-9);
        }
    }

    #[test]
    fn center_start_path_stays_inside_safe_area() {
        let cfg = Config::default();
        let window = default_window();
        let safe = window.inset(cfg.margin_pixels);
        for seed in 0..64 {
            let plan = run(seed, &cfg, center(), window);
            assert!(
                plan.frames.iter().all(|f| safe.contains(f.point)),
                "seed {seed}"
            );
        }
    }

    #[test]
    fn no_return_mode_stops_at_peak() {
        let mut cfg = Config::default();
        cfg.return_to_origin = false;
        let plan = run(7, &cfg, center(), default_window());
        assert_eq!(plan.last_point(), Some(plan.peak));
        assert_eq!(plan.return_ms, None);
        assert_eq!(plan.frames.len(), plan.outbound_moves);
        assert_eq!(plan.total_ms, plan.frames.last().unwrap().at_ms);
        assert!(plan.total_ms <= plan.outbound_ms);
    }

    #[test]
    fn pause_increases_total_time_without_adding_zero_moves() {
        let mut cfg = Config::default();
        cfg.turnaround_pause_ms = 500;
        let plan = run(11, &cfg, center(), default_window());
        assert_eq!(
            plan.total_ms,
            plan.outbound_ms + 500 + plan.return_ms.unwrap()
        );
        assert!(plan.frames.windows(2).all(|w| w[0].point != w[1].point));
    }

    #[test]
    fn all_corner_starts_stay_inside_window() {
        let cfg = Config::default();
        let window = default_window();
        for start in [
            Point::new(0, 0),
            Point::new(1919, 0),
            Point::new(0, 1079),
            Point::new(1919, 1079),
            Point::new(10, 540),
        ] {
            for seed in 0..16 {
                let plan = run(seed, &cfg, start, window);
                assert!(
                    plan.frames.iter().all(|f| window.contains(f.point)),
                    "start {start:?} seed {seed}"
                );
                assert_eq!(plan.last_point(), Some(start));
            }
        }
    }

    #[test]
    fn start_outside_window_is_rejected() {
        let mut rng = Rng::new(1);
        let err = generate_burst(
            &mut rng,
            Point::new(-10, 10),
            default_window(),
            &Config::default(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            PathError::CursorOutsideWindow {
                start: Point::new(-10, 10)
            }
        );
    }

    #[test]
    fn tiny_window_or_huge_margin_is_rejected() {
        let mut rng = Rng::new(1);
        let cfg = Config::default();
        let tiny = Rect::new(0, 0, 40, 40);
        assert!(matches!(
            generate_burst(&mut rng, Point::new(10, 10), tiny, &cfg),
            Err(PathError::WindowTooSmall { .. })
        ));
        let small = Rect::new(0, 0, 80, 80);
        assert!(matches!(
            generate_burst(&mut rng, Point::new(40, 40), small, &cfg),
            Err(PathError::WindowTooSmall { .. })
        ));
    }

    #[test]
    fn small_window_uses_fallback_target_nearby() {
        let mut cfg = Config::default();
        cfg.min_distance_pixels = 800;
        cfg.max_distance_pixels = 900;
        cfg.margin_pixels = 16;
        let window = Rect::new(100, 100, 700, 500);
        let plan = run(5, &cfg, Point::new(400, 300), window);
        assert!(plan.peak_distance > 3.0);
        assert!(plan.frames.iter().all(|f| window.contains(f.point)));
    }

    #[test]
    fn narrow_short_distance_range_is_achievable_on_a_large_desktop() {
        let mut cfg = Config::default();
        cfg.min_distance_pixels = 10;
        cfg.max_distance_pixels = 30;
        for seed in 0..32 {
            let plan = run(seed, &cfg, center(), default_window());
            assert!(
                (10.0..=30.0).contains(&plan.peak_distance),
                "seed {seed}: {}",
                plan.peak_distance
            );
        }
    }

    #[test]
    fn rng_range_is_inclusive() {
        let mut rng = Rng::new(99);
        let mut seen = [false; 4];
        for _ in 0..1000 {
            let v = rng.range_i32(10, 13);
            assert!((10..=13).contains(&v));
            seen[(v - 10) as usize] = true;
        }
        assert_eq!(seen, [true; 4]);
    }

    #[test]
    fn edge_and_outside_points_are_not_safe_inside() {
        let window = Rect::new(0, 0, 3840, 2160);
        assert!(is_safely_inside(&window, Point::new(48, 48), 48));
        assert!(!is_safely_inside(&window, Point::new(47, 48), 48));
        assert!(!is_safely_inside(&window, Point::new(0, 630), 48));
        assert!(!is_safely_inside(&window, Point::new(3839, 1000), 48));
        assert!(!is_safely_inside(&window, Point::new(7001, 1092), 48));
    }

    #[test]
    fn parking_from_inside_edge_stays_safe_and_within_normal_distance() {
        let cfg = Config::default();
        let window = Rect::new(0, 0, 3840, 2160);
        let safe = window.inset(cfg.margin_pixels);
        let edge_points = [
            Point::new(0, 630),
            Point::new(0, 0),
            Point::new(3839, 0),
            Point::new(0, 2159),
            Point::new(3839, 2159),
            Point::new(1900, 2159),
            Point::new(3830, 1000),
        ];
        for from in edge_points {
            for seed in 0..16 {
                let mut rng = Rng::new(seed);
                let to = choose_parking_point(&mut rng, from, window, &cfg).expect("parking");
                assert!(safe.contains(to), "from {from:?} seed {seed}: {to:?}");
                let distance = from.distance(to);
                assert!(distance >= cfg.min_distance_pixels as f64);
                assert!(distance <= cfg.max_distance_pixels as f64);
            }
        }
    }

    #[test]
    fn parking_from_another_monitor_targets_active_window_safe_area() {
        let cfg = Config::default();
        let active = Rect::new(0, 0, 3840, 2160);
        let active_safe = active.inset(cfg.margin_pixels);
        let other_locations = [
            Point::new(7001, 1092), // other Termidesk window on the second monitor
            Point::new(5000, 1000),
            Point::new(-500, 500), // third monitor to the left
            Point::new(9000, 500), // third monitor to the right
        ];
        for from in other_locations {
            for seed in 0..16 {
                let mut rng = Rng::new(seed);
                let to = choose_parking_point(&mut rng, from, active, &cfg).expect("parking");
                assert!(
                    active_safe.contains(to),
                    "from {from:?} seed {seed}: {to:?}"
                );
                assert_ne!(to, from);
            }
        }
    }

    #[test]
    fn relocation_across_two_monitors_stays_on_virtual_desktop_and_ends_at_target() {
        let virtual_screen = Rect::new(0, 0, 7680, 2160);
        let from = Point::new(7001, 1092);
        let to = Point::new(1830, 1080);
        for seed in 0..32 {
            let mut rng = Rng::new(seed);
            let plan = generate_relocation(&mut rng, from, to, virtual_screen, 15).expect("plan");
            assert!(!plan.frames.is_empty());
            assert_eq!(plan.last_point(), Some(to));
            assert_eq!(plan.total_ms, plan.frames.last().unwrap().at_ms);
            let mut prev_time = 0;
            let mut prev_point = from;
            for frame in &plan.frames {
                assert!(
                    virtual_screen.contains(frame.point),
                    "seed {seed}: {frame:?}"
                );
                assert!(frame.at_ms > prev_time);
                assert_ne!(frame.point, prev_point);
                prev_time = frame.at_ms;
                prev_point = frame.point;
            }
            assert!(plan.total_ms >= 300);
        }
    }

    #[test]
    fn relocation_to_same_point_is_rejected() {
        let mut rng = Rng::new(1);
        let screen = Rect::new(0, 0, 7680, 2160);
        let point = Point::new(1000, 1000);
        assert!(matches!(
            generate_relocation(&mut rng, point, point, screen, 15),
            Err(PathError::RelocationUnavailable { .. })
        ));
    }

    #[test]
    fn relocation_from_virtual_desktop_boundary_is_allowed() {
        let screen = Rect::new(0, 0, 7680, 2160);
        let to = Point::new(4516, 1255);
        for from in [
            Point::new(0, 1343),
            Point::new(0, 0),
            Point::new(7679, 0),
            Point::new(0, 2159),
            Point::new(7679, 2159),
        ] {
            let mut rng = Rng::new(7);
            let plan = generate_relocation(&mut rng, from, to, screen, 15)
                .unwrap_or_else(|error| panic!("from {from:?}: {error}"));
            assert_eq!(plan.last_point(), Some(to));
            assert!(plan.frames.iter().all(|frame| screen.contains(frame.point)));
        }
    }
}
