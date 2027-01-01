//! In-app updates of the Windows and Linux builds. This part finds a newer
//! release on GitHub, downloads its package and checks it. Each platform knows
//! how to put the new version in place.
//!
//! These packages have no publisher certificate, so trust comes from GitHub
//! over TLS: only this repository, its release assets and GitHub's own download
//! servers are accepted, and the package must match the published SHA-256.
use crate::{http, i18n::tr, version::Version};
use anyhow::{Context, Result, bail, ensure};
use crossbeam_channel::{Receiver, Sender};
use std::time::{Duration, Instant};

const REPO: &str = "midudev/midulive";
/// The packages take about 10 MB. This only bounds the memory of a bad answer.
const MAX_DOWNLOAD: usize = 128 * 1024 * 1024;
/// Leave the start of the app alone.
const FIRST_CHECK: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
const CHECK_AFTER_FAILURE: Duration = Duration::from_secs(1800);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Web page with its notes, for installing it by hand.
    pub page: String,
    pub file: String,
    url: String,
    checksums: String,
    digest: Option<String>,
}

#[derive(serde::Deserialize)]
struct Published {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(serde::Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// `sha256:…`, computed by GitHub when the file was uploaded.
    #[serde(default)]
    digest: Option<String>,
}

/// GitHub stores `~`, which .deb and .rpm versions use, as a dot.
fn stored_name(name: &str) -> String {
    name.replace('~', ".")
}

/// The newest release for this platform, if it is later than `current`. Its
/// tags start with `prefix`. `file` names the package of a version.
pub fn find(current: &Version, prefix: &str, file: &dyn Fn(&Version) -> String) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let answer = http::request(
        "GET",
        &url,
        &[("X-GitHub-Api-Version", "2022-11-28")],
        http::Body::None,
    )
    .context(tr(
        "No se pudo consultar la última versión",
        "Could not look up the latest version",
    ))?;
    if !answer.ok() {
        bail!(
            "{}",
            trf!(
                "GitHub respondió {}: {}",
                "GitHub answered {}: {}",
                answer.status,
                answer.error_message()
            )
        );
    }
    Ok(newest(answer.json()?, current, prefix, file))
}

