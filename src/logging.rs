//! Registro de la app: stderr y `~/Library/Logs/Midulive/midulive.log`.
//!
//! Abierta desde el Finder, la app no tiene terminal: sin el archivo, una
//! reconexión, un fallo del codificador o un pánico (que en release cierra la
//! app) no dejarían rastro para saber qué pasó en un directo.
//!
//! Quien registra nunca espera al disco: la línea va a una cola acotada que
//! vacía un hilo propio (si se llena, se descarta). El pánico se escribe en el
//! momento, porque el proceso termina justo después.

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Al arrancar, un registro mayor que esto pasa a `midulive.old.log`.
const ROTATE_BYTES: u64 = 8 * 1024 * 1024;
const QUEUE_LINES: usize = 4096;

struct Logger {
    tx: Option<Sender<String>>,
    dropped: AtomicU64,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// Copia del extremo lector: el aviso de pánico escribe antes lo pendiente.
static PENDING: OnceLock<Receiver<String>> = OnceLock::new();

/// Las descripciones de servicios remotos pueden incluir el cuerpo de la
/// petición, claves o URLs firmadas. Sólo se registran categorías locales.
pub fn remote_error(error: &anyhow::Error) -> String {
    if let Some(api) = error.downcast_ref::<crate::youtube::api::ApiError>() {
        format!("HTTP {}", api.status)
    } else if let Some(io) = error.downcast_ref::<std::io::Error>() {
        format!("E/S ({:?})", io.kind())
    } else if error.is::<serde_json::Error>() {
        "respuesta JSON inválida".into()
    } else {
        "falló la solicitud".into()
    }
}

/// Última barrera común a stderr y a ambos archivos de registro. Si no
/// conocemos la estructura del mensaje, una URL puede ocupar el resto de la línea.
fn sanitize(mut message: String) -> String {
    let lower = message.to_ascii_lowercase();
    let sensitive = [
        "://",
        "authorization:",
        "bearer ",
        "oauth:",
        "access_token",
        "refresh_token",
        "client_secret",
        "stream_key",
        "live_",
        "token=",
        "key=",
        "password=",
    ];
    if let Some(index) = sensitive.iter().filter_map(|s| lower.find(s)).min() {
        let start = message[..index]
            .rfind(char::is_whitespace)
            .map_or(0, |i| i + message[i..].chars().next().unwrap().len_utf8());
        message.truncate(start);
        message.push_str("[oculto]");
    }
    message.replace(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'), " ")
}

impl log::Log for Logger {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        // Lo informativo, sólo de la app y de su capa sobre macOS (`platform`).
        meta.level() <= log::Level::Warn || ["midulive", "platform"].iter().any(|t| meta.target().starts_with(t))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        // `eprintln!` hace un pánico si stderr es una tubería ya cerrada (p. ej.
        // lanzada desde una terminal con `| tee` que se cierra antes).
        let message = sanitize(record.args().to_string());
        let _ = writeln!(std::io::stderr(), "[{}] {message}", record.level());
        let Some(tx) = &self.tx else { return };
        let line = format!("{} [{}] {}\n", timestamp(), record.level(), message);
        if let Err(TrySendError::Full(_)) = tx.try_send(line) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// Carpeta del registro (`MIDULIVE_LOG_DIR` la cambia).
fn log_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MIDULIVE_LOG_DIR") {
        return Some(PathBuf::from(dir));
    }
    Some(dirs::home_dir()?.join("Library/Logs/Midulive"))
}

/// Ruta del registro, si se pudo abrir.
pub fn path() -> Option<&'static Path> {
    LOG_PATH.get().map(PathBuf::as_path)
}

fn open(dir: &Path) -> std::io::Result<(PathBuf, File)> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let path = dir.join("midulive.log");
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() > ROTATE_BYTES) {
        let _ = std::fs::rename(&path, dir.join("midulive.old.log"));
    }
    let file = platform::fs::open_append_nofollow(&path, true)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok((path, file))
}

