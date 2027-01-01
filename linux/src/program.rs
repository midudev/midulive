//! Encoding and delivery. Streaming and recording start and stop on their own
//! over one shared encode, which only exists while one of them needs it.
use crate::{
    config::Destination,
    engine::{governor::ADAPT_INTERVAL, output::DestState, outputs::Outputs, recorder::Recording},
    graph::{H264_END, NEXT, aac_end},
    i18n::tr,
    scene::Video,
    session::{Media, bus_messages},
    settings::Encoder,
    stage::{Stage, Tap, parse, raw_caps},
};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use gst::prelude::*;
use gst_app::AppSrc;
use parking_lot::Mutex;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

pub enum Command {
    Stream(Vec<Destination>),
    StopStream,
    Record(String),
    StopRecord,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Viewer {
    pub name: String,
    pub state: DestState,
    pub kbps: u32,
    pub dropped: u64,
}

/// What the interface shows. Written by the output thread, read at leisure.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub live_since: Option<Instant>,
    pub recording_since: Option<Instant>,
    /// Preparing the encoder or closing files.
    pub busy: bool,
    pub receivers: Vec<Viewer>,
    pub encoder: Option<Encoder>,
    pub kbps: u32,
    pub fps: f64,
    /// Frames the encoder or the disk had no time for.
    pub dropped: u64,
    pub saved: Option<PathBuf>,
    pub error: Option<String>,
}

impl Snapshot {
    pub fn active(&self) -> bool {
        self.busy || self.live_since.is_some() || self.recording_since.is_some()
    }
}