fn newest(
    releases: Vec<Published>,
    current: &Version,
    prefix: &str,
    file: &dyn Fn(&Version) -> String,
) -> Option<Release> {
    releases
        .into_iter()
        .filter_map(|release| {
            let tag = release.tag_name.as_str();
            let version = Version::parse(tag.strip_prefix(prefix)?)?;
            // A final version never moves back to the test channel.
            if release.draft
                || version <= *current
                || ((release.prerelease || version.is_pre()) && !current.is_pre())
                || !tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            {
                return None;
            }
            let trusted = format!("https://github.com/{REPO}/releases/download/{tag}/");
            let asset = |name: &str| {
                let name = stored_name(name);
                release.assets.iter().find(|a| {
                    a.name == name
                        && a.browser_download_url
                            .strip_prefix(&trusted)
                            .is_some_and(|rest| rest == name)
                })
            };
            let file = file(&version);
            // A release without this package is still being uploaded.
            let package = asset(&file)?;
            let checksums = asset(&format!("{file}.sha256")).or_else(|| asset("SHA256SUMS"))?;
            Some(Release {
                page: format!("https://github.com/{REPO}/releases/tag/{tag}"),
                url: package.browser_download_url.clone(),
                checksums: checksums.browser_download_url.clone(),
                digest: package.digest.clone(),
                file,
                version,
            })
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

fn download_host(host: &str) -> bool {
    [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
    ]
    .iter()
    .any(|known| host.eq_ignore_ascii_case(known))
}

/// Download the package of `release` and check it against its SHA-256.
/// `progress` gets the percentage.
pub fn download(release: &Release, mut progress: impl FnMut(u8)) -> Result<Vec<u8>> {
    let package = http::download_with_progress_trusted(
        &release.url,
        MAX_DOWNLOAD,
        download_host,
        &mut |got, total| {
            if let Some(total) = total.filter(|&total| total > 0) {
                progress((got * 100 / total).min(100) as u8);
            }
        },
    )?;
    let sums = http::download_trusted(&release.checksums, download_host)?;
    verify(
        &package,
        &release.file,
        &String::from_utf8_lossy(&sums),
        release.digest.as_deref(),
    )?;
    Ok(package)
}

pub fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn verify(package: &[u8], file: &str, sums: &str, digest: Option<&str>) -> Result<()> {
    let actual = sha256(package);
    let published = sums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (stored_name(name) == stored_name(file)).then_some(hash)
    });
    ensure!(
        published.is_some_and(|hash| hash.eq_ignore_ascii_case(&actual))
            && digest
                .and_then(|digest| digest.strip_prefix("sha256:"))
                .is_none_or(|hash| hash.eq_ignore_ascii_case(&actual)),
        "{}",
        tr(
            "La descarga no coincide con su SHA-256",
            "The download doesn't match its SHA-256"
        )
    );
    Ok(())
}

pub enum Phase<T> {
    /// Nothing newer, or not looked up yet.
    Idle,
    Available,
    Downloading(u8),
    /// Downloaded and checked: waits until nothing is being streamed or recorded.
    Ready(T),
    Failed(String),
}

enum Message<T> {
    Checked(Result<Option<Release>>),
    Progress(u8),
    Prepared(Result<T>),
}

type Find = fn(&Version) -> Result<Option<Release>>;

/// What the update button shows and does. The window calls [`Updater::tick`]
/// from a timer. Network and disk work happen in other threads.
pub struct Updater<T> {
    pub release: Option<Release>,
    pub phase: Phase<T>,
    current: Version,
    find: Find,
    checking: bool,
    next_check: Option<Instant>,
    tx: Sender<Message<T>>,
    rx: Receiver<Message<T>>,
}

impl<T: Send + 'static> Updater<T> {
    /// `MIDULIVE_UPDATE_FROM=0.1.0-beta.1` rehearses an update from that
    /// version. `MIDULIVE_NO_UPDATE_CHECK=1` never contacts GitHub.
    pub fn new(find: Find) -> Self {
        let current = std::env::var("MIDULIVE_UPDATE_FROM")
            .ok()
            .and_then(|version| Version::parse(&version))
            .unwrap_or_else(Version::current);
        let off = cfg!(test) || std::env::var_os("MIDULIVE_NO_UPDATE_CHECK").is_some();
        Self::with(current, find, (!off).then(|| Instant::now() + FIRST_CHECK))
    }

    fn with(current: Version, find: Find, next_check: Option<Instant>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            release: None,
            phase: Phase::Idle,
            current,
            find,
            checking: false,
            next_check,
            tx,
            rx,
        }
    }

    fn spawn(&self, work: impl FnOnce(&Sender<Message<T>>) + Send + 'static) -> Result<()> {
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("midulive-update".into())
            .spawn(move || work(&tx))?;
        Ok(())
    }

    fn check(&mut self) {
        let (current, find) = (self.current.clone(), self.find);
        self.next_check = Some(Instant::now() + CHECK_EVERY);
        self.checking = self
            .spawn(move |tx| {
                let _ = tx.send(Message::Checked(find(&current)));
            })
            .is_ok();
    }

    /// Look for a version when it is time, and read what the threads have done.
    /// True when the button has to change.
    pub fn tick(&mut self) -> bool {
        if !self.checking && self.next_check.is_some_and(|at| Instant::now() >= at) {
            self.check();
        }
        let mut changed = false;
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Checked(result) => {
                    self.checking = false;
                    match result {
                        // A download keeps the version it started with.
                        Ok(Some(release))
                            if !matches!(self.phase, Phase::Downloading(_) | Phase::Ready(_))
                                && self.release.as_ref() != Some(&release) =>
                        {
                            log::info!("Midulive {} is available", release.version);
                            self.release = Some(release);
                            self.phase = Phase::Available;
                            changed = true;
                        }
                        Ok(_) => {}
                        Err(_) => {
                            log::warn!("Could not look for a new version");
                            self.next_check = Some(Instant::now() + CHECK_AFTER_FAILURE);
                        }
                    }
                }
                Message::Progress(percent) => {
                    if let Phase::Downloading(shown) = &mut self.phase {
                        *shown = percent;
                        changed = true;
                    }
                }
                Message::Prepared(Ok(ready)) => {
                    self.phase = Phase::Ready(ready);
                    changed = true;
                }
                Message::Prepared(Err(error)) => {
                    self.fail(&error);
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn fail(&mut self, error: &anyhow::Error) {
        log::warn!("Could not update Midulive: {error:#}");
        self.phase = Phase::Failed(format!("{error:#}"));
    }

    /// Download the new version and `prepare` it, outside of the UI thread.
    pub fn download(&mut self, prepare: impl FnOnce(&Release, Vec<u8>) -> Result<T> + Send + 'static) {
        let Some(release) = self.release.clone() else {
            return;
        };
        if !matches!(self.phase, Phase::Available | Phase::Failed(_)) {
            return;
        }
        self.phase = Phase::Downloading(0);
        let spawned = self.spawn(move |tx| {
            let mut shown = 0;
            let result = download(&release, |percent| {
                if percent != shown {
                    shown = percent;
                    let _ = tx.send(Message::Progress(percent));
                }
            })
            .and_then(|package| prepare(&release, package));
            let _ = tx.send(Message::Prepared(result));
        });
        if let Err(error) = spawned {
            self.fail(&error);
        }
    }

    /// The text of the button, or `None` to hide it.
    pub fn label(&self) -> Option<String> {
        let version = &self.release.as_ref()?.version;
        Some(match &self.phase {
            Phase::Idle => return None,
            Phase::Available => trf!("Actualizar a {version}", "Update to {version}"),
            // Checked and put in place by `prepare`.
            Phase::Downloading(100) => tr("Instalando…", "Installing…").into(),
            Phase::Downloading(percent) => {
                trf!("Descargando… {percent} %", "Downloading… {percent}%")
            }
            Phase::Ready(_) => tr("Reiniciar para actualizar", "Restart to update").into(),
            Phase::Failed(_) => tr("Reintentar actualización", "Retry the update").into(),
        })
    }
}

#[cfg(test)]
impl Release {
    /// A release that cannot be downloaded.
    pub fn sample(version: &str) -> Self {
        Self {
            version: Version::parse(version).unwrap(),
            page: "https://localhost:1/page".into(),
            file: "midulive".into(),
            url: "https://localhost:1/none".into(),
            checksums: "https://localhost:1/none".into(),
            digest: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn published(tag: &str, files: &[&str]) -> Published {
        Published {
            tag_name: tag.into(),
            draft: false,
            prerelease: tag.contains("beta"),
            assets: files
                .iter()
                .map(|name| Asset {
                    name: name.to_string(),
                    browser_download_url: format!("https://github.com/{REPO}/releases/download/{tag}/{name}"),
                    digest: None,
                })
                .collect(),
        }
    }

    fn zip(version: &Version) -> String {
        format!("Midulive-{version}-windows-x64.zip")
    }

    fn offered(releases: Vec<Published>, current: &str) -> Option<String> {
        newest(releases, &v(current), "windows-v", &zip).map(|r| r.version.to_string())
    }

    #[test]
    fn offers_the_newest_release_of_this_platform_with_its_package() {
        let release = |version: &str| {
            let zip = zip(&v(version));
            published(
                &format!("windows-v{version}"),
                &[zip.as_str(), &format!("{zip}.sha256")],
            )
        };
        let all = || {
            vec![
                published(
                    "v9.0.0",
                    &[
                        "Midulive-9.0.0-windows-x64.zip",
                        "Midulive-9.0.0-windows-x64.zip.sha256",
                    ],
                ),
                published("linux-v8.0.0", &["midulive-8.0.0-x86_64.tar.gz", "SHA256SUMS"]),
                release("0.7.0-beta.2"),
                release("0.7.0-beta.10"),
                release("0.7.0-beta.9"),
                // Still uploading its checksum.
                published(
                    "windows-v0.7.0-beta.11",
                    &["Midulive-0.7.0-beta.11-windows-x64.zip"],
                ),
            ]
        };
        assert_eq!(offered(all(), "0.7.0-beta.1").as_deref(), Some("0.7.0-beta.10"));
        assert_eq!(offered(all(), "0.7.0-beta.10"), None);
        assert_eq!(offered(all(), "0.6.0"), None, "a final version ignores betas");
        let mut elsewhere = release("0.7.0-beta.2");
        elsewhere.assets[0].browser_download_url = "https://github.com/other/repo/releases/download/x".into();
        assert_eq!(offered(vec![elsewhere], "0.7.0-beta.1"), None);
        let mut draft = release("0.7.0-beta.2");
        draft.draft = true;
        assert_eq!(offered(vec![draft], "0.7.0-beta.1"), None);
    }

    #[test]
    fn finds_packages_that_github_renamed() {
        let tag = "linux-v0.7.0-beta.2";
        let release = published(tag, &["midulive_0.7.0.beta.2_amd64.deb", "SHA256SUMS"]);
        let deb = |_: &Version| "midulive_0.7.0~beta.2_amd64.deb".to_string();
        let found = newest(vec![release], &v("0.7.0-beta.1"), "linux-v", &deb).unwrap();
        assert!(found.url.ends_with("/midulive_0.7.0.beta.2_amd64.deb"));
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!(
            "{}  other.deb\n{hash}  midulive_0.7.0~beta.2_amd64.deb\n",
            "0".repeat(64)
        );
        assert!(verify(b"abc", &found.file, &sums, None).is_ok());
    }

    #[test]
    fn a_package_must_match_every_published_hash() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{hash}  app.zip\n");
        let digest = format!("sha256:{hash}");
        assert!(verify(b"abc", "app.zip", &sums, None).is_ok());
        assert!(verify(b"abc", "app.zip", &format!("{hash} *app.zip"), Some(&digest)).is_ok());
        assert!(verify(b"abd", "app.zip", &sums, None).is_err());
        assert!(verify(b"abc", "app.zip", &sums, Some("sha256:00")).is_err());
        assert!(verify(b"abc", "other.zip", &sums, None).is_err());
        assert!(verify(b"abc", "app.zip", "", Some(&digest)).is_err());
    }

    fn wait(updater: &mut Updater<u8>, done: impl Fn(&Updater<u8>) -> bool) {
        let limit = Instant::now() + Duration::from_secs(5);
        while !done(updater) {
            assert!(Instant::now() < limit);
            updater.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_button_follows_the_update() {
        let find: Find = |current| {
            let tag = "windows-v0.7.0-beta.2";
            let files = [
                "Midulive-0.7.0-beta.2-windows-x64.zip",
                "Midulive-0.7.0-beta.2-windows-x64.zip.sha256",
            ];
            Ok(newest(vec![published(tag, &files)], current, "windows-v", &zip))
        };
        let mut updater = Updater::<u8>::with(v("0.7.0-beta.1"), find, Some(Instant::now()));
        assert!(updater.label().is_none());
        wait(&mut updater, |u| matches!(u.phase, Phase::Available));
        assert!(updater.label().unwrap().contains("0.7.0-beta.2"));
        updater.release = Some(Release::sample("0.7.0-beta.2"));
        updater.download(|_, _| Ok(1));
        assert!(matches!(updater.phase, Phase::Downloading(0)));
        updater.download(|_, _| panic!("already downloading"));
        wait(&mut updater, |u| matches!(u.phase, Phase::Failed(_)));
        updater.tx.send(Message::Prepared(Ok(7))).unwrap();
        assert!(updater.tick());
        assert!(matches!(updater.phase, Phase::Ready(7)));
        // A later check does not discard what is ready.
        updater.next_check = Some(Instant::now());
        updater.tick();
        wait(&mut updater, |u| !u.checking);
        assert!(matches!(updater.phase, Phase::Ready(7)));
        assert!(updater.next_check.unwrap() > Instant::now() + CHECK_EVERY / 2);
    }

    #[test]
    fn a_failed_check_tries_again_sooner_and_shows_nothing() {
        let mut updater = Updater::<u8>::with(v("0.7.0"), |_| bail!("offline"), Some(Instant::now()));
        updater.tick();
        wait(&mut updater, |u| !u.checking);
        assert!(updater.label().is_none());
        assert!(updater.next_check.unwrap() < Instant::now() + CHECK_EVERY / 2);
    }
}
