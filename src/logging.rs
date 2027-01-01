//! Minimal file logger: `%APPDATA%\MightyClicker\mighty-clicker.log`, truncated on start.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG: Mutex<Option<File>> = Mutex::new(None);

pub fn init(path: &Path) {
    let file = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|_| File::create(path))
        .ok();
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = file;
}

pub fn write(level: &str, msg: &str) {
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = guard.as_mut() {
        let _ = writeln!(
            f,
            "{} [{level:<5}] [{:<16}] {}",
            timestamp(),
            thread_name(),
            msg
        );
    }
}

fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn thread_name() -> String {
    std::thread::current().name().unwrap_or("?").to_string()
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::logging::write("INFO", &format!($($arg)*)) };
}
#[macro_export]
macro_rules! warnlog {
    ($($arg:tt)*) => { $crate::logging::write("WARN", &format!($($arg)*)) };
}
#[macro_export]
macro_rules! errorlog {
    ($($arg:tt)*) => { $crate::logging::write("ERROR", &format!($($arg)*)) };
}
