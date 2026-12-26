//! Console front-end (`tme-cli.exe`): diagnostics, manual one-shot runs and autostart management.

use crate::autostart;
use crate::config::{self, Config, LoadedConfig, LogLevel};
use crate::engine::{self, RunOptions};
use crate::idle;
use crate::input;
use crate::logging::Logger;
use crate::runtime;
use crate::window::{self, TargetState};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Help,
    Version,
    ListWindows,
    Check,
    Once,
    Run,
    InstallAutostart,
    InstallAutostartAdmin,
    UninstallAutostart,
    AutostartStatus,
    Stop,
}

#[derive(Debug, Clone)]
pub struct CliOptions {
    pub action: Action,
    pub config_path: Option<PathBuf>,
    pub dry_run: bool,
    pub duration: Option<Duration>,
    /// Wait budget for `--check`; `None` means the 30-second default, `Some(0)` = snapshot only.
    pub check_wait: Option<Duration>,
    pub log_level: Option<LogLevel>,
}

impl CliOptions {
    fn new(action: Action) -> Self {
        Self {
            action,
            config_path: None,
            dry_run: false,
            duration: None,
            check_wait: None,
            log_level: None,
        }
    }
}

fn action_flag(action: Action) -> &'static str {
    match action {
        Action::ListWindows => "--list-windows",
        Action::Check => "--check",
        Action::Once => "--once",
        Action::Run => "--run",
        Action::InstallAutostart => "--install-autostart",
        Action::InstallAutostartAdmin => "--install-autostart-admin",
        Action::UninstallAutostart => "--uninstall-autostart",
        Action::AutostartStatus => "--autostart-status",
        Action::Stop => "--stop",
        Action::Help => "--help",
        Action::Version => "--version",
    }
}

pub fn parse_duration(value: &str) -> Result<Duration, String> {
    let trimmed = value.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err("пустая длительность".to_string());
    }
    let (number, multiplier) = match trimmed.chars().last().unwrap() {
        's' => (&trimmed[..trimmed.len() - 1], 1u64),
        'm' => (&trimmed[..trimmed.len() - 1], 60u64),
        'h' => (&trimmed[..trimmed.len() - 1], 3600u64),
        'd' => (&trimmed[..trimmed.len() - 1], 86400u64),
        _ => (trimmed.as_str(), 1u64),
    };
    let amount: u64 = number
        .trim()
        .parse()
        .map_err(|_| format!("не удалось разобрать длительность «{value}» (пример: 30, 5m, 1h)"))?;
    let seconds = amount
        .checked_mul(multiplier)
        .ok_or_else(|| "слишком большая длительность".to_string())?;
    if seconds == 0 || seconds > 30 * 24 * 3600 {
        return Err("длительность должна быть от 1 секунды до 30 дней".to_string());
    }
    Ok(Duration::from_secs(seconds))
}

