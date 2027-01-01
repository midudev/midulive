//! Una entrada del llavero por perfil y revisión. El JSON sólo apunta a la
//! revisión confirmada. Una interrupción entre ambas escrituras no deja al
//! perfil anterior sin sus claves.
use super::{Config, Platform};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

#[derive(Default, Serialize, Deserialize)]
struct Credentials {
    twitch: Option<Tokens>,
    youtube: Option<Tokens>,
    client: Option<(String, String)>,
    streams: Vec<StreamKey>,
}

impl Drop for Credentials {
    fn drop(&mut self) {
        if let Some((_, secret)) = &mut self.client {
            zeroize::Zeroize::zeroize(secret);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    id: String,
    access: String,
    refresh: String,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access.zeroize();
        self.refresh.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
struct StreamKey {
    id: u64,
    platform: Platform,
    server: String,
    key: String,
}

impl Drop for StreamKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.key);
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Las credenciales no corresponden al perfil")
}

impl Credentials {
    fn collect(config: &Config) -> Option<Self> {
        let client = &config.youtube_client;
        let credentials = Self {
            twitch: config.twitch.as_ref().map(|a| Tokens {
                id: a.user_id.clone(),
                access: a.access_token.clone(),
                refresh: a.refresh_token.clone(),
            }),
            youtube: config.youtube.as_ref().map(|a| Tokens {
                id: a.channel_id.clone(),
                access: a.access_token.clone(),
                refresh: a.refresh_token.clone(),
            }),
            client: (!client.secret.is_empty()).then(|| (client.id.clone(), client.secret.clone())),
            streams: config
                .destinations
                .iter()
                .filter(|d| !d.key.is_empty())
                .map(|d| StreamKey { id: d.id, platform: d.platform, server: d.server.clone(), key: d.key.clone() })
                .collect(),
        };
        (credentials.twitch.is_some()
            || credentials.youtube.is_some()
            || credentials.client.is_some()
            || !credentials.streams.is_empty())
        .then_some(credentials)
    }

    fn restore(mut self, config: &mut Config) -> io::Result<()> {
        if self.twitch.as_ref().map(|t| &t.id) != config.twitch.as_ref().map(|a| &a.user_id)
            || self.youtube.as_ref().map(|t| &t.id) != config.youtube.as_ref().map(|a| &a.channel_id)
        {
            return Err(invalid());
        }
        if let (Some(mut t), Some(a)) = (self.twitch.take(), &mut config.twitch) {
            a.store_tokens(std::mem::take(&mut t.access), std::mem::take(&mut t.refresh));
        }
        if let (Some(mut t), Some(a)) = (self.youtube.take(), &mut config.youtube) {
            a.store_tokens(std::mem::take(&mut t.access), std::mem::take(&mut t.refresh));
        }
        if let Some((id, secret)) = self.client.take() {
            if config.youtube_client.id != id {
                return Err(invalid());
            }
            config.youtube_client.secret = secret;
        }
        for mut stream in std::mem::take(&mut self.streams) {
            let dest = config.destinations.iter_mut().find(|d| d.id == stream.id).ok_or_else(invalid)?;
            // Un cambio de servidor en el JSON nunca redirige una clave del llavero.
            if dest.platform != stream.platform || dest.server != stream.server {
                return Err(invalid());
            }
            dest.key = std::mem::take(&mut stream.key);
        }
        Ok(())
    }
}

fn account(path: &Path, id: &str) -> String {
    let dir = path.parent().unwrap_or(path);
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    let profile = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    format!("{}-{id}", profile.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// Identificador que guarda el perfil y huella de la copia verificada en el llavero.
pub(super) type Revision = (String, [u8; 32]);

pub(super) fn has_secrets(config: &Config) -> bool {
    Credentials::collect(config).is_some()
}

pub(super) fn restore(path: &Path, config: &mut Config, id: Option<String>) -> io::Result<Option<Revision>> {
    let Some(id) = id else { return Ok(None) };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let bytes = zeroize::Zeroizing::new(vault::get(&account(path, &id))?);
    let secrets: Credentials = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    secrets.restore(config)?;
    Ok(Some((id, Sha256::digest(&*bytes).into())))
}

/// Publica el identificador sólo después de verificar la entrada. Si falla
/// la escritura del perfil se retira la nueva y se conserva la anterior.
pub(super) fn commit_revision(
    path: &Path,
    config: &Config,
    current: &mut Option<Revision>,
    save_profile: impl FnOnce(Option<String>) -> io::Result<()>,
) -> io::Result<()> {
    let mut staged = None;
    let revision = if let Some(credentials) = Credentials::collect(config) {
        let data = zeroize::Zeroizing::new(serde_json::to_vec(&credentials)?);
        let digest: [u8; 32] = Sha256::digest(&*data).into();
        if current.as_ref().is_some_and(|(_, old)| *old == digest) {
            current.clone()
        } else {
            let mut random = [0; 16];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("No se pudo crear el identificador de llavero"))?;
            let id = format!("{:032x}", u128::from_be_bytes(random));
            let name = account(path, &id);
            vault::set(&name, &data)?;
            staged = Some(name);
            Some((id, digest))
        }
    } else {
        None
    };
    let commit = || -> io::Result<()> {
        if let Some(name) = &staged {
            let readback = zeroize::Zeroizing::new(vault::get(name)?);
            let stored: [u8; 32] = Sha256::digest(&*readback).into();
            if !revision.as_ref().is_some_and(|(_, hash)| *hash == stored) {
                return Err(invalid());
            }
        }
        let keychain_id = revision.as_ref().map(|(id, _)| id.clone());
        save_profile(keychain_id)
    };
    if let Err(error) = commit() {
        if let Some(name) = staged {
            vault::delete(&name);
        }
        return Err(error);
    }
    if *current != revision {
        if let Some((old, _)) = current.take() {
            vault::delete(&account(path, &old));
        }
        *current = revision;
    }
    Ok(())
}

#[cfg(not(test))]
use keychain as vault;

mod keychain {
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};
    use std::io;
    const SERVICE: &str = "Midulive";

    pub fn get(account: &str) -> io::Result<Vec<u8>> {
        get_generic_password(SERVICE, account).map_err(io::Error::other)
    }

    pub fn set(account: &str, data: &[u8]) -> io::Result<()> {
        set_generic_password(SERVICE, account, data).map_err(io::Error::other)
    }

    pub fn delete(account: &str) {
        if let Err(e) = delete_generic_password(SERVICE, account) {
            log::warn!("No se pudo retirar la entrada anterior del llavero: {e}");
        }
    }
}

#[cfg(test)]
mod vault {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::BTreeMap;
    use std::sync::LazyLock;

