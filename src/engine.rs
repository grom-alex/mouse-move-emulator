//! Main control loop: optional idle gating, target guarding and framed pointer movement.

use crate::activity;
use crate::config::{Config, LogLevel, MovementMode};
use crate::geometry::Point;
use crate::idle;
use crate::input;
use crate::logging::Logger;
use crate::path::{self, BurstPlan, RelocationPlan, Rng};
use crate::window::{self, TargetState, WindowInfo};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const GUARD_SLEEP_SLICE: Duration = Duration::from_millis(25);
const ACTIVITY_SLEEP_SLICE: Duration = Duration::from_millis(25);
const INPUT_SETTLE_SLICE: Duration = Duration::from_millis(30);
const HOMING_STEP_DELAY: Duration = Duration::from_millis(8);
const HOMING_MAX_STEP: i32 = 300;
const HOMING_TOLERANCE: f64 = 2.0;
const HOMING_MAX_ATTEMPTS: usize = 80;
const CURSOR_MOVE_TOLERANCE: f64 = 3.0;

#[derive(Debug, Clone, Copy, Default)]
pub struct RunOptions {
    /// Perform one idle action immediately (ignoring the idle threshold) and exit.
    pub once: bool,
    /// Compute and log everything but never call SendInput.
    pub dry_run: bool,
    /// Stop normally after this much monotonic time. `None` = run until stopped.
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Stopped,
    DurationReached,
    OnceDone,
    OnceFailed,
}

#[derive(Debug, Clone)]
pub struct RunSummary {
    pub bursts: u32,
    pub reason: StopReason,
    pub dry_run: bool,
}

impl RunSummary {
    pub fn success(&self) -> bool {
        !matches!(self.reason, StopReason::OnceFailed)
    }
}

/// A pointer position saved before programmatic idle movement, plus the markers that let us
/// distinguish real user activity from our own injected events.
#[derive(Debug, Clone)]
struct PendingRestore {
    origin: Point,
    parked: Point,
    baseline_generation: u64,
    baseline_tick: Option<u32>,
}

#[derive(Debug, Clone)]
struct IdleActionResult {
    origin: Point,
    final_point: Point,
}

pub fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn activity_signaled(
    baseline_generation: u64,
    current_generation: u64,
    baseline_tick: Option<u32>,
    current_tick: Option<u32>,
    parked: Point,
    current_point: Option<Point>,
) -> bool {
    if current_generation != baseline_generation {
        return true;
    }
    if let (Some(before), Some(now)) = (baseline_tick, current_tick) {
        if before != now {
            return true;
        }
    }
    current_point.is_some_and(|point| point.distance(parked) > CURSOR_MOVE_TOLERANCE)
}

impl PendingRestore {
    fn activity_detected(&self) -> bool {
        activity_signaled(
            self.baseline_generation,
            activity::generation(),
            self.baseline_tick,
            idle::last_input_tick(),
            self.parked,
            input::cursor_position(),
        )
    }
}