/// Parse CLI arguments (without argv[0]). Pure and unit-testable.
pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<CliOptions, String> {
    let args: Vec<String> = args
        .into_iter()
        .map(|value| {
            value
                .into_string()
                .map_err(|_| "аргумент командной строки не является Unicode".to_string())
        })
        .collect::<Result<_, _>>()?;

    if args
        .iter()
        .any(|arg| arg == "--help" || arg == "-h" || arg == "/?")
    {
        return Ok(CliOptions::new(Action::Help));
    }
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        return Ok(CliOptions::new(Action::Version));
    }

    let mut action: Option<Action> = None;
    let mut options = CliOptions::new(Action::Help);
    let mut index = 0usize;
    while index < args.len() {
        let raw = args[index].as_str();
        let (name, inline_value) = match raw.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (raw, None),
        };
        let take_value =
            |index: &mut usize, inline: Option<String>, flag: &str| -> Result<String, String> {
                if let Some(value) = inline {
                    if value.is_empty() {
                        return Err(format!("{flag}: пустое значение"));
                    }
                    return Ok(value);
                }
                *index += 1;
                args.get(*index)
                    .cloned()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| format!("{flag}: требуется значение"))
            };

        let requested_action = match name {
            "--list-windows" => Some(Action::ListWindows),
            "--check" => Some(Action::Check),
            "--once" => Some(Action::Once),
            "--run" => Some(Action::Run),
            "--install-autostart" => Some(Action::InstallAutostart),
            "--install-autostart-admin" => Some(Action::InstallAutostartAdmin),
            "--uninstall-autostart" => Some(Action::UninstallAutostart),
            "--autostart-status" => Some(Action::AutostartStatus),
            "--stop" => Some(Action::Stop),
            _ => None,
        };
        if let Some(candidate) = requested_action {
            if inline_value.is_some() {
                return Err(format!("{name} не принимает значение"));
            }
            if let Some(previous) = action {
                if previous != candidate {
                    return Err(format!(
                        "взаимоисключающие команды: {} и {}",
                        action_flag(previous),
                        action_flag(candidate)
                    ));
                }
            }
            action = Some(candidate);
            index += 1;
            continue;
        }

        match name {
            "--dry-run" => {
                if inline_value.is_some() {
                    return Err("--dry-run не принимает значение".to_string());
                }
                options.dry_run = true;
            }
            "--verbose" => {
                if inline_value.is_some() {
                    return Err("--verbose не принимает значение".to_string());
                }
                options.log_level = Some(LogLevel::Debug);
            }
            "--quiet" => {
                if inline_value.is_some() {
                    return Err("--quiet не принимает значение".to_string());
                }
                options.log_level = Some(LogLevel::Error);
            }
            "--config" | "-c" => {
                let value = take_value(&mut index, inline_value, name)?;
                options.config_path = Some(PathBuf::from(value));
            }
            "--duration" => {
                let value = take_value(&mut index, inline_value, name)?;
                options.duration = Some(parse_duration(&value)?);
            }
            "--wait" => {
                let value = take_value(&mut index, inline_value, name)?;
                options.check_wait = Some(parse_duration(&value)?);
            }
            "--no-wait" => {
                if inline_value.is_some() {
                    return Err("--no-wait не принимает значение".to_string());
                }
                options.check_wait = Some(Duration::ZERO);
            }
            "--log-level" => {
                let value = take_value(&mut index, inline_value, name)?;
                options.log_level = Some(LogLevel::parse(&value).ok_or_else(|| {
                    format!("неизвестный уровень логирования «{value}» (error|warn|info|debug|off)")
                })?);
            }
            _ => return Err(format!("неизвестный аргумент «{raw}». Справка: --help")),
        }
        index += 1;
    }

    let action = action.unwrap_or(Action::Help);
    options.action = action;
    if options.dry_run && !matches!(action, Action::Once | Action::Run) {
        return Err("--dry-run можно использовать только с --once или --run".to_string());
    }
    if options.duration.is_some() && action != Action::Run {
        return Err("--duration можно использовать только с --run".to_string());
    }
    if options.check_wait.is_some() && action != Action::Check {
        return Err("--wait и --no-wait можно использовать только с --check".to_string());
    }
    if options
        .check_wait
        .is_some_and(|wait| wait > Duration::from_secs(3600))
    {
        return Err("--wait: не более 3600 секунд".to_string());
    }
    if action == Action::Help || action == Action::Version {
        return Ok(CliOptions::new(action));
    }
    Ok(options)
}