    thread_local! { pub static DENIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    pub static ITEMS: LazyLock<Mutex<BTreeMap<String, Vec<u8>>>> = LazyLock::new(Default::default);
    pub fn get(account: &str) -> io::Result<Vec<u8>> {
        ITEMS.lock().get(account).cloned().ok_or_else(invalid)
    }
    pub fn set(account: &str, data: &[u8]) -> io::Result<()> {
        if DENIED.get() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        ITEMS.lock().insert(account.into(), data.into());
        Ok(())
    }
    pub fn delete(account: &str) {
        ITEMS.lock().remove(account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{next_save_seq, use_test_dir};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn legacy() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().into());
        let path = Config::path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{
            "twitch":{"user_id":"1","login":"canal","display_name":"Canal","access_token":"SECRET-a","refresh_token":"SECRET-r"},
            "youtube":{"channel_id":"UC1","title":"Canal","access_token":"SECRET-ya","refresh_token":"SECRET-yr"},
            "youtube_client":{"id":"client","secret":"SECRET-client"},
            "destinations":[
                {"id":1,"platform":"Twitch","name":"Twitch","server":"rtmps://other.test/app","enabled":true,"key":"SECRET-stream"},
                {"id":2,"platform":"Custom","name":"Local","server":"rtmp://localhost/app","enabled":false,"key":"SECRET-local"}
            ]
        }"#).unwrap();
        (dir, path)
    }

    fn item(path: &Path) -> String {
        let json: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        account(path, json["keychain_id"].as_str().unwrap())
    }

    #[test]
    fn migrates_once_rotates_on_refresh_and_deletes_on_logout() {
        let (_dir, path) = legacy();
        let original = fs::read(&path).unwrap();
        assert!(!Config::load_profile(false).read_only);
        assert_eq!(fs::read(&path).unwrap(), original);
        let before = Config::load();
        assert!(!before.read_only);
        let json = fs::read_to_string(&path).unwrap();
        assert!(!json.contains("SECRET") && !json.contains("access_token") && !json.contains("\"key\""));
        assert!(!serde_json::to_string(&before).unwrap().contains("SECRET"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let first = item(&path);
        let mut cfg = Config::load();
        assert_eq!(cfg, before);
        assert_eq!(cfg.twitch.as_ref().unwrap().access_token, "SECRET-a");
        assert_eq!(cfg.youtube.as_ref().unwrap().refresh_token, "SECRET-yr");
        assert_eq!(cfg.youtube_client.secret, "SECRET-client");
        let twitch = cfg.primary_destination(Platform::Twitch).unwrap();
        assert_eq!(twitch.server, Platform::Twitch.default_server());
        assert_eq!(twitch.key, "SECRET-stream");
        assert_eq!(cfg.primary_destination(Platform::Custom).unwrap().key, "SECRET-local");
        cfg.scenes[0].name = "Guardada".into();
        cfg.save().unwrap();
        assert_eq!(item(&path), first);
        let stale = next_save_seq();
        cfg.twitch.as_mut().unwrap().refresh_token = "SECRET-new".into();
        cfg.save().unwrap();
        before.save_seq(stale).unwrap();
        assert!(vault::get(&first).is_err());
        assert_eq!(Config::load().twitch.unwrap().refresh_token, "SECRET-new");
        let second = item(&path);
        cfg.twitch = None;
        cfg.youtube = None;
        cfg.youtube_client.secret.clear();
        cfg.destinations.iter_mut().for_each(|d| d.key.clear());
        cfg.save().unwrap();
        assert!(vault::get(&second).is_err());
        assert!(!fs::read_to_string(path).unwrap().contains("keychain_id"));
    }

    #[test]
    fn unavailable_keychain_preserves_the_original_profile() {
        let (_dir, path) = legacy();
        let original = fs::read(&path).unwrap();
        vault::DENIED.set(true);
        let denied = Config::load();
        vault::DENIED.set(false);
        assert!(denied.read_only && denied.save().is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let mut cfg = Config::load();
        cfg.scenes[0].name = "Guardada".into();
        cfg.save().unwrap();
        let migrated = fs::read(&path).unwrap();
        let name = item(&path);
        let data = vault::get(&name).unwrap();
        vault::delete(&name);
        let locked = Config::load();
        assert!(locked.read_only && locked.save().is_err());
        assert_eq!(locked.scenes[0].name, "Guardada");
        assert!(locked.twitch.is_none() && locked.youtube.is_none());
        assert_eq!(fs::read(&path).unwrap(), migrated);
        vault::set(&name, &data).unwrap();
        cfg.twitch.as_mut().unwrap().refresh_token = "changed".into();
        vault::DENIED.set(true);
        assert!(cfg.save().is_err());
        vault::DENIED.set(false);
        assert_eq!(fs::read(&path).unwrap(), migrated);
        assert_eq!(Config::load().twitch.unwrap().refresh_token, "SECRET-r");
    }

    #[test]
    fn failed_rename_keeps_the_previous_keychain_revision() {
        let (_dir, path) = legacy();
        let mut cfg = Config::load();
        let previous = item(&path);
        let aside = path.with_extension("aside");
        fs::rename(&path, &aside).unwrap();
        fs::create_dir(&path).unwrap();
        cfg.twitch.as_mut().unwrap().access_token = "new".into();
        assert!(cfg.save().is_err());
        fs::remove_dir(&path).unwrap();
        fs::rename(aside, &path).unwrap();
        assert_eq!(item(&path), previous);
        assert_eq!(Config::load().twitch.unwrap().access_token, "SECRET-a");
        let prefix = account(&path, "");
        assert_eq!(vault::ITEMS.lock().keys().filter(|k| k.starts_with(&prefix)).count(), 1);
    }

    #[test]
    fn obs_backup_remains_readable_after_new_destinations_are_saved() {
        let (_dir, path) = legacy();
        let mut config = Config::load();
        let backup = config.backup_before_import().unwrap();
        assert_ne!(item(&backup), item(&path));
        config.destinations.iter_mut().for_each(|d| d.key.clear());
        config.save().unwrap();
        fs::rename(&backup, &path).unwrap();
        let restored = Config::load();
        assert!(!restored.read_only);
        assert_eq!(restored.primary_destination(Platform::Custom).unwrap().key, "SECRET-local");
    }

    #[test]
    fn changed_server_cannot_reuse_a_keychain_secret() {
        let (_dir, path) = legacy();
        assert!(!Config::load().read_only);
        let edited = fs::read_to_string(&path).unwrap().replace("localhost", "other.test");
        fs::write(&path, &edited).unwrap();
        let cfg = Config::load();
        assert!(cfg.read_only && cfg.save().is_err());
        assert!(!cfg.destinations.iter().any(|d| d.is_configured()));
        assert_eq!(fs::read_to_string(path).unwrap(), edited);
    }

    #[test]
    #[ignore = "crea y elimina una entrada temporal en el llavero de macOS"]
    fn native_keychain_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let name = account(&dir.path().join("config.json"), "smoke-test");
        keychain::set(&name, b"midulive-test").unwrap();
        let result = keychain::get(&name);
        keychain::delete(&name);
        assert_eq!(result.unwrap(), b"midulive-test");
        assert!(keychain::get(&name).is_err());
    }
}