/// Run the emulator loop. `stop` is checked frequently so the background binary can react to its
/// named stop event even in the middle of a burst. No clicks or keyboard events are ever sent.
pub fn run(
    cfg: &Config,
    logger: &mut Logger,
    opts: RunOptions,
    stop: &dyn Fn() -> bool,
) -> RunSummary {
    let threshold_ms = cfg.idle_threshold_seconds.saturating_mul(1000);
    let started = Instant::now();
    let mut rng = Rng::from_entropy();
    let mut last_injection_ms: Option<u64> = None;
    let mut pending_restore: Option<PendingRestore> = None;
    let mut bursts: u32 = 0;
    let mut wait_reason_logged: Option<&'static str> = None;
    let mut active_hwnd_logged: Option<isize> = None;

    // The low-level hooks only classify physical input; the polling fallback below still works
    // if they cannot be installed (for example under a restrictive security policy).
    let monitor_ready = if !opts.once && !opts.dry_run {
        activity::start_monitor()
    } else {
        false
    };

    logger.info(format!(
        "Параметры: процессы [{}]; полноэкранное окно обязательно: {}; порог простоя: {} с; дистанция: {}-{} px; режим ввода: {}; возврат: {}; dry-run: {}.",
        cfg.process_names.join(", "),
        yes_no(cfg.require_fullscreen),
        cfg.idle_threshold_seconds,
        cfg.min_distance_pixels,
        cfg.max_distance_pixels,
        cfg.movement_mode,
        yes_no(cfg.return_to_origin),
        yes_no(opts.dry_run)
    ));
    if !opts.once && !opts.dry_run {
        logger.debug(format!(
            "Монитор физической активности: {}.",
            if monitor_ready {
                "низкоуровневые хуки установлены"
            } else {
                "недоступен, используется резервное определение по курсору и GetLastInputInfo"
            }
        ));
    }

    loop {
        if stop() {
            logger.info("Получена команда остановки.");
            return RunSummary {
                bursts,
                reason: StopReason::Stopped,
                dry_run: opts.dry_run,
            };
        }
        if let Some(limit) = opts.duration {
            if started.elapsed() >= limit {
                logger.info(format!(
                    "Истекло заданное время работы ({} с) — остановка.",
                    limit.as_secs()
                ));
                return RunSummary {
                    bursts,
                    reason: StopReason::DurationReached,
                    dry_run: opts.dry_run,
                };
            }
        }

        // First deal with return-of-pointer on real user activity. This check is independent of
        // the current foreground window: the user may already be switching windows or typing.
        if let Some(pending) = pending_restore.as_ref() {
            if pending.activity_detected() {
                let pending = pending_restore.take().expect("checked above");
                match restore_pointer_to_origin(pending.origin, stop) {
                    Ok(true) => logger.info(format!(
                        "Возобновилась активность — курсор возвращён в исходную точку ({}, {}).",
                        pending.origin.x, pending.origin.y
                    )),
                    Ok(false) => logger.info(format!(
                        "Возобновилась активность — курсор уже в исходной точке ({}, {}).",
                        pending.origin.x, pending.origin.y
                    )),
                    Err(error) => logger.warn(format!(
                        "Возобновилась активность, но вернуть курсор в ({}, {}) не удалось: {error}",
                        pending.origin.x, pending.origin.y
                    )),
                }
                // The restore itself is synthetic input; do not let it immediately count as yet
                // another idle period for the next threshold.
                last_injection_ms = Some(elapsed_ms(started));
            }
        }

        let state = window::find_target(cfg);
        match state {
            TargetState::Active(target) => {
                wait_reason_logged = None;
                if active_hwnd_logged != Some(target.hwnd) {
                    logger.info(format!(
                        "Цель активна: {} ({}x{} @ {},{}).",
                        target.summary(),
                        target.rect.width(),
                        target.rect.height(),
                        target.rect.left,
                        target.rect.top
                    ));
                    if logger.enabled(LogLevel::Debug) {
                        let monitor = target
                            .monitor_rect
                            .map(|m| format!("{}x{} @ {},{}", m.width(), m.height(), m.left, m.top))
                            .unwrap_or_else(|| "не определён".to_string());
                        logger.debug(format!(
                            "Окно: hwnd=0x{:X}, pid={}, монитор: {}, полноэкранное: {}.",
                            target.hwnd as usize,
                            target.pid,
                            monitor,
                            yes_no(target.fullscreen)
                        ));
                    }
                    active_hwnd_logged = Some(target.hwnd);
                }

                let idle_query = idle::local_idle_ms();
                let local_idle_ms = idle_query.unwrap_or(0);
                let now_ms = elapsed_ms(started);
                let due = opts.once
                    || idle::should_inject(local_idle_ms, now_ms, last_injection_ms, threshold_ms);

                if due {
                    if opts.once {
                        logger.info(format!(
                            "Одиночный запуск{}…",
                            if opts.dry_run { " (dry-run)" } else { "" }
                        ));
                    } else {
                        logger.info(format!(
                            "Локальный простой {:.1} с (порог {} с) — серия №{}.",
                            local_idle_ms as f64 / 1000.0,
                            cfg.idle_threshold_seconds,
                            bursts + 1
                        ));
                    }

                    let generation_before = activity::generation();
                    let result =
                        perform_idle_action(&target, cfg, &mut rng, opts.dry_run, logger, stop);
                    // Record the attempt even if an action failed or was interrupted: this prevents
                    // a tight retry loop and matches the remote timer having already received input.
                    last_injection_ms = Some(elapsed_ms(started));
                    match result {
                        Ok(action) => {
                            bursts = bursts.saturating_add(1);
                            if opts.once {
                                if !opts.dry_run && action.final_point.distance(action.origin) > 0.5
                                {
                                    match restore_pointer_to_origin(action.origin, stop) {
                                        Ok(true) => logger.info(format!(
                                            "Одиночный запуск: курсор возвращён в исходную точку ({}, {}).",
                                            action.origin.x, action.origin.y
                                        )),
                                        Ok(false) => {}
                                        Err(error) => logger.warn(format!(
                                            "Одиночный запуск: вернуть курсор в ({}, {}) не удалось: {error}",
                                            action.origin.x, action.origin.y
                                        )),
                                    }
                                }
                                return RunSummary {
                                    bursts,
                                    reason: StopReason::OnceDone,
                                    dry_run: opts.dry_run,
                                };
                            }

                            if !opts.dry_run {
                                // Give the OS a moment to account for the final synthetic event
                                // before sampling the fallback input tick. Any real input during
                                // this slice changed the activity generation captured above.
                                std::thread::sleep(INPUT_SETTLE_SLICE);
                                let baseline_tick = idle::last_input_tick();
                                if let Some(pending) = pending_restore.as_mut() {
                                    // Keep the earliest pre-idle origin, but remember where we are
                                    // parked now and refresh the only-our-input baseline.
                                    pending.parked = action.final_point;
                                    pending.baseline_generation = generation_before;
                                    pending.baseline_tick = baseline_tick;
                                } else if action.final_point.distance(action.origin) > 0.5 {
                                    pending_restore = Some(PendingRestore {
                                        origin: action.origin,
                                        parked: action.final_point,
                                        baseline_generation: generation_before,
                                        baseline_tick,
                                    });
                                    logger.info(format!(
                                        "Курсор оставлен в активном окне ({}, {}); при возобновлении активности вернётся в исходную точку ({}, {}).",
                                        action.final_point.x,
                                        action.final_point.y,
                                        action.origin.x,
                                        action.origin.y
                                    ));
                                }
                            }
                        }
                        Err(error) => {
                            logger.warn(format!("Серия не выполнена: {error}"));
                            if opts.once {
                                return RunSummary {
                                    bursts,
                                    reason: StopReason::OnceFailed,
                                    dry_run: opts.dry_run,
                                };
                            }
                        }
                    }
                } else if logger.enabled(LogLevel::Debug) {
                    if idle_query.is_none() {
                        logger.debug("GetLastInputInfo не вернул время простоя; серия отложена.");
                    } else {
                        logger.debug(format!(
                            "Активное окно есть; локальный простой {:.1} с из порога {} с.",
                            local_idle_ms as f64 / 1000.0,
                            cfg.idle_threshold_seconds
                        ));
                    }
                }
            }
            other => {
                active_hwnd_logged = None;
                let reason = other.wait_reason().unwrap_or("цель не готова");
                if wait_reason_logged != Some(reason) {
                    logger.info(format!("Ожидание: {reason}."));
                    if logger.enabled(LogLevel::Debug) {
                        logger.debug(format!(
                            "На переднем плане: {}",
                            window::describe_foreground()
                        ));
                    }
                    wait_reason_logged = Some(reason);
                }
            }
        }

        sleep_until_next_poll(started, opts.duration, stop, pending_restore.as_ref());
    }
}

