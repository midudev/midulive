use crate::{
    config::{Destination, Platform},
    endpoint,
    engine::flv::StreamInfo,
    i18n::tr,
};
use anyhow::{Context, Result, ensure};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Portal,
    X11,
    Camera,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoder {
    Auto,
    Cpu,
    Va,
    Nvidia,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoPath {
    Queued,
    Composited,
    #[cfg(test)]
    Serial,
}

pub struct Settings {
    pub source: Source,
    pub overlay: bool,
    pub camera: u8,
    pub mic: bool,
    pub system: bool,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub encoder: Encoder,
    pub seconds: Option<u32>,
    pub directory: Option<String>,
    pub destinations: Vec<Destination>,
    pub diagnostic: bool,
    #[cfg(test)]
    pub offline: bool,
    #[cfg(test)]
    pub path: VideoPath,
    #[cfg(test)]
    pub simulate_desktop: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            source: Source::Portal,
            overlay: false,
            camera: 0,
            mic: false,
            system: false,
            height: 1080,
            fps: 60,
            kbps: 6000,
            encoder: Encoder::Auto,
            seconds: None,
            directory: None,
            destinations: Vec::new(),
            diagnostic: false,
            #[cfg(test)]
            offline: false,
            #[cfg(test)]
            path: VideoPath::Queued,
            #[cfg(test)]
            simulate_desktop: false,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.fps, 30 | 60)
                && matches!(self.height, 720 | 1080)
                && (500..=30_000).contains(&self.kbps),
            "Invalid video settings"
        );
        ensure!(
            self.seconds.is_none_or(|s| (1..=86400).contains(&s)),
            "Duration must be 1–86400 seconds"
        );
        ensure!(
            !self.overlay || matches!(self.source, Source::Portal | Source::X11),
            "Camera overlay needs a screen"
        );
        ensure!(
            self.directory
                .as_ref()
                .is_none_or(|d| !d.is_empty() && !d.chars().any(char::is_control)),
            "Invalid recording directory"
        );
        ensure!(self.destinations.len() <= 3, "At most three destinations");
        for dest in &self.destinations {
            endpoint::validate(&dest.server, &dest.key)?;
        }
        ensure!(
            !self.diagnostic
                || (self.source == Source::Test
                    && !self.mic
                    && !self.system
                    && !self.overlay
                    && self.destinations.is_empty()
                    && self.directory.is_some()
                    && self.seconds.is_some()),
            "Self-test uses synthetic sources and a local recording only"
        );
        Ok(())
    }

    pub fn info(&self) -> StreamInfo {
        StreamInfo {
            width: self.height / 9 * 16,
            height: self.height,
            fps: self.fps,
            video_kbps: self.kbps,
            audio_kbps: 160,
            hevc: false,
        }
    }

    pub fn recording_or_live(&self) -> bool {
        self.directory.is_some() || !self.destinations.is_empty()
    }

    pub fn video_path(&self) -> VideoPath {
        if self.overlay {
            return VideoPath::Composited;
        }
        #[cfg(test)]
        return self.path;
        #[cfg(not(test))]
        VideoPath::Queued
    }

    pub fn realtime(&self) -> bool {
        #[cfg(test)]
        return !self.offline;
        #[cfg(not(test))]
        true
    }
}

pub fn directory(diagnostic: bool) -> Result<String> {
    let mut path = dirs::video_dir()
        .or_else(dirs::home_dir)
        .context("Videos directory unavailable")?
        .join("Midulive");
    if diagnostic {
        path.push("Diagnostics");
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Videos directory must be UTF-8"))
}

pub fn destination(server: &str, key: &str, allow_plain: bool) -> Result<Destination> {
    let url = endpoint::validate(server, key)?;
    ensure!(
        url.tls || allow_plain,
        "{}",
        tr(
            "Elige RTMPS o autoriza RTMP sin cifrar",
            "Use RTMPS or explicitly allow unencrypted RTMP"
        )
    );
    let mut destination = Destination::new(Platform::Custom);
    destination.name = format!("{}:{}", url.host, url.port);
    destination.enabled = true;
    destination.server = server.to_owned();
    destination.key = key.to_owned();
    Ok(destination)
}