fn print_help() {
    let text = r#"Termidesk Mouse Emulator CLI {version}
Консольная диагностика и ручной запуск. Фоновый автозапуск выполняет
tme.exe (без консольного окна).

Использование:
  tme-cli.exe --list-windows [--config FILE]
  tme-cli.exe --check [--wait SEC | --no-wait] [--config FILE]
  tme-cli.exe --once [--dry-run] [--config FILE] [--log-level LEVEL]
  tme-cli.exe --run [--dry-run] [--duration SEC] [--config FILE] [--log-level LEVEL]
  tme-cli.exe --install-autostart | --install-autostart-admin | --uninstall-autostart | --autostart-status
  tme-cli.exe --stop
  tme-cli.exe --help | --version

Команды:
  --list-windows        показать окна: процесс, размер, полноэкранность, активность
  --check               проверить условия и простой, не отправляя ввод; ждёт переключения в Termidesk до 30 с
  --once                одну серию сразу, без ожидания порога простоя; ждёт нужное окно
  --run                 цикл по порогу простоя в этом консольном процессе (Ctrl+C — стоп)
  --install-autostart   прописать tme.exe в HKCU\...\Run
  --install-autostart-admin установить автозапуск с правами администратора (задача планировщика;
                        CLI сам запросит UAC и уберёт обычную запись HKCU Run)
  --uninstall-autostart удалить обычный и административный автозапуск
  --autostart-status    показать обычный и административный автозапуск
  --stop                остановить фоновый экземпляр tme.exe

Параметры:
  --config FILE         JSON-конфиг; по умолчанию config.json рядом с EXE
  --wait SEC            с --check: ждать активное окно до SEC секунд (по умолчанию 30)
  --no-wait             с --check: только мгновенный снимок, не ждать
  --dry-run             показать рассчитанный маршрут без вызова SendInput
  --duration SEC        остановить --run через SEC (примеры: 30, 5m, 1h)
  --log-level LEVEL     error | warn | info | debug | off
  --verbose             то же, что --log-level debug
  --quiet               то же, что --log-level error

Коды выхода: 0 — успех; 1 — ошибка конфигурации/условий/выполнения; 2 — неверные аргументы.
"#;
    print!("{}", text.replace("{version}", crate::version()));
}

fn load_or_report(explicit: Option<&std::path::Path>) -> Option<LoadedConfig> {
    match config::load_config(explicit) {
        Ok(loaded) => Some(loaded),
        Err(error) => {
            eprintln!("{error}");
            None
        }
    }
}

fn sanitize_title(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut short: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "да"
    } else {
        "нет"
    }
}

fn cmd_list_windows(options: &CliOptions) -> i32 {
    let Some(loaded) = load_or_report(options.config_path.as_deref()) else {
        return 1;
    };
    let cfg = &loaded.config;
    let windows = window::enumerate_windows();
    let total_windows = windows.len();

    println!(
        "Цель: процессы [{}]; фильтр заголовка: {}; требовать полный экран: {}.",
        cfg.process_names.join(", "),
        if cfg.window_title_contains.is_empty() {
            "нет".to_string()
        } else {
            cfg.window_title_contains.join(" | ")
        },
        if cfg.require_fullscreen {
            "да"
        } else {
            "нет"
        }
    );
    println!("Окна с заголовком, полноэкранные или видимые поверх остальных на своём мониторе. «Фокус» — глобальное окно переднего плана Windows; «Сверху» — окно видно поверх остальных на своём мониторе; «Совп» — процесс/заголовок подходят; «Цель» — все условия движения (достаточно «Сверху», даже если глобальный фокус на другом мониторе).");
    println!();
    println!(
        "{:>3}  {:<12}  {:>6}  {:<22}  {:>5}  {:>6}  {:>6}  {:>5}  {:>5}  {:>4}  {:<11}  {:<13}  Заголовок",
        "№",
        "HWND",
        "PID",
        "Процесс",
        "Полн",
        "Фокус",
        "Сверху",
        "Совп",
        "Цель",
        "Мин",
        "Размер",
        "Позиция"
    );

    let mut rows: Vec<(&window::WindowInfo, bool, bool)> = windows
        .iter()
        .map(|info| {
            (
                info,
                window::matches_target(info, cfg),
                window::is_active_target(info, cfg),
            )
        })
        .filter(|(info, matched, _)| {
            info.foreground
                || *matched
                || info.frontmost_on_monitor
                || info.fullscreen
                || (!info.title.trim().is_empty()
                    && info.rect.width() >= 80
                    && info.rect.height() >= 40)
        })
        .collect();
    rows.sort_by(|(a, a_match, _), (b, b_match, _)| {
        b.foreground
            .cmp(&a.foreground)
            .then_with(|| b.frontmost_on_monitor.cmp(&a.frontmost_on_monitor))
            .then_with(|| b_match.cmp(a_match))
            .then_with(|| a.process_name.cmp(&b.process_name))
            .then_with(|| a.title.cmp(&b.title))
    });

    let mut any_match = false;
    let shown_count = rows.len();
    for (index, (info, matched, target_active)) in rows.iter().enumerate() {
        any_match |= *matched;
        let hwnd = format!("0x{:X}", info.hwnd as usize);
        let size = format!("{}x{}", info.rect.width(), info.rect.height());
        let position = format!("{},{}", info.rect.left, info.rect.top);
        println!(
            "{:>3}  {:<12}  {:>6}  {:<22}  {:>5}  {:>6}  {:>6}  {:>5}  {:>5}  {:>4}  {:<11}  {:<13}  {}",
            index + 1,
            hwnd,
            info.pid,
            sanitize_title(&info.process_name, 22),
            yes_no(info.fullscreen),
            yes_no(info.foreground),
            yes_no(info.frontmost_on_monitor),
            yes_no(*matched),
            yes_no(*target_active),
            yes_no(info.minimized),
            size,
            position,
            sanitize_title(&info.title, 70)
        );
    }
    if rows.is_empty() {
        println!("Подходящих для показа окон не найдено.");
    } else {
        println!();
        println!("Показано {shown_count} из {total_windows} видимых окон верхнего уровня.");
    }
    if !any_match {
        println!();
        println!("Подходящих под цель окон не найдено. Если Termidesk Viewer открыт, скопируйте имя процесса из таблицы в process_names в config.json.");
    }
    0
}

