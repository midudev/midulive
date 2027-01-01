use crate::{
    config::Destination,
    endpoint::{MAX_KEY, MAX_SERVER},
    settings::{Encoder, Settings, Source, destination, directory},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io::{IsTerminal, Read},
};
use zeroize::Zeroizing;

pub const HELP: &str = "Midulive · Linux alpha

midulive                         Open the GTK studio
midulive --selftest [--output DIR]
midulive --record [--source portal|x11|camera|test] [--output DIR] [--seconds N]
midulive --destinations-stdin [--record] [capture options]

  --camera               Overlay the camera on a screen
  --camera-index N       Select /dev/videoN (default 0)
  --mic --system-audio   Enable these sources explicitly. Default is silence
  --height 720|1080      Default 1080, 16:9
  --fps 30|60            Default 60
  --kbps 500..30000      Default 6000
  --encoder auto|cpu|va|nvidia
  --destinations-stdin   Read up to three RTMPS server<TAB>key lines via a pipe
  --allow-rtmp           Also allow unencrypted RTMP for this session
  --seconds 1..86400     Otherwise stop with Ctrl+C

The self-test records 10 seconds locally with synthetic video and audio.";

fn destinations(input: impl Read, plain: bool) -> Result<Vec<Destination>> {
    // Cap the whole input, including delimiters, before splitting or allocating lines.
    const MAX: usize = 3 * (MAX_SERVER + MAX_KEY + 3);
    let mut data = Zeroizing::new(Vec::with_capacity(MAX + 1));
    input.take((MAX + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= MAX, "Destination list too large");
    let mut list = Vec::new();
    for line in std::str::from_utf8(&data).context("Expected UTF-8")?.lines() {
        ensure!(list.len() < 3, "At most three destinations");
        let (server, key) = line.split_once('\t').context("Expected server<TAB>key")?;
        list.push(destination(server, key, plain)?);
    }
    ensure!(!list.is_empty(), "Missing destinations");
    Ok(list)
}

pub fn parse(args: Vec<OsString>) -> Result<Settings> {
    let mut args = args.iter().map(|arg| arg.to_str().context("Expected UTF-8"));
    let mut s = Settings::default();
    let mut output = None;
    let (mut record, mut stream, mut plain, mut explicit) = (false, false, false, false);
    while let Some(flag) = args.next() {
        let mut value = || args.next().context("Missing option value")?;
        match flag? {
            "--selftest" => s.diagnostic = true,
            "--record" => record = true,
            "--output" => output = Some(value()?.to_owned()),
            "--seconds" => s.seconds = Some(value()?.parse()?),
            "--height" => s.height = value()?.parse()?,
            "--fps" => s.fps = value()?.parse()?,
            "--kbps" => s.kbps = value()?.parse()?,
            "--source" => {
                explicit = true;
                s.source = match value()? {
                    "portal" => Source::Portal,
                    "x11" => Source::X11,
                    "test" => Source::Test,
                    "camera" => Source::Camera,
                    _ => bail!("Unknown source"),
                };
            }
            "--camera" => s.overlay = true,
            "--camera-index" => s.camera = value()?.parse()?,
            "--mic" => s.mic = true,
            "--system-audio" => s.system = true,
            "--encoder" => {
                s.encoder = match value()? {
                    "auto" => Encoder::Auto,
                    "cpu" => Encoder::Cpu,
                    "nvidia" => Encoder::Nvidia,
                    "va" => Encoder::Va,
                    _ => bail!("Unknown encoder"),
                }
            }
            "--destinations-stdin" => stream = true,
            "--allow-rtmp" => plain = true,
            _ => bail!("Unknown option. See --help"),
        }
    }
    if s.diagnostic {
        ensure!(
            !stream && !explicit && s.seconds.is_none(),
            "Incompatible self-test options"
        );
        s.source = Source::Test;
        s.seconds = Some(10);
        record = true;
    }
    ensure!(record || stream, "Select --record or --destinations-stdin");
    ensure!(output.is_none() || record, "--output needs --record");
    if record {
        s.directory = Some(match output {
            Some(path) => path,
            None => directory(s.diagnostic)?,
        });
    }
    s.validate()?;
    if stream {
        ensure!(
            !std::io::stdin().is_terminal(),
            "Supply destinations using a pipe"
        );
        s.destinations = destinations(std::io::stdin().lock(), plain)?;
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_secret_input_and_explicit_plaintext_consent() {
        let private = "rtmp://localhost/private\tprivate-key\n";
        let e = destinations(private.as_bytes(), false).unwrap_err();
        assert!(!format!("{e:#}").contains("private"));
        assert_eq!(destinations(private.as_bytes(), true).unwrap().len(), 1);
        assert!(destinations(private.repeat(4).as_bytes(), true).is_err());
        assert!(destinations(vec![0; 32000].as_slice(), false).is_err());
        assert!(destinations(b"rtmps://server.com/live\tkey\r\n".as_slice(), false).is_ok());
    }
    #[test]
    fn diagnostics_cannot_enable_devices_or_network() {
        for extra in [
            "--mic",
            "--camera",
            "--system-audio",
            "--destinations-stdin",
            "--source portal",
            "--window 0",
        ] {
            let args = format!("--selftest --output /tmp {extra}");
            assert!(parse(args.split_whitespace().map(Into::into).collect()).is_err());
        }
    }
}