pub struct Program {
    commands: Sender<Command>,
    pub shared: Arc<Mutex<Snapshot>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Program {
    pub fn start(stage: Arc<Mutex<Option<Arc<Stage>>>>) -> Result<Self> {
        let (commands, receiver) = crossbeam_channel::unbounded();
        let shared: Arc<Mutex<Snapshot>> = Arc::default();
        let worker = Worker {
            stage,
            shared: shared.clone(),
            encode: None,
        };
        let thread = std::thread::Builder::new()
            .name("midulive-output".into())
            .spawn(move || worker.run(&receiver))?;
        Ok(Self {
            commands,
            shared,
            thread: Some(thread),
        })
    }

    pub fn send(&self, command: Command) {
        if matches!(command, Command::Stream(_) | Command::Record(_)) {
            let mut shared = self.shared.lock();
            shared.busy = true;
            shared.error = None;
        }
        let _ = self.commands.send(command);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().clone()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        // Finish the file that is being written before the process ends.
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Encode {
    pipeline: gst::Pipeline,
    tap: Arc<Tap>,
    media: Media,
    encoder: Encoder,
    stage: Arc<Stage>,
    /// Outputs asked for before the codecs had negotiated.
    pending: Vec<Command>,
    opened: bool,
    started: Instant,
    progress: Instant,
    adapted: Instant,
    measured: (Instant, u64),
}

struct Worker {
    stage: Arc<Mutex<Option<Arc<Stage>>>>,
    shared: Arc<Mutex<Snapshot>>,
    encode: Option<Encode>,
}

fn build(video: &Video, encoder: Encoder) -> Result<(gst::Pipeline, AppSrc, AppSrc)> {
    let info = video.info();
    let pipeline = parse(&format!(
        "appsrc name=raw_video is-live=true format=time ! {NEXT} ! {} ! {H264_END} async=false \
         appsrc name=raw_audio is-live=true format=time ! {} async=false",
        encoder.description(&info),
        aac_end()?
    ))?;
    let (picture, sound) = raw_caps(video);
    let source = |name: &str, caps: gst::Caps| -> Result<AppSrc> {
        let source = pipeline
            .by_name(name)
            .and_then(|el| el.downcast::<AppSrc>().ok())
            .context("Missing encoder input")?;
        source.set_caps(Some(&caps));
        Ok(source)
    };
    let (picture, sound) = (source("raw_video", picture)?, source("raw_audio", sound)?);
    if pipeline.set_state(gst::State::Playing).is_err() {
        let bus = pipeline.bus().context("Missing GStreamer bus")?;
        let detail = bus_messages(&bus)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        let _ = pipeline.set_state(gst::State::Null);
        anyhow::bail!("Could not start {} {detail}", encoder.plugin());
    }
    Ok((pipeline, picture, sound))
}

fn open(outputs: &mut Outputs, command: Command, error: &mut Option<String>) {
    let result = match command {
        Command::Stream(destinations) => outputs.publish(&destinations),
        Command::Record(directory) => outputs.record(&directory),
        _ => Ok(()),
    };
    if let Err(e) = result {
        *error = Some(format!("{e:#}"));
    }
}

impl Encode {
    fn new(stage: Arc<Stage>) -> Result<Self> {
        let video = &stage.video();
        let encoder = video.encoder.resolve(&video.info())?;
        let (pipeline, picture, sound) = build(video, encoder)?;
        let media = Media::new(&pipeline, video.info(), video.adaptive)?;
        let tap = Arc::new(Tap::new(picture, sound));
        stage.set_tap(Some(tap.clone()));
        let now = Instant::now();
        Ok(Self {
            pipeline,
            tap,
            media,
            encoder,
            stage,
            pending: Vec::new(),
            opened: false,
            started: now,
            progress: now,
            adapted: now,
            measured: (now, 0),
        })
    }

    /// Hardware encoders can disappear in the middle of a broadcast: a driver
    /// reset, or another program taking the last session. Continue on the CPU
    /// with the same connections and the same file.
    fn fall_back(&mut self) -> Result<()> {
        ensure!(self.encoder != Encoder::Cpu, "The encoder stopped");
        let (pipeline, picture, sound) = build(&self.stage.video(), Encoder::Cpu)?;
        let tap = Arc::new(self.tap.resume(picture, sound));
        self.stage.set_tap(Some(tap.clone()));
        let old = std::mem::replace(&mut self.pipeline, pipeline);
        let _ = old.set_state(gst::State::Null);
        self.media.resume(&self.pipeline)?;
        self.tap = tap;
        self.encoder = Encoder::Cpu;
        self.progress = Instant::now();
        Ok(())
    }

    /// Returns whether a packet was delivered.
    fn pump(&mut self, error: &mut Option<String>) -> Result<bool> {
        let bus = self.pipeline.bus().context("Missing GStreamer bus")?;
        bus_messages(&bus)?;
        if self.adapted.elapsed() >= ADAPT_INTERVAL {
            self.media.adapt(Instant::now());
            self.adapted = Instant::now();
        }
        let (pending, opened) = (&mut self.pending, &mut self.opened);
        let moved = self.media.pump(None, |outputs| {
            *opened = true;
            for command in pending.drain(..) {
                open(outputs, command, error);
            }
            Ok(())
        })?;
        if moved {
            self.progress = Instant::now();
        }
        ensure!(
            self.progress.elapsed() < Duration::from_secs(10),
            "No frames encoded for 10 seconds"
        );
        Ok(moved)
    }

    fn request(&mut self, command: Command, error: &mut Option<String>) {
        if self.opened {
            open(&mut self.media.outputs, command, error);
        } else {
            self.pending.push(command);
        }
    }

    fn idle(&self) -> bool {
        self.pending.is_empty() && self.media.outputs.live.is_none() && self.media.outputs.file.is_none()
    }

    /// Let the last frames out, then close connections and files.
    fn finish(mut self, drain: bool) -> Option<Recording> {
        self.stage.set_tap(None);
        if drain && self.opened {
            let _ = self.tap.video.end_of_stream();
            let _ = self.tap.audio.end_of_stream();
            let limit = Instant::now() + Duration::from_secs(5);
            while !self.media.ended() && Instant::now() < limit {
                if self.media.pump(None, |_| Ok(())).is_err() {
                    break;
                }
            }
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        self.media.outputs.finish()
    }
}

impl Worker {
    fn run(mut self, commands: &Receiver<Command>) {
        let mut error = None;
        loop {
            let command = if self.encode.is_some() {
                match commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                }
            } else {
                match commands.recv_timeout(Duration::from_secs(60)) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            };
            match command {
                Some(Command::Quit) => break,
                Some(command) => self.handle(command, &mut error),
                None => {}
            }
            self.pump(&mut error);
            self.report(&mut error);
        }
        self.close(true, &mut error);
        self.report(&mut error);
    }

    fn handle(&mut self, command: Command, error: &mut Option<String>) {
        match command {
            command @ (Command::Stream(_) | Command::Record(_)) => {
                if self.encode.is_none() {
                    let stage = self.stage.lock().clone();
                    match stage.context("Nothing on the canvas").and_then(Encode::new) {
                        Ok(encode) => self.encode = Some(encode),
                        Err(e) => {
                            *error = Some(format!("{e:#}"));
                            return;
                        }
                    }
                }
                if let Some(encode) = &mut self.encode {
                    encode.request(command, error);
                }
            }
            Command::StopStream => {
                if let Some(encode) = &mut self.encode {
                    encode.pending.retain(|c| !matches!(c, Command::Stream(_)));
                    if encode.media.outputs.file.is_some() {
                        encode.media.outputs.stop_stream();
                    } else {
                        self.close(true, error);
                    }
                }
            }
            Command::StopRecord => {
                if let Some(encode) = &mut self.encode {
                    encode.pending.retain(|c| !matches!(c, Command::Record(_)));
                    if encode.media.outputs.live.is_some() {
                        // The sound of the last frame is still on its way.
                        let now = encode.media.position().mseconds() as u32;
                        let file = encode.media.outputs.detach_file(now);
                        self.saved(file, error);
                    } else {
                        self.close(true, error);
                    }
                }
            }
            Command::Quit => {}
        }
        if self.encode.as_ref().is_some_and(Encode::idle) {
            self.close(true, error);
        }
    }

    fn saved(&self, recording: Option<Recording>, error: &mut Option<String>) {
        if let Some(recording) = recording {
            if let Some(e) = recording.error() {
                *error = Some(e);
            }
            self.shared.lock().saved = Some(recording.path.clone());
        }
    }

    fn close(&mut self, drain: bool, error: &mut Option<String>) {
        if let Some(encode) = self.encode.take() {
            {
                let mut shared = self.shared.lock();
                shared.busy = true;
            }
            let recording = encode.finish(drain);
            self.saved(recording, error);
        }
    }

    fn pump(&mut self, error: &mut Option<String>) {
        let Some(encode) = &mut self.encode else {
            return;
        };
        let Err(failure) = encode.pump(error) else {
            return;
        };
        log::error!("{} stopped: {failure:#}", encode.encoder.plugin());
        if encode.fall_back().is_ok() {
            *error = Some(
                tr(
                    "El codificador de la GPU falló. Se continúa con la CPU",
                    "The GPU encoder failed. Continuing on the CPU",
                )
                .to_owned(),
            );
        } else {
            self.close(false, error);
            *error = Some(format!("{failure:#}"));
        }
    }

    fn report(&mut self, error: &mut Option<String>) {
        let mut shared = self.shared.lock();
        if let Some(e) = error.take() {
            shared.error = Some(e);
        }
        let Some(encode) = &mut self.encode else {
            *shared = Snapshot {
                saved: shared.saved.take(),
                error: shared.error.take(),
                ..Snapshot::default()
            };
            return;
        };
        let since = |on: bool, old: Option<Instant>| on.then(|| old.unwrap_or_else(Instant::now));
        let outputs = &encode.media.outputs;
        shared.live_since = since(outputs.live.is_some(), shared.live_since);
        shared.recording_since = since(outputs.file.is_some(), shared.recording_since);
        shared.busy = !encode.opened;
        shared.encoder = Some(encode.encoder);
        // The rest changes slowly and locks each connection.
        let (then, frames) = encode.measured;
        if then.elapsed() < Duration::from_millis(500) && encode.started != then {
            return;
        }
        let now = encode.media.frames();
        shared.fps = (now - frames) as f64 / then.elapsed().as_secs_f64().max(0.001);
        encode.measured = (Instant::now(), now);
        shared.kbps = encode.media.bitrate();
        shared.dropped = encode.tap.dropped.load(Ordering::Relaxed);
        if let Some((_, file)) = &outputs.file {
            shared.dropped += file.dropped_packets();
            if let Some(e) = file.error() {
                shared.error = Some(e);
            }
        }
        shared.receivers = outputs
            .live
            .iter()
            .flat_map(|live| live.statuses())
            .map(|status| Viewer {
                name: status.name.clone(),
                state: status.state(),
                kbps: status.kbps.load(Ordering::Relaxed),
                dropped: status.dropped_frames.load(Ordering::Relaxed),
            })
            .collect();
    }
}

/// A GPU encoder that dies mid-broadcast, without needing a GPU.
#[test]
fn losing_the_encoder_keeps_the_same_file_and_timeline() -> Result<()> {
    use crate::stage::Timebase;
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let video = Video {
        height: 720,
        fps: 30,
        encoder: Encoder::Cpu,
        ..Video::default()
    };
    let stage = Arc::new(Stage::new(&video, Timebase::start())?);
    stage.play()?;
    let mut encode = Encode::new(stage)?;
    let mut error = None;
    encode.request(
        Command::Record(dir.path().to_str().unwrap().to_owned()),
        &mut error,
    );
    let run = |encode: &mut Encode, error: &mut Option<String>, frames: u64| -> Result<()> {
        let start = Instant::now();
        while encode.media.frames() < frames {
            ensure!(start.elapsed() < Duration::from_secs(8), "Encoder stalled");
            encode.pump(error)?;
        }
        Ok(())
    };
    run(&mut encode, &mut error, 30)?;
    encode.encoder = Encoder::Va;
    gst::element_error!(
        encode.pipeline.by_name("encoder").unwrap(),
        gst::LibraryError::Encode,
        ["Simulated driver reset"]
    );
    ensure!(
        run(&mut encode, &mut error, 200).is_err(),
        "The failure went unnoticed"
    );
    let before = encode.media.frames();
    encode.fall_back()?;
    assert_eq!(encode.encoder, Encoder::Cpu);
    run(&mut encode, &mut error, before + 30)?;
    // Only once. A failing CPU encoder has no replacement.
    assert!(encode.fall_back().is_err());
    let position = encode.media.position();
    let recording = encode.finish(true).context("No recording")?;
    assert_eq!(
        (recording.error(), recording.dropped_packets(), error),
        (None, 0, None)
    );
    let data = std::fs::read(&recording.path)?;
    assert!(data.windows(4).any(|tag| tag == b"moov"));
    // The gap lasts as long as the replacement took. Time itself never jumps.
    assert!(
        position.mseconds() >= 1900 && position.mseconds() < 8000,
        "{position}"
    );
    Ok(())
}