/// Sleep until the next state poll. While a pointer origin is pending, wake early as soon as any
/// physical input, cursor change or input-tick change is observed.
fn sleep_until_next_poll(
    started: Instant,
    duration: Option<Duration>,
    stop: &dyn Fn() -> bool,
    pending: Option<&PendingRestore>,
) {
    let wake = Instant::now() + POLL_INTERVAL;
    loop {
        if stop() {
            return;
        }
        let now = Instant::now();
        if now >= wake {
            return;
        }
        if let Some(limit) = duration {
            if started.elapsed() >= limit {
                return;
            }
        }
        if pending.is_some_and(PendingRestore::activity_detected) {
            return;
        }
        let mut remaining = wake.saturating_duration_since(now);
        if let Some(limit) = duration {
            let limit_left = limit.saturating_sub(started.elapsed());
            if limit_left < remaining {
                remaining = limit_left;
            }
        }
        let slice = if pending.is_some() {
            ACTIVITY_SLEEP_SLICE
        } else {
            Duration::from_millis(50)
        };
        std::thread::sleep(remaining.min(slice));
    }
}

/// Wait until `at_ms` on the burst clock while repeatedly checking stop flag and window guard.
fn wait_until_frame(
    burst_started: Instant,
    at_ms: u64,
    target: &WindowInfo,
    cfg: &Config,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let due = Duration::from_millis(at_ms);
    loop {
        if stop() {
            return Err("получена команда остановки".to_string());
        }
        let now = burst_started.elapsed();
        if now >= due {
            break;
        }
        let remaining = due - now;
        std::thread::sleep(remaining.min(GUARD_SLEEP_SLICE));
        window::still_active(target.hwnd, cfg)
            .map_err(|reason| format!("движение прервано: {reason}"))?;
    }
    if stop() {
        return Err("получена команда остановки".to_string());
    }
    window::still_active(target.hwnd, cfg)
        .map_err(|reason| format!("движение прервано: {reason}"))?;
    Ok(())
}

