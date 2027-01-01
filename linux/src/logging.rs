//! Messages for the terminal or the journal.
use std::io::Write;

/// Warnings go to the terminal or the journal. Messages never carry keys.
pub struct Stderr;

/// The print macros would panic, in the middle of a recording, once whoever
/// reads the other side of a pipe goes away.
pub fn say(mut to: impl Write, text: &str) {
    let _ = writeln!(to, "{text}");
}

impl log::Log for Stderr {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Warn || meta.target().starts_with("midulive")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            say(
                std::io::stderr(),
                &format!("[{}] {}", record.level(), record.args()),
            );
        }
    }

    fn flush(&self) {}
}

/// Remote services may echo addresses, keys or requests in their errors. Only
/// the local category of the failure is logged.
#[cfg(feature = "desktop")]
pub fn remote_error(error: &anyhow::Error) -> String {
    match error.downcast_ref::<std::io::Error>() {
        Some(io) => format!("I/O ({:?})", io.kind()),
        None => "the request failed".into(),
    }
}
