//! Lectura, recuperación y guardado ordenado del perfil.

use super::{Config, credentials, now_ms};
use crate::i18n::tr;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_save_seq() -> u64 {
    NEXT_SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Perfil de las pruebas (en vez de `MIDULIVE_CONFIG_DIR`: cambiar el entorno
/// con otros hilos en marcha no es seguro).
#[cfg(test)]
static TEST_DIR: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    /// Perfil de la prueba que corre en este hilo: las pruebas en paralelo no
    /// se pisan el archivo (el planificador de GPUI de los tests ejecuta las
    /// tareas en segundo plano en el mismo hilo).
    static THREAD_TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Las pruebas guardan la configuración en `dir` (en una carpeta propia de su
/// hilo), nunca en el perfil real.
#[cfg(test)]
pub fn use_test_dir(dir: PathBuf) {
    let thread = format!("{:?}", std::thread::current().id()).replace(|c: char| !c.is_ascii_alphanumeric(), "");
    THREAD_TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.join(thread)));
    *TEST_DIR.write().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

impl Config {
    pub fn path() -> PathBuf {
        #[cfg(test)]
        if let Some(dir) = THREAD_TEST_DIR.with(|d| d.borrow().clone()) {
            return dir.join("config.json");
        }
        #[cfg(test)]
        if let Some(dir) = TEST_DIR.read().unwrap_or_else(|e| e.into_inner()).clone() {
            return dir.join("config.json");
        }
        // MIDULIVE_CONFIG_DIR permite perfiles alternativos (y pruebas sin tocar el real).
        if let Some(dir) = std::env::var_os("MIDULIVE_CONFIG_DIR") {
            return PathBuf::from(dir).join("config.json");
        }
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("Midulive").join("config.json")
    }

    pub fn load() -> Self {
        Self::load_profile(true)
    }

    pub fn load_profile(migrate: bool) -> Self {
        let path = Self::path();
        match read_profile(&path, migrate) {
            Ok(config) => config,
            // Un enlace roto también da NotFound. No lo reemplaces por un perfil nuevo.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
                && path.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => {
                    Self { first_run: Some(next_save_seq()), ..Self::default() }
                }
            Err(e) => {
                log::error!("No se pudo cargar el perfil o acceder al llavero: {e}");
                Self { read_only: true, ..Default::default() }
            }
        }
    }

    /// Guarda de forma atómica y con permisos 0600. Las credenciales van al llavero.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_seq(next_save_seq())
    }

    /// Guarda sólo si ningún estado posterior (`seq` mayor) se ha guardado ya en la misma ruta.
    pub fn save_seq(&self, seq: u64) -> std::io::Result<()> {
        if self.read_only {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, tr(
                "No se pudo cargar el perfil. El guardado está desactivado.",
                "The profile could not be loaded. Saving is disabled.",
            )));
        }
        save_profile(&Self::path(), self, seq)
    }

    /// Al importar desde OBS, la copia necesita su propia revisión del llavero
    /// para seguir siendo recuperable cuando cambien los destinos.
    pub fn backup_before_import(&self) -> std::io::Result<PathBuf> {
        if self.read_only {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let path = Self::path().with_extension(format!("json.pre-obs-{}", now_ms()));
        save_profile(&path, self, next_save_seq())?;
        Ok(path)
    }
}

#[derive(Serialize, Deserialize)]
struct Profile<C> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keychain_id: Option<String>,
    #[serde(flatten)]
    config: C,
}

#[derive(Default)]
struct Saved {
    seq: u64,
    created_by: Option<u64>,
    revision: Option<credentials::Revision>,
}

// El autoguardado y el cierre comparten el orden de las dos escrituras.
// La huella evita pedir acceso al llavero al mover una fuente o cambiar de escena.
static SAVED: LazyLock<Mutex<BTreeMap<PathBuf, Saved>>> = LazyLock::new(Default::default);

fn read_profile(path: &Path, migrate: bool) -> io::Result<Config> {
    let mut profiles = SAVED.lock();
    let data = std::fs::read(path)?;
    let Profile { keychain_id, mut config } = serde_json::from_slice::<Profile<Config>>(&data).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("JSON inválido en {}:{}", e.line(), e.column()))
    })?;
    let saved = profiles.entry(path.to_owned()).or_default();
    config.normalize();
    if let Err(e) = load_credentials(path, &mut config, saved, keychain_id, migrate) {
        log::error!("No se pudieron cargar o migrar las credenciales: {e}");
        // Las escenas siguen disponibles. No inicies sesiones ni renueves tokens
        // que no se podrán guardar, incluso si se restauró parte del llavero.
        config.read_only = true;
        config.twitch = None;
        config.youtube = None;
        config.youtube_client.secret.clear();
        for dest in &mut config.destinations {
            dest.key.clear();
            dest.enabled = false;
        }
    }
    Ok(config)
}

fn load_credentials(
    path: &Path,
    config: &mut Config,
    saved: &mut Saved,
    keychain_id: Option<String>,
    migrate: bool,
) -> io::Result<()> {
    saved.revision = credentials::restore(path, config, keychain_id)?;
    config.migrate_twitch_server();
    if migrate && saved.revision.is_none() && credentials::has_secrets(config) {
        persist(path, config, saved)?;
    }
    Ok(())
}

fn save_profile(path: &Path, config: &Config, seq: u64) -> io::Result<()> {
    let mut profiles = SAVED.lock();
    let saved = profiles.entry(path.to_owned()).or_default();
    if seq < saved.seq {
        return Ok(());
    }
    persist(path, config, saved)?;
    saved.seq = seq;
    Ok(())
}

fn persist(path: &Path, config: &Config, saved: &mut Saved) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let first_write = config.first_run.is_some() && config.first_run != saved.created_by;
    credentials::commit_revision(path, config, &mut saved.revision, |keychain_id| {
        let json = serde_json::to_vec_pretty(&Profile { keychain_id, config })?;
        file.write_all(&json)?;
        file.as_file().sync_all()?;
        if first_write {
            file.persist_noclobber(path)?;
        } else {
            file.persist(path)?;
        }
        Ok(())
    })?;
    saved.created_by = config.first_run;
    Ok(())
}