const DEFAULT_CHECK_WAIT: Duration = Duration::from_secs(30);
const CHECK_POLL: Duration = Duration::from_millis(250);

fn print_check_header(cfg: &Config) {
    println!("Проверка условий (ввод не отправляется).");
    println!(
        "Цель: процессы [{}]; заголовок: {}; полный экран обязателен: {}; порог простоя: {} с.",
        cfg.process_names.join(", "),
        if cfg.window_title_contains.is_empty() {
            "не важно".to_string()
        } else {
            cfg.window_title_contains.join(" | ")
        },
        if cfg.require_fullscreen {
            "да"
        } else {
            "нет"
        },
        cfg.idle_threshold_seconds
    );
}

/// Print the active-target report. Returns false when Windows UIPI prevents synthetic input from
/// reaching this target (a higher-integrity Termidesk Viewer).
fn print_check_active(cfg: &Config, info: &window::WindowInfo) -> bool {
    println!("[OK] Цель активна: {}", info.summary());
    println!(
        "     Окно: {}x{} @ {},{}; полноэкранное: {}; полнота экрана требуется: {}; PID {}; hwnd 0x{:X}.",
        info.rect.width(),
        info.rect.height(),
        info.rect.left,
        info.rect.top,
        yes_no(info.fullscreen),
        yes_no(cfg.require_fullscreen),
        info.pid,
        info.hwnd as usize
    );
    match idle::local_idle_ms() {
        Some(idle_ms) => {
            println!(
                "     Локальный простой: {:.1} с из порога {} с.",
                idle_ms as f64 / 1000.0,
                cfg.idle_threshold_seconds
            );
            let threshold_ms = cfg.idle_threshold_seconds.saturating_mul(1000);
            if idle_ms >= threshold_ms {
                println!("     Порог достигнут: фоновый эмулятор выполнил бы серию.");
            } else {
                println!("     Порог ещё не достигнут: фоновый эмулятор ждёт простоя.");
            }
        }
        None => println!("     Не удалось получить локальный простой (GetLastInputInfo)."),
    }
    if let Some(reason) = crate::integrity::blocking_reason(info.pid) {
        println!("     [НЕТ] {reason}");
        return false;
    }
    true
}

fn print_check_not_found() {
    println!("[НЕТ] Подходящее окно Termidesk Viewer не найдено.");
    println!("     На переднем плане: {}", window::describe_foreground());
    println!("     Запустите Termidesk Viewer либо уточните process_names/window_title_contains (см. --list-windows).");
}