/// Put the pointer back at the saved pre-idle position. Returns false when it is already there.
/// Uses relative `SendInput` steps with cursor feedback: absolute SendInput events proved to be
/// ignored in a fullscreen Termidesk viewer, while relative movement is the working path.
fn restore_pointer_to_origin(origin: Point, stop: &dyn Fn() -> bool) -> Result<bool, String> {
    let current = input::cursor_position()
        .ok_or_else(|| "GetCursorPos не вернул позицию курсора".to_string())?;
    if current.distance(origin) <= HOMING_TOLERANCE {
        return Ok(false);
    }
    move_relative_home(origin, stop, || Ok(()))?;
    Ok(true)
}

/// One proportional step toward `target` with a per-axis cap. The sign is always toward the
/// target; the adaptive gain in `move_relative_home` compensates for pointer acceleration.
fn homing_step(current: Point, target: Point, gain: f64) -> (i32, i32) {
    let dx = (((target.x - current.x) as f64) * gain).round() as i32;
    let dy = (((target.y - current.y) as f64) * gain).round() as i32;
    (
        dx.clamp(-HOMING_MAX_STEP, HOMING_MAX_STEP),
        dy.clamp(-HOMING_MAX_STEP, HOMING_MAX_STEP),
    )
}

/// Move the cursor to `target` using only relative mouse events, reading the actual cursor
/// position after each step. Absolute SendInput was observed not to move the cursor when a
/// fullscreen Termidesk viewer was active, whereas relative events are delivered to the viewer.
/// The step gain adapts to the measured response (pointer acceleration). `guard` is called before
/// every step and may abort the movement (used while a Termidesk target must remain active).
fn move_relative_home<F>(target: Point, stop: &dyn Fn() -> bool, mut guard: F) -> Result<(), String>
where
    F: FnMut() -> Result<(), &'static str>,
{
    let mut current = input::cursor_position()
        .ok_or_else(|| "GetCursorPos не вернул позицию курсора".to_string())?;
    if current.distance(target) <= HOMING_TOLERANCE {
        return Ok(());
    }
    let mut gain = 0.5_f64;
    let mut stalled = 0u32;
    for _ in 0..HOMING_MAX_ATTEMPTS {
        if stop() {
            return Err("получена команда остановки".to_string());
        }
        guard().map_err(|reason| format!("движение прервано: {reason}"))?;
        if current.distance(target) <= HOMING_TOLERANCE {
            return Ok(());
        }
        let (dx, dy) = homing_step(current, target, gain);
        if dx == 0 && dy == 0 {
            break;
        }
        input::send_relative(dx, dy).map_err(|error| error.to_string())?;
        std::thread::sleep(HOMING_STEP_DELAY);
        let Some(after) = input::cursor_position() else {
            break;
        };
        let moved_projection =
            (after.x - current.x) as f64 * dx as f64 + (after.y - current.y) as f64 * dy as f64;
        let raw_sq = (dx as f64) * (dx as f64) + (dy as f64) * (dy as f64);
        if after != current && moved_projection > 0.0 && raw_sq > 0.0 {
            // If a relative event of length |raw| actually moved k*|raw|, choose gain ~ 0.65/k
            // next time so the remaining error shrinks without wild overshoot.
            let ratio = moved_projection / raw_sq;
            gain = (0.65 / ratio).clamp(0.1, 0.8);
            stalled = 0;
        } else {
            stalled = stalled.saturating_add(1);
            if stalled >= 4 {
                break;
            }
        }
        current = after;
    }
    if current.distance(target) <= 8.0 {
        Ok(())
    } else {
        Err(format!(
            "не удалось переместить курсор к ({}, {}), сейчас ({}, {})",
            target.x, target.y, current.x, current.y
        ))
    }
}

