//! Put a downloaded version in the place of the running executable. Windows
//! does not let anyone delete or overwrite a running program, but it can be
//! renamed: the old one steps aside, and the new one removes it when it opens.
use crate::{
    i18n::tr,
    updates::{self, Release},
    version::Version,
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use windows::{
    Win32::Storage::FileSystem::*,
    core::{PCWSTR, w},
};

pub type Updater = updates::Updater<PathBuf>;
/// Only a limit for a damaged package.
const MAX_EXE: u64 = 256 * 1024 * 1024;

pub fn updater() -> Updater {
    Updater::new(find)
}

fn find(current: &Version) -> Result<Option<Release>> {
    updates::find(current, "windows-v", &|version| {
        format!("Midulive-{version}-windows-x64.zip")
    })
}

/// `Midulive.exe` → `Midulive.update.exe`, in the same folder so that changing
/// one for the other is a rename. Keeps whatever name the user gave the app.
fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    exe.with_file_name(format!("{stem}.{suffix}.exe"))
}

/// Whether this user can replace the app in its folder. If not, the button
/// opens the web page of the release.
pub fn can_install() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        let probe = beside(&exe, "probe");
        std::fs::File::create(&probe).is_ok() && std::fs::remove_file(&probe).is_ok()
    })
}

/// Take the executable out of the package and leave it beside this one.
pub fn prepare(release: &Release, package: Vec<u8>) -> Result<PathBuf> {
    let exe = unzip(&package, "Midulive.exe", MAX_EXE).context(tr(
        "El paquete descargado no es válido",
        "The downloaded package isn't valid",
    ))?;
    stage(&std::env::current_exe()?, &exe, &release.version)
}

fn stage(current: &Path, exe: &[u8], version: &Version) -> Result<PathBuf> {
    let staged = beside(current, "update");
    let written = (|| {
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(exe)?;
        file.sync_all()
    })()
    .context(tr(
        "No se pudo guardar la versión nueva",
        "Could not save the new version",
    ))
    .and_then(|()| {
        let found = product_version(&staged).unwrap_or_default();
        ensure!(
            Version::parse(&found).as_ref() == Some(version),
            "{}",
            trf!(
                "La app descargada es la versión «{found}», no la {version}",
                "The downloaded app is version “{found}”, not {version}"
            )
        );
        Ok(())
    });
    if let Err(error) = written {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(staged)
}

/// The version in the resources of an executable, without running it.
fn product_version(exe: &Path) -> Option<String> {
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, data.as_mut_ptr().cast()).ok()?;
        let (mut value, mut len) = (std::ptr::null_mut(), 0);
        let found = VerQueryValueW(
            data.as_ptr().cast(),
            w!("\\StringFileInfo\\040904b0\\ProductVersion"),
            &mut value,
            &mut len,
        );
        if !found.as_bool() || value.is_null() || len == 0 {
            return None;
        }
        // The value points into `data` and its length includes the final zero.
        let text = std::slice::from_raw_parts(value.cast::<u16>(), len as usize);
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]))
    }
}

/// Change the executables and open the new one. The caller closes the app.
pub fn install(staged: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    let old = swap(&exe, staged)?;
    let opened = Command::new(&exe)
        .current_dir(folder(&exe))
        // A rehearsal ends here instead of offering the same version again.
        .env_remove("MIDULIVE_UPDATE_FROM")
        .spawn();
    if let Err(error) = opened {
        // An antivirus can block it. Keep the version that works.
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::rename(&old, &exe);
        return Err(error).context(tr(
            "No se pudo abrir la versión nueva",
            "Could not open the new version",
        ));
    }
    Ok(())
}

fn folder(exe: &Path) -> &Path {
    exe.parent().unwrap_or(Path::new("."))
}