/// Explain a UIPI mismatch as soon as a matching window is known, even if the terminal currently
/// has the foreground. Without this a normal-user `--check` looked identical to an elevated one
/// while the terminal owned the foreground and the target was not yet active.
fn print_integrity_note(info: &window::WindowInfo) -> bool {
    if let Some(reason) = crate::integrity::blocking_reason(info.pid) {
        println!("     Внимание (права Windows): {reason}");
        true
    } else {
        false
    }
}

/// Detailed explanation for a non-active state (snapshot or wait timeout).
fn print_check_inactive(state: &TargetState) {
    match state {
        TargetState::ForegroundNotFullscreen(info) => {
            println!(
                "[НЕТ] {}: окно на переднем плане, но не занимает весь монитор.",
                info.summary()
            );
            println!(
                "     Окно: {}x{} @ {},{}; нажмите F11 в Termidesk Viewer или включите полный экран в меню.",
                info.rect.width(),
                info.rect.height(),
                info.rect.left,
                info.rect.top
            );
            print_integrity_note(info);
        }
        TargetState::Inactive(info) => {
            println!(
                "[НЕТ] {}: окно найдено, но оно не на переднем плане.",
                info.summary()
            );
            println!("     На переднем плане: {}", window::describe_foreground());
            print_integrity_note(info);
        }
        TargetState::NotFound => print_check_not_found(),
        TargetState::Active(_) => {}
    }
}

fn check_state_key(state: &TargetState) -> String {
    match state {
        TargetState::Active(info) => format!("active:{}", info.hwnd),
        TargetState::ForegroundNotFullscreen(info) => format!("full:{}", info.hwnd),
        TargetState::Inactive(info) => format!("inactive:{}", info.hwnd),
        TargetState::NotFound => "none".to_string(),
    }
}

/// `--check` is interactive when launched from a terminal: the terminal itself is foreground, so
/// a single instantaneous sample would almost always say "not foreground". It therefore prints
/// the initial state, waits up to 30 seconds for the user to switch to Termidesk Viewer and
/// reports success as soon as the target becomes active. `--no-wait` keeps the old snapshot
/// behaviour, `--wait SEC` changes the budget.
fn cmd_check(options: &CliOptions) -> i32 {
    let Some(loaded) = load_or_report(options.config_path.as_deref()) else {
        return 1;
    };
    let cfg = &loaded.config;
    print_check_header(cfg);

    let wait_budget = options.check_wait.unwrap_or(DEFAULT_CHECK_WAIT);
    let mut state = window::find_target(cfg);
    match &state {
        TargetState::Active(info) => {
            let input_ok = print_check_active(cfg, info);
            return if input_ok { 0 } else { 1 };
        }
        TargetState::NotFound => {
            print_check_not_found();
            return 1;
        }
        _ => {}
    }

    if wait_budget.is_zero() {
        print_check_inactive(&state);
        println!("     Это мгновенный снимок (--no-wait): при запуске из консоли она обычно и есть активное окно.");
        return 1;
    }

    let started = Instant::now();
    println!();
    match &state {
        TargetState::ForegroundNotFullscreen(info) => {
            println!(
                "[ОЖИДАНИЕ] {}: окно на переднем плане, но не занимает весь монитор.",
                info.summary()
            );
            println!(
                "     Нажмите F11 в Termidesk Viewer или выберите полный экран — жду до {} с.",
                wait_budget.as_secs()
            );
            print_integrity_note(info);
        }
        TargetState::Inactive(info) => {
            println!(
                "[ОЖИДАНИЕ] {}: окно найдено, но оно не на переднем плане.",
                info.summary()
            );
            println!("     На переднем плане: {}", window::describe_foreground());
            println!(
                "     Переключитесь в Termidesk Viewer — проверка продолжится автоматически (жду до {} с).",
                wait_budget.as_secs()
            );
            print_integrity_note(info);
        }
        _ => {}
    }

    let mut last_key = check_state_key(&state);
    loop {
        let elapsed = started.elapsed();
        if elapsed >= wait_budget {
            break;
        }
        let remaining = wait_budget - elapsed;
        std::thread::sleep(remaining.min(CHECK_POLL));
        state = window::find_target(cfg);
        match &state {
            TargetState::Active(info) => {
                println!();
                let input_ok = print_check_active(cfg, info);
                println!(
                    "     Дождались переключения за {:.1} с.",
                    started.elapsed().as_secs_f64()
                );
                return if input_ok { 0 } else { 1 };
            }
            TargetState::NotFound => {
                println!();
                print_check_not_found();
                return 1;
            }
            other => {
                let key = check_state_key(other);
                if key != last_key {
                    last_key = key;
                    match other {
                        TargetState::ForegroundNotFullscreen(_) => println!(
                            "[ОЖИДАНИЕ] Окно Termidesk уже на переднем плане, но не полноэкранное. Нажмите F11 — продолжаю ждать."
                        ),
                        TargetState::Inactive(_) => println!(
                            "[ОЖИДАНИЕ] Фокус не на Termidesk Viewer — продолжаю ждать переключения."
                        ),
                        _ => {}
                    }
                }
            }
        }
    }

    println!();
    println!(
        "[НЕТ] Время ожидания истекло ({} с).",
        wait_budget.as_secs()
    );
    print_check_inactive(&state);
    println!("     Подсказка: для мгновенного снимка используйте --no-wait; увеличить время — --wait SEC.");
    1
}

