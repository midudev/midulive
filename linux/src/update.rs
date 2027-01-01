//! Install a newer version. Linux can replace the file of a running program, so
//! everything is done while the studio keeps working, and it only has to open
//! again. A .deb or .rpm goes through its package manager, which asks for the
//! password of the user. A copy in the user's own folder is replaced in place.
use crate::{
    i18n::tr,
    updates::{self, Release},
    version::Version,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        LazyLock, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

/// Nothing is left to do after the download except opening the new version.
pub type Updater = updates::Updater<()>;

const PKEXEC: &str = "/usr/bin/pkexec";

/// Runs as root with the package, its name and its SHA-256. The package is
/// checked again in a folder that only root can change.
const INSTALL: &str = r#"set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cp -- "$1" "$dir/$2"
echo "$3  $dir/$2" | sha256sum -c - >/dev/null
case $2 in
  *.deb) DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=60 install -y "$dir/$2" ;;
  *.rpm) rpm -U --replacepkgs --nosignature "$dir/$2" ;;
  *) exit 1 ;;
esac"#;

/// Where this copy came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Deb,
    Rpm,
    /// Extracted in a folder of this user.
    Folder,
    /// Another package manager, or a folder that this user cannot change.
    Manual,
}

/// Linux reports another path once the file has been replaced.
static EXE: LazyLock<PathBuf> = LazyLock::new(|| std::env::current_exe().unwrap_or_default());
static KIND: OnceLock<Kind> = OnceLock::new();
static RESTART: AtomicBool = AtomicBool::new(false);

pub fn updater() -> Updater {
    LazyLock::force(&EXE);
    Updater::new(find)
}

fn find(current: &Version) -> Result<Option<Release>> {
    let kind = *KIND.get_or_init(|| kind(&EXE));
    updates::find(current, "linux-v", &|version| file_name(kind, version))
}

/// Whether the button installs the version. If not, it opens its web page.
pub fn can_install() -> bool {
    KIND.get().is_some_and(|kind| *kind != Kind::Manual)
}

#[cfg(test)]
pub fn pretend_installable() {
    let _ = KIND.set(Kind::Folder);
}

fn kind(exe: &Path) -> Kind {
    let owned = |query: &str, option: &str| {
        Command::new(query)
            .arg(option)
            .arg(exe)
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|answer| answer.status.success() && answer.stdout.starts_with(b"midulive"))
    };
    let root = Path::new(PKEXEC).exists();
    if owned("dpkg-query", "-S") {
        return if root { Kind::Deb } else { Kind::Manual };
    }
    if owned("rpm", "-qf") {
        // Image-based systems do not install packages on the running system.
        let image = Path::new("/run/ostree-booted").exists();
        return if root && !image { Kind::Rpm } else { Kind::Manual };
    }
    let writable = exe
        .parent()
        .is_some_and(|folder| tempfile::tempfile_in(folder).is_ok());
    if writable { Kind::Folder } else { Kind::Manual }
}

/// The names that package.sh gives to the packages.
fn file_name(kind: Kind, version: &Version) -> String {
    let machine = std::env::consts::ARCH;
    let plain = version.to_string().replacen('-', "~", 1);
    match kind {
        Kind::Deb => {
            let machine = if machine == "aarch64" { "arm64" } else { "amd64" };
            format!("midulive_{plain}_{machine}.deb")
        }
        Kind::Rpm => format!("midulive-{plain}-1.{machine}.rpm"),
        Kind::Folder | Kind::Manual => format!("midulive-{version}-{machine}.tar.gz"),
    }
}

/// Runs in the download thread, with a package that matches its SHA-256.
pub fn install(release: &Release, package: Vec<u8>) -> Result<()> {
    if KIND.get() == Some(&Kind::Folder) {
        replace(&EXE, &release.file, &package, &release.version)
    } else {
        install_package(PKEXEC, &release.file, &package)?;
        check_version(&EXE, &release.version)
    }
}