fn log_burst_route(plan: &BurstPlan, logger: &mut Logger) {
    logger.info(format!(
        "Маршрут: ({}, {}) → ({}, {}), {:.0} px, кадров {}, {:.2} с{}.",
        plan.start.x,
        plan.start.y,
        plan.peak.x,
        plan.peak.y,
        plan.peak_distance,
        plan.frames.len(),
        plan.total_ms as f64 / 1000.0,
        if plan.returns_to_origin() {
            ", с возвратом"
        } else {
            ""
        }
    ));
}

/// One idle action: ensure the pointer is safely inside the active viewer (relocating it from a
/// boundary, another viewer window or another monitor if necessary), then perform a normal
/// bounded out-and-back burst. In continuous mode a relocation leaves the pointer parked inside
/// the active window; the engine remembers its origin and restores it on real user activity.
fn perform_idle_action(
    target: &WindowInfo,
    cfg: &Config,
    rng: &mut Rng,
    dry_run: bool,
    logger: &mut Logger,
    stop: &dyn Fn() -> bool,
) -> Result<IdleActionResult, String> {
    let origin = input::cursor_position()
        .ok_or_else(|| "GetCursorPos не вернул позицию курсора".to_string())?;
    let needs_relocation = !path::is_safely_inside(&target.rect, origin, cfg.margin_pixels);

    if dry_run {
        let mut planned_start = origin;
        if needs_relocation {
            let parking = path::choose_parking_point(rng, origin, target.rect, cfg)
                .ok_or_else(|| "не удалось выбрать безопасную точку в активном окне".to_string())?;
            logger.info(format!(
                "DRY-RUN: курсор ({}, {}) вне безопасной области активного окна — потребовалось бы перемещение в ({}, {}).",
                origin.x, origin.y, parking.x, parking.y
            ));
            if let Some(screen) = input::virtual_screen_rect() {
                if let Ok(relocation) =
                    path::generate_relocation(rng, origin, parking, screen, cfg.step_interval_ms)
                {
                    logger.info(format!(
                        "DRY-RUN: перемещение в окно: кадров {}, {:.2} с (относительный ввод с обратной связью).",
                        relocation.frames.len(),
                        relocation.total_ms as f64 / 1000.0
                    ));
                }
            }
            planned_start = parking;
        }
        let plan = path::generate_burst(rng, planned_start, target.rect, cfg)
            .map_err(|error| error.to_string())?;
        logger.info(format!(
            "DRY-RUN: маршрут: ({}, {}) → ({}, {}), {:.0} px, кадров {}, {:.2} с{}.",
            plan.start.x,
            plan.start.y,
            plan.peak.x,
            plan.peak.y,
            plan.peak_distance,
            plan.frames.len(),
            plan.total_ms as f64 / 1000.0,
            if plan.returns_to_origin() {
                ", с возвратом"
            } else {
                ""
            }
        ));
        logger.info(format!(
            "DRY-RUN: ввод не отправляется; последняя точка ({}, {}).",
            plan.last_point().map(|p| p.x).unwrap_or(0),
            plan.last_point().map(|p| p.y).unwrap_or(0)
        ));
        return Ok(IdleActionResult {
            origin,
            final_point: origin,
        });
    }

    window::still_active(target.hwnd, cfg)
        .map_err(|reason| format!("движение не начато: {reason}"))?;

    let mut wiggle_start = origin;
    if needs_relocation {
        logger.info(format!(
            "Курсор ({}, {}) вне безопасной области активного окна — перемещаю его внутрь.",
            origin.x, origin.y
        ));
        let parking = path::choose_parking_point(rng, origin, target.rect, cfg)
            .ok_or_else(|| "не удалось выбрать безопасную точку в активном окне".to_string())?;
        let screen = input::virtual_screen_rect().ok_or_else(|| {
            "GetSystemMetrics не вернул размеры виртуального рабочего стола".to_string()
        })?;
        let relocation =
            path::generate_relocation(rng, origin, parking, screen, cfg.step_interval_ms)
                .map_err(|error| error.to_string())?;
        logger.info(format!(
            "Перемещение в активное окно: ({}, {}) → ({}, {}), кадров {}, {:.2} с (относительный ввод с обратной связью).",
            origin.x,
            origin.y,
            parking.x,
            parking.y,
            relocation.frames.len(),
            relocation.total_ms as f64 / 1000.0
        ));
        execute_relocation(&relocation, target, cfg, stop)?;
        let actual = input::cursor_position()
            .ok_or_else(|| "GetCursorPos не вернул позицию курсора".to_string())?;
        if !target.rect.contains(actual) {
            return Err(format!(
                "после перемещения курсор ({}, {}) оказался вне активного окна",
                actual.x, actual.y
            ));
        }
        wiggle_start = actual;
        logger.info(format!(
            "Курсор в активном окне: ({}, {}).",
            actual.x, actual.y
        ));
    }

    let plan = path::generate_burst(rng, wiggle_start, target.rect, cfg)
        .map_err(|error| error.to_string())?;
    log_burst_route(&plan, logger);
    execute_burst(&plan, target, cfg, logger, stop)?;
    let final_point = input::cursor_position().unwrap_or(wiggle_start);
    Ok(IdleActionResult {
        origin,
        final_point,
    })
}