/// Returns where the previous executable is now.
fn swap(exe: &Path, staged: &Path) -> Result<PathBuf> {
    let failed = || {
        tr(
            "No se pudo reemplazar la app en su carpeta",
            "Could not replace the app in its folder",
        )
    };
    // Another window of an older version may still be running from it.
    let old = (0..100)
        .map(|n| match n {
            0 => beside(exe, "old"),
            n => beside(exe, &format!("old-{n}")),
        })
        .find(|path| std::fs::remove_file(path).is_ok() || !path.exists())
        .with_context(failed)?;
    std::fs::rename(exe, &old).with_context(failed)?;
    if let Err(error) = std::fs::rename(staged, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(error).with_context(failed);
    }
    Ok(old)
}

/// Remove what an update left behind. The previous version can take a while to
/// close, so this waits in its own thread.
pub fn clean_leftovers() {
    let Ok(exe) = std::env::current_exe() else { return };
    // An update that was downloaded but not installed.
    let _ = std::fs::remove_file(beside(&exe, "update"));
    let _ = std::thread::Builder::new()
        .name("midulive-clean".into())
        .spawn(move || {
            for _ in 0..30 {
                if remove_leftovers(&exe) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
}

/// True when nothing is left.
fn remove_leftovers(exe: &Path) -> bool {
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    let Ok(entries) = std::fs::read_dir(folder(exe)) else {
        return true;
    };
    let mut clean = true;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = name
            .strip_prefix(&*stem)
            .and_then(|rest| rest.strip_suffix(".exe"));
        let old = kind.is_some_and(|kind| {
            kind == ".old"
                || kind
                    .strip_prefix(".old-")
                    .is_some_and(|n| n.parse::<u8>().is_ok())
        });
        if old && entry.path() != exe {
            clean &= std::fs::remove_file(entry.path()).is_ok();
        }
    }
    clean
}

fn le16(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?).into())
}
fn le32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// One file of a zip, found through its central directory. Anything unusual
/// (encryption, zip64, several disks) is an error.
fn unzip(zip: &[u8], name: &str, max: u64) -> Result<Vec<u8>> {
    let invalid = "Invalid zip";
    let end = (0..=zip.len().saturating_sub(22))
        .rev()
        .take(65_536)
        .find(|&at| zip[at..].starts_with(b"PK\x05\x06"))
        .context(invalid)?;
    let count = le16(zip, end + 10).context(invalid)?;
    let mut at = le32(zip, end + 16).context(invalid)?;
    for _ in 0..count {
        let entry = zip
            .get(at..)
            .filter(|e| e.starts_with(b"PK\x01\x02"))
            .context(invalid)?;
        let field = |at| le16(entry, at).context(invalid);
        let (name_len, extra_len, comment_len) = (field(28)?, field(30)?, field(32)?);
        if entry.get(46..46 + name_len).context(invalid)? != name.as_bytes() {
            at += 46 + name_len + extra_len + comment_len;
            continue;
        }
        let (flags, method) = (field(8)?, field(10)?);
        let compressed = le32(entry, 20).context(invalid)?;
        let size = le32(entry, 24).context(invalid)?;
        ensure!(flags & 1 == 0 && size as u64 <= max, "{invalid}");
        let local = zip
            .get(le32(entry, 42).context(invalid)?..)
            .filter(|e| e.starts_with(b"PK\x03\x04"))
            .context(invalid)?;
        let start = 30 + le16(local, 26).context(invalid)? + le16(local, 28).context(invalid)?;
        let data = local
            .get(start..)
            .and_then(|rest| rest.get(..compressed))
            .context(invalid)?;
        let mut out = Vec::with_capacity(size);
        match method {
            0 => out.extend_from_slice(data),
            8 => {
                // One byte more than declared, to notice that it does not end there.
                flate2::read::DeflateDecoder::new(data)
                    .take(size as u64 + 1)
                    .read_to_end(&mut out)?;
            }
            _ => anyhow::bail!("{invalid}"),
        }
        ensure!(out.len() == size, "{invalid}");
        return Ok(out);
    }
    anyhow::bail!("{name} is missing")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip with two deflated files, like the ones of Compress-Archive.
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut directory) = (Vec::new(), Vec::new());
        for (name, data) in files {
            let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(data).unwrap();
            let packed = encoder.finish().unwrap();
            let offset = out.len() as u32;
            let mut shared = vec![20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            shared.extend((packed.len() as u32).to_le_bytes());
            shared.extend((data.len() as u32).to_le_bytes());
            shared.extend((name.len() as u16).to_le_bytes());
            shared.extend([0, 0]);
            out.extend(b"PK\x03\x04");
            out.extend(&shared);
            out.extend(name.as_bytes());
            out.extend(&packed);
            directory.extend(b"PK\x01\x02\x14\x00");
            directory.extend(&shared);
            directory.extend([0; 10]);
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend(&directory);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn extracts_only_the_requested_file_and_rejects_damage() {
        let program = b"program".repeat(500);
        let package = zip(&[("README.md", b"text"), ("Midulive.exe", &program)]);
        assert_eq!(unzip(&package, "Midulive.exe", MAX_EXE).unwrap(), program);
        assert!(unzip(&package, "Midulive.exe", 100).is_err());
        assert!(unzip(&package, "midulive.exe", MAX_EXE).is_err());
        for end in 0..package.len() {
            assert!(unzip(&package[..end], "Midulive.exe", MAX_EXE).is_err());
        }
        for at in 0..package.len() {
            let mut damaged = package.clone();
            damaged[at] ^= 0xff;
            let _ = unzip(&damaged, "Midulive.exe", MAX_EXE); // Never panics.
        }
    }

    #[test]
    fn replaces_a_running_executable_and_cleans_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("Midulive.exe");
        // A system program that keeps running while it is replaced.
        let system = PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot")?);
        std::fs::copy(system.join("System32").join("PING.EXE"), &exe)?;
        let mut running = Command::new(&exe)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()?;
        let staged = beside(&exe, "update");
        std::fs::write(&staged, b"new")?;
        let old = swap(&exe, &staged)?;
        assert_eq!(std::fs::read(&exe)?, b"new");
        assert!(old.exists() && !staged.exists());
        assert!(!remove_leftovers(&exe), "the previous version is still open");
        // A second update while the first version is still open.
        std::fs::write(&staged, b"newer")?;
        assert_ne!(swap(&exe, &staged)?, old);
        assert_eq!(std::fs::read(&exe)?, b"newer");
        running.kill()?;
        running.wait()?;
        std::thread::sleep(Duration::from_millis(200));
        assert!(remove_leftovers(&exe));
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        // If the new one is missing, the old one goes back to its place.
        assert!(swap(&exe, &staged).is_err());
        assert_eq!(std::fs::read(&exe)?, b"newer");
        Ok(())
    }

    #[test]
    fn a_package_with_another_version_is_discarded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("Midulive.exe");
        let version = Version::parse("0.7.0-beta.9").unwrap();
        assert!(stage(&exe, b"not a program", &version).is_err());
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        let own = std::fs::read(std::env::current_exe()?)?;
        // Cargo gives the test binary the resources of the app.
        if product_version(&std::env::current_exe()?).as_deref() == Some(env!("CARGO_PKG_VERSION")) {
            assert!(stage(&exe, &own, &version).is_err());
            assert_eq!(stage(&exe, &own, &Version::current())?, beside(&exe, "update"));
        }
        Ok(())
    }

    /// The same steps as the button, against the published beta.
    #[test]
    #[ignore = "Requires network"]
    fn downloads_and_prepares_the_published_beta() -> Result<()> {
        let first = Version::parse("0.0.1-beta.1").unwrap();
        let release = find(&first)?.context("No published beta")?;
        let mut last = 0;
        let package = updates::download(&release, |percent| last = percent)?;
        assert_eq!(last, 100);
        let exe = unzip(&package, "Midulive.exe", MAX_EXE)?;
        let dir = tempfile::tempdir()?;
        let staged = stage(&dir.path().join("Midulive.exe"), &exe, &release.version)?;
        println!(
            "Midulive {} · {} bytes",
            release.version,
            std::fs::metadata(staged)?.len()
        );
        Ok(())
    }
}