fn cmd_run(options: &CliOptions) -> i32 {
    let Some(loaded) = load_or_report(options.config_path.as_deref()) else {
        return 1;
    };
    let cfg = &loaded.config;
    let level = options.log_level.unwrap_or(cfg.log_level);
    let mut logger = Logger::console(level);
    let once = options.action == Action::Once;
    let run_options = RunOptions {
        once,
        dry_run: options.dry_run,
        duration: if options.action == Action::Run {
            options.duration
        } else {
            None
        },
    };
    let summary = engine::run(cfg, &mut logger, run_options, &|| false);
    if summary.success() {
        0
    } else {
        1
    }
}

fn cmd_install_autostart() -> i32 {
    if autostart::admin_task_exists().unwrap_or(false) {
        eprintln!("Автозапуск с правами администратора уже установлен.");
        eprintln!("Обычный автозапуск не добавляю, чтобы не запускались два экземпляра.");
        return 1;
    }
    let exe = match autostart::background_exe_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if let Err(error) = autostart::install(&exe) {
        eprintln!("Не удалось установить автозапуск: {error}");
        return 1;
    }
    println!("Автозапуск установлен для текущего пользователя:");
    println!(
        "  {}\\{} = {}",
        autostart::RUN_KEY,
        autostart::VALUE_NAME,
        autostart::build_run_value(&exe)
    );
    println!(
        "Фоновый процесс стартует при следующем входе в Windows. Запустить сейчас: \"{}\"",
        exe.display()
    );
    println!("Если Termidesk Viewer запущен от администратора, нужен другой режим: tme-cli.exe --install-autostart-admin");
    0
}

/// Install `tme.exe` as a Task Scheduler logon task with the highest privileges. When the CLI is
/// not elevated yet, it relaunches itself through the UAC prompt and waits for the result.
fn cmd_install_autostart_admin() -> i32 {
    if !crate::integrity::current_process_is_elevated() {
        println!("Для установки автозапуска с правами администратора Windows покажет запрос UAC.");
        println!(
            "Подтвердите запрос «Контроль учётных записей» — установка продолжится автоматически."
        );
        return match crate::elevate::relaunch_current_exe_elevated("--install-autostart-admin") {
            Ok(0) => {
                println!("Готово: административный автозапуск установлен.");
                0
            }
            Ok(code) => {
                eprintln!("Повышенный процесс установки завершился с кодом {code}; автозапуск не изменён.");
                1
            }
            Err(error) => {
                eprintln!("Не удалось установить административный автозапуск: {error}");
                1
            }
        };
    }

    let exe = match autostart::background_exe_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if let Err(error) = autostart::install_admin(&exe) {
        eprintln!("Не удалось установить административный автозапуск: {error}");
        return 1;
    }
    println!("Административный автозапуск установлен:");
    println!(
        "  Задача планировщика «{}»: при входе в Windows, наивысшие права.",
        autostart::TASK_NAME
    );
    println!("  Команда: {}", autostart::build_run_value(&exe));
    match autostart::uninstall() {
        Ok(true) => println!("Старая запись HKCU Run удалена — остался только административный автозапуск."),
        Ok(false) => {}
        Err(error) => eprintln!(
            "Предупреждение: старую запись HKCU Run удалить не удалось: {error}\nУдалите её: tme-cli.exe --uninstall-autostart"
        ),
    }
    println!("Проверить: tme-cli.exe --autostart-status. Запустить сейчас: \"{}\" от имени администратора.", exe.display());
    0
}