fn writer(rx: Receiver<String>, mut file: File) {
    let mut buf = Vec::with_capacity(16 * 1024);
    let mut written = file.metadata().map_or(0, |m| m.len());
    while let Ok(first) = rx.recv() {
        buf.clear();
        buf.extend_from_slice(first.as_bytes());
        for line in rx.try_iter().take(256) {
            buf.extend_from_slice(line.as_bytes());
        }
        if let Some(logger) = LOGGER.get() {
            let dropped = logger.dropped.swap(0, Ordering::Relaxed);
            if dropped > 0 {
                buf.extend_from_slice(
                    format!("{} [WARN] {dropped} líneas del registro descartadas\n", timestamp()).as_bytes(),
                );
            }
        }
        // Un disco lleno no debe afectar a nada más: se sigue sin registro.
        if file.write_all(&buf).is_ok() {
            written = written.saturating_add(buf.len() as u64);
            if written > ROTATE_BYTES
                && let Some(dir) = path().and_then(Path::parent)
                && let Ok((_, rotated)) = open(dir)
            {
                file = rotated;
                written = 0;
            }
        }
    }
}

/// Instala el registro y el aviso de pánicos. Se llama una vez, al arrancar.
pub fn init() {
    let opened = log_dir().map(|dir| open(&dir));
    let tx = match opened {
        Some(Ok((path, file))) => {
            let _ = LOG_PATH.set(path);
            let (tx, rx) = bounded(QUEUE_LINES);
            let _ = PENDING.set(rx.clone());
            let spawned = std::thread::Builder::new().name("midulive-log".into()).spawn(move || {
                platform::process::set_thread_qos(platform::process::ThreadQos::Utility);
                writer(rx, file)
            });
            spawned.is_ok().then_some(tx)
        }
        Some(Err(e)) => {
            eprintln!("[WARN] No se pudo abrir el registro: {e}");
            None
        }
        None => None,
    };
    let logger = LOGGER.get_or_init(|| Logger { tx, dropped: AtomicU64::new(0) });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    install_panic_hook();
}

/// Escribe lo que quede en la cola. Para antes de `process::exit`, que no
/// espera al hilo del registro.
pub fn flush() {
    if let Some(path) = path()
        && let Some(pending) = PENDING.get()
        && let Ok(mut file) = platform::fs::open_append_nofollow(path, false)
    {
        for line in pending.try_iter().take(QUEUE_LINES) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// Deja escrito dónde ocurrió un pánico antes de capturar la traza
/// (así queda constancia incluso si falta memoria al capturarla).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(move |info| {
        // El payload puede contener una respuesta o una estructura con tokens.
        let location = info.location().map(|l| l.to_string()).unwrap_or_default();
        let _ = writeln!(std::io::stderr(), "[PANIC] {location}");
        if let Some(path) = path()
            && let Ok(mut file) = platform::fs::open_append_nofollow(path, false)
        {
            let thread = std::thread::current();
            let name = sanitize(thread.name().unwrap_or("sin nombre").into());
            if let Some(pending) = PENDING.get() {
                for line in pending.try_iter().take(QUEUE_LINES) {
                    let _ = file.write_all(line.as_bytes());
                }
            }
            let _ = writeln!(file, "{} [PANIC] hilo «{name}»: {location}", timestamp());
            let _ = file.flush();
            let backtrace = std::backtrace::Backtrace::force_capture();
            let _ = writeln!(file, "{backtrace}");
            let _ = file.sync_data();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_omit_secrets_and_cannot_inject_lines() {
        for input in [
            "overlay HTTPS://user:SECRET@host/path?token=other",
            "URL rtmps://host/app/live_SECRET",
            "Authorization: Bearer SECRET",
            "fallo {\"refresh_token\": \"SECRET\"}",
            "sesión live_123_SECRET",
        ] {
            assert!(!sanitize(input.into()).contains("SECRET"));
        }
        assert_eq!(sanitize("error\r\n[INFO] falso".into()), "error  [INFO] falso");
        assert_eq!(sanitize("Conexión 8000 kbps".into()), "Conexión 8000 kbps");
        assert!(!remote_error(&anyhow::anyhow!("SECRET")).contains("SECRET"));
    }
}
