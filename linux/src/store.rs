//! Studio settings on disk. They name files, devices and portal grants, so
//! only their owner can read them. Stream keys never reach this file.
use crate::scene::Collection;
use anyhow::{Context, Result};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MAX_SIZE: u64 = 1024 * 1024;

pub fn path() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("Settings directory unavailable")?
        .join("midulive")
        .join("studio.json"))
}

/// A missing file is a first run. A damaged one is kept aside, never deleted.
pub fn load(path: &Path) -> Collection {
    let read = || -> Result<Option<Collection>> {
        let file = match fs::File::open(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let mut text = String::new();
        file.take(MAX_SIZE).read_to_string(&mut text)?;
        Ok(Some(serde_json::from_str::<Collection>(&text)?.repaired()))
    };
    match read() {
        Ok(found) => found.unwrap_or_default(),
        Err(error) => {
            log::warn!("Could not read the studio settings: {error:#}");
            let _ = fs::rename(path, path.with_extension("json.damaged"));
            Collection::default()
        }
    }
}

/// Replace the file in one step: a full disk or a crash leaves the old one.
pub fn save(path: &Path, collection: &Collection) -> Result<()> {
    let dir = path.parent().context("Invalid settings path")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".studio")
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(collection)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[test]
fn settings_are_private_replaced_whole_and_survive_damage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("midulive/studio.json");
    assert_eq!(load(&path), Collection::default());
    let mut saved = Collection::default();
    saved.add("Screen", crate::scene::Kind::Screen);
    save(&path, &saved)?;
    save(&path, &saved)?;
    assert_eq!(load(&path), saved);
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(path.parent().unwrap())?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(path.parent().unwrap())?.count(), 1);
    fs::write(&path, b"{\"sources\": [")?;
    assert_eq!(load(&path), Collection::default());
    assert!(path.with_extension("json.damaged").exists() && !path.exists());
    Ok(())
}