fn cmd_uninstall_autostart() -> i32 {
    let has_admin = autostart::admin_task_exists().unwrap_or(false);
    if has_admin && !crate::integrity::current_process_is_elevated() {
        println!("Для удаления задачи с правами администратора Windows покажет запрос UAC.");
        return match crate::elevate::relaunch_current_exe_elevated("--uninstall-autostart") {
            Ok(0) => {
                println!("Автозапуск удалён.");
                0
            }
            Ok(code) => {
                eprintln!("Повышенный процесс удаления завершился с кодом {code}.");
                1
            }
            Err(error) => {
                eprintln!("Не удалось удалить административный автозапуск: {error}");
                1
            }
        };
    }

    let mut removed_any = false;
    let mut failed = false;
    match autostart::uninstall() {
        Ok(true) => {
            println!("Обычный автозапуск (HKCU Run) удалён.");
            removed_any = true;
        }
        Ok(false) => {}
        Err(error) => {
            eprintln!("Не удалось удалить обычный автозапуск: {error}");
            failed = true;
        }
    }
    match autostart::uninstall_admin() {
        Ok(true) => {
            println!("Административный автозапуск (задача планировщика) удалён.");
            removed_any = true;
        }
        Ok(false) => {}
        Err(error) => {
            eprintln!("Не удалось удалить административный автозапуск: {error}");
            failed = true;
        }
    }
    if failed {
        1
    } else {
        if !removed_any {
            println!("Автозапуск не настроен — удалять нечего.");
        }
        0
    }
}

fn cmd_autostart_status() -> i32 {
    let mut failed = false;
    let run_value = autostart::status();
    match &run_value {
        Ok(Some(value)) => println!("Обычный автозапуск (HKCU Run): {value}"),
        Ok(None) => println!("Обычный автозапуск (HKCU Run): не настроен."),
        Err(error) => {
            eprintln!("Не удалось проверить обычный автозапуск: {error}");
            failed = true;
        }
    }
    let admin_exists = autostart::admin_task_exists();
    match &admin_exists {
        Ok(true) => println!(
            "Административный автозапуск: установлен (задача планировщика «{}», наивысшие права).",
            autostart::TASK_NAME
        ),
        Ok(false) => println!("Административный автозапуск: не настроен."),
        Err(error) => {
            eprintln!("Не удалось проверить административный автозапуск: {error}");
            failed = true;
        }
    }
    if matches!(run_value, Ok(Some(_))) && matches!(admin_exists, Ok(true)) {
        println!(
            "Внимание: включены оба автозапуска. Удалите лишний: tme-cli.exe --uninstall-autostart"
        );
    }
    if failed {
        1
    } else {
        0
    }
}

fn cmd_stop() -> i32 {
    if runtime::signal_stop() {
        println!("Команда остановки отправлена фоновому экземпляру.");
        0
    } else {
        eprintln!("Фоновый экземпляр tme.exe не найден.");
        1
    }
}

