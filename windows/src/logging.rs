//! A short log in %LOCALAPPDATA%\Midulive\midulive.log, to find out afterwards
//! why an output or a device failed. Messages never carry stream keys.
use parking_lot::Mutex;
use std::{fs::File, io::Write, path::PathBuf};

/// Start again past this size, keeping the previous file.
const MAX_SIZE: u64 = 1024 * 1024;

struct Logger(Mutex<File>);

impl log::Log for Logger {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Warn || meta.target().starts_with("Midulive")
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
            let _ = writeln!(
                self.0.lock(),
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} [{}] {}",
                t.wYear,
                t.wMonth,
                t.wDay,
                t.wHour,
                t.wMinute,
                t.wSecond,
                record.level(),
                record.args()
            );
        }
    }
    fn flush(&self) {}
}

fn open() -> Option<File> {
    let dir: PathBuf = dirs::data_local_dir()?.join("Midulive");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("midulive.log");
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_SIZE) {
        let _ = std::fs::rename(&path, dir.join("midulive.old.log"));
    }
    File::options().create(true).append(true).open(path).ok()
}

pub fn init() {
    let Some(file) = open() else { return };
    if log::set_boxed_logger(Box::new(Logger(Mutex::new(file)))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    std::panic::set_hook(Box::new(|info| {
        // Only the place: the message of a panic could quote private text.
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        let thread = std::thread::current();
        log::error!("Panic in {} at {place}", thread.name().unwrap_or("a thread"));
    }));
    log::info!("Midulive {}", env!("CARGO_PKG_VERSION"));
}