fn execute_relocation(
    plan: &RelocationPlan,
    target: &WindowInfo,
    cfg: &Config,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let movement_started = Instant::now();
    for frame in &plan.frames {
        wait_until_frame(movement_started, frame.at_ms, target, cfg, stop)?;
        let actual = input::cursor_position()
            .ok_or_else(|| "GetCursorPos не вернул позицию курсора".to_string())?;
        let dx = frame.point.x - actual.x;
        let dy = frame.point.y - actual.y;
        if dx != 0 || dy != 0 {
            input::send_relative(dx, dy).map_err(|error| error.to_string())?;
        }
    }
    // Pointer acceleration makes a relative step differ from the exact pixel delta. Finish with
    // closed-loop homing to the planned parking point.
    move_relative_home(plan.to, stop, || window::still_active(target.hwnd, cfg))
}

fn execute_burst(
    plan: &BurstPlan,
    target: &WindowInfo,
    cfg: &Config,
    logger: &mut Logger,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let start = plan.start;
    window::still_active(target.hwnd, cfg)
        .map_err(|reason| format!("движение не начато: {reason}"))?;
    let burst_started = Instant::now();

    match cfg.movement_mode {
        MovementMode::Relative => {
            let mut previous = start;
            for frame in &plan.frames {
                wait_until_frame(burst_started, frame.at_ms, target, cfg, stop)?;
                let dx = frame.point.x - previous.x;
                let dy = frame.point.y - previous.y;
                input::send_relative(dx, dy).map_err(|error| error.to_string())?;
                previous = frame.point;
            }
            if cfg.return_to_origin {
                snap_back_if_needed(start, target, cfg, logger, stop);
            }
        }
        MovementMode::Absolute => {
            let screen = input::virtual_screen_rect().ok_or_else(|| {
                "GetSystemMetrics не вернул размеры виртуального рабочего стола".to_string()
            })?;
            for frame in &plan.frames {
                wait_until_frame(burst_started, frame.at_ms, target, cfg, stop)?;
                input::send_absolute(frame.point, &screen).map_err(|error| error.to_string())?;
            }
        }
    }

    if logger.enabled(LogLevel::Debug) {
        let actual = input::cursor_position()
            .map(|p| format!("({}, {})", p.x, p.y))
            .unwrap_or_else(|| "неизвестно".to_string());
        let drift = input::cursor_position()
            .map(|p| p.distance(start))
            .unwrap_or(0.0);
        logger.debug(format!(
            "Серия завершена: курсор {actual}, отклонение от старта {drift:.1} px, прошло {} мс.",
            elapsed_ms(burst_started)
        ));
    }
    logger.info(format!(
        "Серия завершена: {:.0} px, {} кадров, план {:.2} с, факт {} мс, режим {}.",
        plan.peak_distance,
        plan.frames.len(),
        plan.total_ms as f64 / 1000.0,
        elapsed_ms(burst_started),
        cfg.movement_mode
    ));
    Ok(())
}