pub fn main() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("Ошибка аргументов: {error}\nДля справки выполните: tme-cli.exe --help");
            return 2;
        }
    };
    if options.action == Action::Help {
        print_help();
        return 0;
    }
    if options.action == Action::Version {
        println!("TermideskMouseEmulator CLI {}", crate::version());
        return 0;
    }

    // Must run before any window, monitor or cursor metrics are queried.
    input::set_dpi_awareness();

    match options.action {
        Action::Help => {
            print_help();
            0
        }
        Action::Version => {
            println!("TermideskMouseEmulator CLI {}", crate::version());
            0
        }
        Action::ListWindows => cmd_list_windows(&options),
        Action::Check => cmd_check(&options),
        Action::Once | Action::Run => cmd_run(&options),
        Action::InstallAutostart => cmd_install_autostart(),
        Action::InstallAutostartAdmin => cmd_install_autostart_admin(),
        Action::UninstallAutostart => cmd_uninstall_autostart(),
        Action::AutostartStatus => cmd_autostart_status(),
        Action::Stop => cmd_stop(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn no_arguments_shows_help() {
        assert_eq!(parse_args(os(&[])).unwrap().action, Action::Help);
    }

    #[test]
    fn help_wins_even_with_other_arguments() {
        assert_eq!(
            parse_args(os(&["--once", "--help"])).unwrap().action,
            Action::Help
        );
        assert_eq!(
            parse_args(os(&["--version"])).unwrap().action,
            Action::Version
        );
    }

    #[test]
    fn once_dry_run_and_config_parse() {
        let parsed = parse_args(os(&["--config", "my.json", "--once", "--dry-run"])).unwrap();
        assert_eq!(parsed.action, Action::Once);
        assert!(parsed.dry_run);
        assert_eq!(parsed.config_path, Some(PathBuf::from("my.json")));
    }

    #[test]
    fn inline_values_are_supported() {
        let parsed = parse_args(os(&["--run", "--duration=5m", "--log-level=debug"])).unwrap();
        assert_eq!(parsed.action, Action::Run);
        assert_eq!(parsed.duration, Some(Duration::from_secs(300)));
        assert_eq!(parsed.log_level, Some(LogLevel::Debug));
    }

    #[test]
    fn conflicting_actions_are_rejected() {
        assert!(parse_args(os(&["--once", "--check"])).is_err());
    }

    #[test]
    fn admin_autostart_action_parses() {
        let parsed = parse_args(os(&["--install-autostart-admin"])).unwrap();
        assert_eq!(parsed.action, Action::InstallAutostartAdmin);
        assert_eq!(action_flag(parsed.action), "--install-autostart-admin");
    }

    #[test]
    fn check_accepts_wait_and_no_wait() {
        let timed = parse_args(os(&["--check", "--wait", "15"])).unwrap();
        assert_eq!(timed.check_wait, Some(Duration::from_secs(15)));
        let snapshot = parse_args(os(&["--check", "--no-wait"])).unwrap();
        assert_eq!(snapshot.check_wait, Some(Duration::ZERO));
        let default = parse_args(os(&["--check"])).unwrap();
        assert_eq!(default.check_wait, None);
    }

    #[test]
    fn wait_options_are_only_for_check_and_bounded() {
        assert!(parse_args(os(&["--once", "--wait", "5"])).is_err());
        assert!(parse_args(os(&["--list-windows", "--no-wait"])).is_err());
        assert!(parse_args(os(&["--check", "--wait", "4000"])).is_err());
        assert!(parse_args(os(&["--check", "--wait", "1h"])).is_ok());
    }

    #[test]
    fn dry_run_and_duration_are_validated_by_action() {
        assert!(parse_args(os(&["--check", "--dry-run"])).is_err());
        assert!(parse_args(os(&["--once", "--duration", "5"])).is_err());
        assert!(parse_args(os(&["--run", "--duration", "0"])).is_err());
    }

    #[test]
    fn missing_or_unknown_argument_is_rejected() {
        assert!(parse_args(os(&["--config"])).is_err());
        assert!(parse_args(os(&["--bogus"])).is_err());
        assert!(parse_args(os(&["--run", "positional"])).is_err());
    }

    #[test]
    fn duration_parser_accepts_units() {
        assert_eq!(parse_duration("30").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_duration("2H").unwrap(), Duration::from_secs(7200));
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("5w").is_err());
    }

    #[test]
    fn title_is_sanitized_and_truncated_by_chars() {
        assert_eq!(sanitize_title(" a\n b ", 70), "a  b");
        let long = "я".repeat(100);
        let out = sanitize_title(&long, 10);
        assert_eq!(out.chars().count(), 10);
        assert!(out.ends_with('…'));
    }
}