/// The program has to open on this system before it takes the place of one
/// that works: it may need newer libraries.
fn check_version(exe: &Path, version: &Version) -> Result<()> {
    let answer = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .context(tr(
            "La versión nueva no se abre en este equipo",
            "The new version does not open on this computer",
        ))?;
    let text = String::from_utf8_lossy(&answer.stdout);
    let found = text.trim().strip_prefix("midulive ").and_then(Version::parse);
    ensure!(
        answer.status.success() && found.as_ref() == Some(version),
        "{}",
        tr(
            "La versión nueva no se abre en este equipo",
            "The new version does not open on this computer"
        )
    );
    Ok(())
}

fn replace(exe: &Path, file: &str, package: &[u8], version: &Version) -> Result<()> {
    let folder = exe.parent().context("No folder")?;
    let invalid = || {
        tr(
            "El paquete descargado no es válido",
            "The downloaded package isn't valid",
        )
    };
    // In the same folder, so that the last step is a rename: the app is always
    // whole, whatever happens in between.
    let work = tempfile::Builder::new()
        .prefix(".midulive-update-")
        .tempdir_in(folder)
        .and_then(|work| fs::write(work.path().join("package"), package).map(|()| work))
        .context(tr(
            "No se pudo guardar la versión nueva",
            "Could not save the new version",
        ))?;
    let name = file.strip_suffix(".tar.gz").with_context(invalid)?;
    let extracted = Command::new("tar")
        .current_dir(work.path())
        .args(["-xzf", "package", "--strip-components=1", "--no-same-owner"])
        .arg(format!("{name}/midulive"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(invalid)?;
    let staged = work.path().join("midulive");
    ensure!(extracted.success() && staged.is_file(), "{}", invalid());
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    fs::File::open(&staged)?.sync_all()?;
    check_version(&staged, version)?;
    fs::rename(&staged, exe).context(tr(
        "No se pudo reemplazar la app en su carpeta",
        "Could not replace the app in its folder",
    ))
}

fn install_package(root: &str, file: &str, package: &[u8]) -> Result<()> {
    let work = tempfile::tempdir()?;
    let path = work.path().join("package");
    fs::write(&path, package)?;
    // Not a pipe: the package manager has to finish even if the studio closes.
    let log = work.path().join("log");
    let output = fs::File::create(&log)?;
    let status = Command::new(root)
        .args(["/bin/sh", "-c", INSTALL, "midulive-update"])
        .arg(&path)
        .args([file, &updates::sha256(package)])
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .status()
        .context("pkexec")?;
    if status.success() {
        return Ok(());
    }
    let log = fs::read(&log).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let reason: String = log
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    log::warn!("The installer ended with {status}: {reason}");
    match status.code() {
        // From pkexec: the dialog was dismissed.
        Some(126) => bail!(
            "{}",
            tr(
                "No se autorizó la instalación",
                "The installation was not authorized"
            )
        ),
        // Also from pkexec: this user may not install, or a desktop without an
        // authentication agent has no way to ask for the password.
        Some(127) => bail!(
            "{}",
            tr(
                "El sistema no permite instalarla desde aquí. Descarga el paquete de la web e instálalo a mano",
                "The system does not allow installing it from here. Download the package and install it by hand"
            )
        ),
        _ => bail!("{}: {reason}", tr("No se pudo instalar", "Could not install")),
    }
}

/// Open the new version once this one has closed its files and devices.
pub fn restart_after_closing() {
    RESTART.store(true, Relaxed);
}

/// Only returns if nobody asked for it or the program cannot be opened.
pub fn restart_if_asked() -> Result<()> {
    if !RESTART.load(Relaxed) {
        return Ok(());
    }
    // A rehearsal ends here instead of offering the same version again.
    let error = Command::new(&*EXE).env_remove("MIDULIVE_UPDATE_FROM").exec();
    Err(error).context(tr(
        "No se pudo abrir la versión nueva",
        "Could not open the new version",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn program(path: &Path, version: &str) {
        fs::write(path, format!("#!/bin/sh\necho 'midulive {version}'\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The layout of package.sh, with a script in place of the program.
    fn archive(name: &str, version: &str) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(name);
        fs::create_dir(&root).unwrap();
        program(&root.join("midulive"), version);
        fs::write(root.join("README.md"), "Readme").unwrap();
        let packed = Command::new("tar")
            .current_dir(dir.path())
            .args(["-czf", "out", name])
            .status()
            .unwrap();
        assert!(packed.success());
        fs::read(dir.path().join("out")).unwrap()
    }

    #[test]
    fn names_match_the_packages() {
        let version = v("0.7.0-alpha.2");
        let machine = std::env::consts::ARCH;
        let deb = if machine == "aarch64" { "arm64" } else { "amd64" };
        assert_eq!(
            file_name(Kind::Deb, &version),
            format!("midulive_0.7.0~alpha.2_{deb}.deb")
        );
        assert_eq!(
            file_name(Kind::Rpm, &version),
            format!("midulive-0.7.0~alpha.2-1.{machine}.rpm")
        );
        assert_eq!(
            file_name(Kind::Folder, &version),
            format!("midulive-0.7.0-alpha.2-{machine}.tar.gz")
        );
    }

    #[test]
    fn replaces_the_program_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("my midulive");
        program(&exe, "0.7.0-alpha.1");
        assert_eq!(kind(&exe), Kind::Folder);

        let (name, version) = ("midulive-0.7.0-alpha.2-x86_64", v("0.7.0-alpha.2"));
        let file = format!("{name}.tar.gz");
        // Another version inside, and something that is not a package.
        for bad in [archive(name, "0.7.0-alpha.1"), b"nothing".to_vec()] {
            assert!(replace(&exe, &file, &bad, &version).is_err());
            check_version(&exe, &v("0.7.0-alpha.1")).unwrap();
        }
        replace(&exe, &file, &archive(name, "0.7.0-alpha.2"), &version).unwrap();
        check_version(&exe, &version).unwrap();
        // Only the program is left in the folder.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_package_that_is_not_authorized_explains_it() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("pkexec");
        for (script, expected) in [
            (
                "exit 126",
                tr(
                    "No se autorizó la instalación",
                    "The installation was not authorized",
                ),
            ),
            ("echo 'E: no space'; echo; exit 100", "E: no space"),
        ] {
            fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
            let error = install_package(fake.to_str().unwrap(), "a.deb", b"package").unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    /// As root, `env` runs the same command that pkexec would. Other users
    /// need a polkit rule that allows it.
    #[test]
    #[ignore = "Installs MIDULIVE_TEST_PACKAGE: only for disposable containers"]
    fn installs_a_system_package() {
        let path = PathBuf::from(std::env::var_os("MIDULIVE_TEST_PACKAGE").expect("MIDULIVE_TEST_PACKAGE"));
        let file = path.file_name().unwrap().to_str().unwrap();
        let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata("/proc/self").unwrap());
        let root = if owner == 0 { "/usr/bin/env" } else { PKEXEC };
        install_package(root, file, &fs::read(&path).unwrap()).unwrap();
        let exe = Path::new("/usr/bin/midulive");
        check_version(exe, &Version::current()).unwrap();
        let expected = if Path::new(PKEXEC).exists() {
            if file.ends_with(".deb") {
                Kind::Deb
            } else {
                Kind::Rpm
            }
        } else {
            Kind::Manual
        };
        assert_eq!(kind(exe), expected);
        // Anything else is refused.
        let error = install_package(root, "midulive.zip", b"package").unwrap_err();
        assert!(
            error
                .to_string()
                .contains(tr("No se pudo instalar", "Could not install"))
        );
    }
}
