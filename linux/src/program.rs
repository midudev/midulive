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
    /// The outputs have stopped and their last data is being written.
    pub finishing: bool,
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
    /// Whoever replaces the canvas holds `changing` until the new one is in
    /// place, so that no output starts on a canvas that is being abandoned.
    pub fn start(stage: Arc<Mutex<Option<Arc<Stage>>>>, changing: Arc<Mutex<()>>) -> Result<Self> {
        let (commands, receiver) = crossbeam_channel::unbounded();
        let shared: Arc<Mutex<Snapshot>> = Arc::default();
        let worker = Worker {
            stage,
            changing,
            shared: shared.clone(),
            encode: None,
            closing: None,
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
        // Queued under the lock. The output thread clears `busy` under it too,
        // and only when nothing is waiting.
        let mut shared = self.shared.lock();
        if matches!(command, Command::Stream(_) | Command::Record(_)) {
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
    changing: Arc<Mutex<()>>,
    shared: Arc<Mutex<Snapshot>>,
    encode: Option<Encode>,
    /// A file that is being completed while the broadcast goes on.
    closing: Option<Recording>,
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
        // A driver that hangs may never let go of its encoder.
        let _ = std::thread::Builder::new()
            .name("midulive-encoder".into())
            .spawn(move || old.set_state(gst::State::Null));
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
        if let Command::Stream(destinations) = &command {
            self.media.limit = Destination::bitrate_target(u32::MAX, None, destinations);
        }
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
        if drain && self.opened {
            self.tap.close();
            let start = Instant::now();
            let mut waiting = true;
            while !self.media.ended() && start.elapsed() < Duration::from_secs(5) {
                // Only a canvas that has failed delivers no sound.
                if waiting && start.elapsed() > Duration::from_millis(500) {
                    let _ = self.tap.audio.end_of_stream();
                    waiting = false;
                }
                if self.media.pump(None, |_| Ok(())).is_err() {
                    break;
                }
            }
        }
        self.stage.set_tap(None);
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
            self.report(commands, &mut error);
        }
        self.close(true, &mut error);
        self.report(commands, &mut error);
    }

    fn handle(&mut self, command: Command, error: &mut Option<String>) {
        match command {
            command @ (Command::Stream(_) | Command::Record(_)) => {
                if self.encode.is_none() {
                    let stage = {
                        let _settled = self.changing.lock();
                        self.stage.lock().clone()
                    };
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
                        encode.media.limit = u32::MAX;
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
                        self.saved(file.as_ref(), error);
                        self.closing = file;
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

    fn saved(&self, recording: Option<&Recording>, error: &mut Option<String>) {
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
                shared.finishing = true;
                shared.live_since = None;
                shared.recording_since = None;
                shared.receivers.clear();
            }
            let recording = encode.finish(drain);
            self.saved(recording.as_ref(), error);
            self.check_closing(error);
            self.closing = None;
        }
    }

    /// The end of a file is written after the recording has stopped.
    fn check_closing(&mut self, error: &mut Option<String>) {
        if let Some(e) = self.closing.as_ref().and_then(Recording::error) {
            *error = Some(e);
            self.closing = None;
        }
    }

    fn pump(&mut self, error: &mut Option<String>) {
        let Some(encode) = &mut self.encode else {
            return;
        };
        let Err(failure) = encode.pump(error) else {
            let file = encode.media.outputs.file.as_ref();
            if file.is_some_and(|(_, file)| file.error().is_some()) {
                // A full disk. Only the recording ends.
                self.handle(Command::StopRecord, error);
            }
            self.check_closing(error);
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

    fn report(&mut self, commands: &Receiver<Command>, error: &mut Option<String>) {
        let mut shared = self.shared.lock();
        let waiting = !commands.is_empty();
        if let Some(e) = error.take() {
            shared.error = Some(e);
        }
        let Some(encode) = &mut self.encode else {
            *shared = Snapshot {
                busy: waiting,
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
        shared.busy = waiting || !encode.opened;
        shared.finishing = false;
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
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let video = Video {
        height: 720,
        fps: 30,
        encoder: Encoder::Cpu,
        ..Video::default()
    };
    let stage = Arc::new(Stage::new(&video)?);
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

/// A broadcast that starts with a title alone, gets its camera and microphone
/// later and then loses the camera for a while.
#[test]
fn sources_come_and_go_during_a_recording() -> Result<()> {
    use crate::stage::{Port, Timebase};
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let stage = Arc::new(Stage::new(&Video {
        height: 720,
        fps: 30,
        encoder: Encoder::Cpu,
        ..Video::default()
    })?);
    stage.play()?;
    let mut encode = Encode::new(stage.clone())?;
    let mut error = None;
    let record = Command::Record(dir.path().to_str().unwrap().to_owned());
    encode.request(record, &mut error);
    let time = Timebase::start();
    let (camera, mic) = (Arc::<Port>::default(), Arc::<Port>::default());
    let caps = |text: &str| text.parse::<gst::Caps>();
    let picture = gst::Sample::builder()
        .caps(&caps(
            "video/x-raw,format=NV12,width=320,height=180,framerate=30/1,colorimetry=bt709,chroma-site=mpeg2",
        )?)
        .buffer(&gst::Buffer::from_slice(vec![128u8; 320 * 180 * 3 / 2]))
        .build();
    let sound = caps("audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved")?;
    for frames in [30, 60, 90, 120, 150] {
        while encode.media.frames() < frames {
            encode.pump(&mut error)?;
        }
        if frames == 90 {
            stage.remove_picture(1);
        } else if frames == 30 || frames == 120 {
            stage.add_picture(1, &camera)?;
            camera.picture(picture.clone())?;
        } else if frames == 60 {
            stage.add_sound("microphone", &mic, 1.)?;
            let start = time.now();
            for i in 0..30 {
                let mut buffer = gst::Buffer::from_slice(0.25f32.to_le_bytes().repeat(960));
                let data = buffer.make_mut();
                data.set_pts(start + gst::ClockTime::from_mseconds(10) * i);
                data.set_duration(gst::ClockTime::from_mseconds(10));
                mic.sound(buffer, &sound, &time);
            }
        }
    }
    let recording = encode.finish(true).context("No recording")?;
    assert_eq!((recording.error(), error), (None, None));
    Ok(())
}

/// Somebody changes the resolution and starts recording right away.
#[test]
fn an_output_waits_for_the_canvas_that_is_being_replaced() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let canvas = |kbps: u32| -> Result<Arc<Stage>> {
        let video = Video {
            height: 720,
            fps: 30,
            kbps,
            encoder: Encoder::Cpu,
            ..Video::default()
        };
        let stage = Arc::new(Stage::new(&video)?);
        stage.play()?;
        Ok(stage)
    };
    let stage = Arc::new(Mutex::new(Some(canvas(1000)?)));
    let changing: Arc<Mutex<()>> = Arc::default();
    let program = Program::start(stage.clone(), changing.clone())?;
    {
        let _changing = changing.lock();
        program.send(Command::Record(dir.path().to_str().unwrap().to_owned()));
        std::thread::sleep(Duration::from_millis(300));
        let s = program.snapshot();
        assert!(s.busy && s.encoder.is_none() && s.recording_since.is_none());
        stage.lock().replace(canvas(3000)?);
    }
    let start = Instant::now();
    while program.snapshot().kbps == 0 {
        ensure!(start.elapsed() < Duration::from_secs(8), "Nothing was recorded");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(program.snapshot().kbps, 3000);
    Ok(())
}