/// Relative movement is subject to Windows pointer acceleration. The outbound and return legs are
/// symmetric, so normally the pointer already returns to its start. If acceleration/ballistics
/// still leave a drift, correct it with closed-loop relative steps (still not a click).
fn snap_back_if_needed(
    start: Point,
    target: &WindowInfo,
    cfg: &Config,
    logger: &mut Logger,
    stop: &dyn Fn() -> bool,
) {
    let Some(actual) = input::cursor_position() else {
        return;
    };
    if actual.distance(start) <= 1.5 {
        return;
    }
    if stop() {
        return;
    }
    if let Err(reason) = window::still_active(target.hwnd, cfg) {
        logger.debug(format!("Коррекция возврата пропущена: {reason}."));
        return;
    }
    let drift = actual.distance(start);
    match move_relative_home(start, stop, || window::still_active(target.hwnd, cfg)) {
        Ok(()) => logger.debug(format!(
            "Возврат скорректирован относительными шагами с обратной связью (дрейф {:.1} px).",
            drift
        )),
        Err(error) => logger.warn(format!(
            "Не удалось скорректировать возврат курсора: {error}"
        )),
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "да"
    } else {
        "нет"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_success_only_fails_for_failed_one_shot() {
        assert!(RunSummary {
            bursts: 1,
            reason: StopReason::OnceDone,
            dry_run: true
        }
        .success());
        assert!(!RunSummary {
            bursts: 0,
            reason: StopReason::OnceFailed,
            dry_run: false
        }
        .success());
        assert!(RunSummary {
            bursts: 5,
            reason: StopReason::DurationReached,
            dry_run: false
        }
        .success());
        assert!(RunSummary {
            bursts: 5,
            reason: StopReason::Stopped,
            dry_run: false
        }
        .success());
    }

    #[test]
    fn plan_timeline_never_exceeds_configured_maximum_unreasonably() {
        let cfg = Config::default();
        assert!(cfg.idle_threshold_seconds + 5 < 300);
        assert!(cfg.move_duration_max_ms * 3 / 1000 + cfg.turnaround_pause_ms / 1000 < 5);
    }

    #[test]
    fn activity_signal_detects_physical_generation_tick_or_cursor_change() {
        let parked = Point::new(100, 100);
        let same = Some(Point::new(102, 100));
        let moved = Some(Point::new(110, 100));
        assert!(!activity_signaled(5, 5, Some(10), Some(10), parked, same));
        assert!(activity_signaled(5, 6, Some(10), Some(10), parked, same));
        assert!(activity_signaled(5, 5, Some(10), Some(11), parked, same));
        assert!(activity_signaled(5, 5, Some(10), Some(10), parked, moved));
        assert!(!activity_signaled(5, 5, None, Some(10), parked, same));
        assert!(!activity_signaled(5, 5, Some(10), None, parked, same));
    }

    #[test]
    fn homing_step_points_to_target_and_is_bounded() {
        assert_eq!(
            homing_step(Point::new(100, 100), Point::new(110, 90), 0.5),
            (5, -5)
        );
        assert_eq!(
            homing_step(Point::new(0, 0), Point::new(5000, -4000), 0.5),
            (300, -300)
        );
        assert_eq!(homing_step(Point::new(0, 0), Point::new(1, 1), 0.5), (1, 1));
        let (dx, dy) = homing_step(Point::new(10, 10), Point::new(5, 15), 0.25);
        assert!(dx < 0 && dy > 0);
    }
}
