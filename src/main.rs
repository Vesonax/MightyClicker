//! MightyClicker — hold autoclicker and key remapper for Roblox (Mighty Omega).
//!
//! Threads:
//! - main thread: Slint UI event loop (main window, tray icon, diagnostics window)
//! - `input-hooks`: Win32 low-level keyboard/mouse hooks, foreground tracking, IPC window
//! - `clicker`: continues click series started by the hook thread
//!
//! Use standard input automation only (`SendInput`). No injection, no memory access.

#![windows_subsystem = "windows"]

#[macro_use]
mod logging;
mod clock;
mod config;
mod diagnostics;
mod engine;
mod input;
mod keys;
mod overlay;
mod ui;
mod win;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, HWND};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MESSAGEBOX_STYLE,
};

use engine::{Engine, IpcCommand, Options};

const HELP_TEXT: &str = "\
MightyClicker — утилита автоматизации ввода для Roblox (Mighty Omega).

Использование:
  MightyClicker.exe                      запустить приложение
  MightyClicker.exe --config <file>      использовать другой файл конфигурации
  MightyClicker.exe --reset-config       восстановить конфигурацию по умолчанию
  MightyClicker.exe --toggle             включить/выключить в запущенном экземпляре
  MightyClicker.exe --enable | --disable включить / выключить в запущенном экземпляре
  MightyClicker.exe --show               показать окно запущенного экземпляра
  MightyClicker.exe --exit               завершить запущенный экземпляр
  MightyClicker.exe --help               эта справка

Тестовые опции (только для локального стенда):
  --test-input        принимать помеченные SendInput-события стенда как физические
  --trace <prefix>    записывать трассировки событий в <prefix>-hook.csv / -clicker.csv

Клавиша по умолчанию: F2. Конфигурация: %APPDATA%\\MightyClicker\\config.toml";

#[derive(Debug, Default)]
struct Args {
    config: Option<PathBuf>,
    test_input: bool,
    trace: Option<PathBuf>,
    command: Option<IpcCommand>,
    reset_config: bool,
    help: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" => {
                args.config = Some(PathBuf::from(it.next().ok_or("--config требует путь")?));
            }
            "--trace" => {
                args.trace = Some(PathBuf::from(
                    it.next().ok_or("--trace требует префикс файла")?,
                ));
            }
            "--test-input" => args.test_input = true,
            "--toggle" => args.command = Some(IpcCommand::Toggle),
            "--enable" => args.command = Some(IpcCommand::Enable),
            "--disable" => args.command = Some(IpcCommand::Disable),
            "--show" => args.command = Some(IpcCommand::Show),
            "--exit" => args.command = Some(IpcCommand::Exit),
            "--reset-config" => args.reset_config = true,
            "--help" | "-h" | "/?" => args.help = true,
            "--version" | "-V" => {
                return Err(format!("--version:{}", engine::APP_VERSION));
            }
            other => return Err(format!("Неизвестный аргумент: {other}")),
        }
    }
    Ok(args)
}

fn show_box(text: &str, info: bool) {
    let caption: Vec<u16> = "MightyClicker\0".encode_utf16().collect();
    let text: Vec<u16> = format!("{text}\0").encode_utf16().collect();
    let style = if info {
        MB_ICONINFORMATION
    } else {
        MB_ICONERROR
    };
    unsafe {
        MessageBoxW(
            Some(HWND::default()),
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MESSAGEBOX_STYLE(MB_OK.0 | style.0),
        );
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("panic in {:?}: {info}", std::thread::current().name());
        crate::errorlog!("{msg}");
        eprintln!("{msg}");
    }));

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            if let Some(v) = e.strip_prefix("--version:") {
                show_box(&format!("MightyClicker {v}"), true);
                return;
            }
            logging::write("FATAL", &e);
            show_box(&e, false);
            std::process::exit(2);
        }
    };
    if args.help {
        show_box(HELP_TEXT, true);
        return;
    }

    // Commands for an already running instance.
    if let Some(cmd) = args.command {
        if !engine::hooks::send_command(cmd) {
            logging::write("WARN", &format!("no running instance for {cmd:?}"));
            std::process::exit(2);
        }
        return;
    }

    // Single instance guard.
    let _mutex = unsafe {
        CreateMutexW(
            None,
            true,
            PCWSTR(win::wide(engine::IPC_MUTEX_NAME).as_ptr()),
        )
    };
    let already_exists =
        unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        let _ = engine::hooks::send_command(IpcCommand::Show);
        return;
    }

    // Per-monitor DPI so the Slint window scales correctly.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cfg_path = args.config.clone().unwrap_or_else(config::default_path);
    if args.reset_config {
        let _ = config::save(&config::Config::default(), &cfg_path);
    }
    let loaded = config::load(&cfg_path);
    let log_path = cfg_path.with_file_name("mighty-clicker.log");
    logging::init(&log_path);

    crate::info!(
        "MightyClicker {} starting (pid {}), config: {}",
        engine::APP_VERSION,
        std::process::id(),
        cfg_path.display()
    );
    if loaded.created {
        crate::info!("config created with defaults");
    }
    if loaded.recovered {
        crate::warnlog!("config was corrupt and has been replaced by defaults");
    }
    for w in &loaded.warnings {
        crate::warnlog!("config: {}", w.0);
    }
    if args.test_input {
        crate::warnlog!("TEST INPUT MODE: SendInput events tagged with the test magic are treated as physical input");
    }

    let engine = Engine::new(
        loaded.config,
        cfg_path,
        Options {
            test_input: args.test_input,
            trace_prefix: args.trace.clone(),
        },
    );
    let hooks = engine::hooks::spawn(engine.clone());
    let clicker = engine::clicker::spawn(engine.clone());
    let key_sender = engine::clicker::spawn_key_sender(engine.clone());

    match engine.wait_hook_status(Duration::from_secs(10)) {
        Some(Ok(())) => {}
        Some(Err(e)) => {
            crate::errorlog!("fatal: {e}");
            engine.request_quit();
            let _ = clicker.join();
            let _ = hooks.join();
            let _ = key_sender.join();
            show_box(
                &format!(
                    "Не удалось установить обработчики ввода:\n{e}\n\nПроверьте журнал: {}",
                    log_path.display()
                ),
                false,
            );
            std::process::exit(1);
        }
        None => {
            crate::errorlog!("fatal: hook thread did not start in time");
            engine.request_quit();
            let _ = clicker.join();
            let _ = hooks.join();
            show_box(
                "Поток обработки ввода не запустился. Подробности в журнале.",
                false,
            );
            std::process::exit(1);
        }
    }

    let start_hidden = engine.config().ui.start_minimized;
    let ui_result = ui::run(engine.clone(), start_hidden);

    // Orderly shutdown: stop the clicker and key sender, tell the hook thread to quit.
    engine.request_quit();
    let _ = clicker.join();
    let _ = key_sender.join();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !hooks.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !hooks.is_finished() {
        crate::errorlog!("hook thread did not exit in time");
    } else {
        let _ = hooks.join();
    }
    engine.save_if_dirty();
    crate::info!("exit");

    if let Err(e) = ui_result {
        crate::errorlog!("UI error: {e}");
        show_box(&format!("Ошибка интерфейса: {e}"), false);
        std::process::exit(1);
    }
}
