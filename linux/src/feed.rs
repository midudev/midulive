//! One thread and one pipeline per source. A failure stays here: the source
//! disappears from the canvas, and a device that comes back is opened again.
use crate::{
    desktop_cache, devices,
    engine::voice::VoiceChain,
    graph::LATEST,
    i18n::tr,
    portal::Grant,
    scene::{Input, Kind, Source},
    stage::{Port, Timebase, frames_mut, parse},
};
use anyhow::{Context, Result, bail, ensure};
use gst::prelude::*;
use gst_app::{AppSink, AppSinkCallbacks};
use parking_lot::Mutex;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(100);
/// A camera that delivers nothing for this long is opened again. USB devices
/// can hang without reporting any error.
const SILENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    /// Will try again on its own.
    Retrying(String),
    /// Needs the person: sharing ended or was never allowed.
    Ended(String),
}

pub struct Feed {
    pub port: Arc<Port>,
    stop: Arc<AtomicBool>,
    phase: Arc<Mutex<Phase>>,
    token: Arc<Mutex<Option<String>>>,
    voice: Arc<AtomicBool>,
}

struct Job {
    port: Arc<Port>,
    time: Timebase,
    stop: Arc<AtomicBool>,
    phase: Arc<Mutex<Phase>>,
    token: Arc<Mutex<Option<String>>>,
    voice: Arc<AtomicBool>,
    fps: u32,
    size: (u32, u32),
}

enum End {
    Stopped,
    /// A still picture was delivered. It stays on the canvas.
    Delivered,
    Revoked,
}

impl Drop for Feed {
    fn drop(&mut self) {
        // The thread closes the device on its own. Nobody waits for it.
        self.stop.store(true, Ordering::Release);
        self.port.hide();
    }
}

impl Feed {
    fn spawn(
        time: &Timebase,
        size: (u32, u32),
        fps: u32,
        token: Option<String>,
        voice: bool,
        retry: bool,
        attempt: impl Fn(&Job) -> Result<End> + Send + 'static,
    ) -> Result<Self> {
        let feed = Self {
            port: Arc::default(),
            stop: Arc::default(),
            phase: Arc::new(Mutex::new(Phase::Starting)),
            token: Arc::new(Mutex::new(token)),
            voice: Arc::new(AtomicBool::new(voice)),
        };
        let job = Job {
            port: feed.port.clone(),
            time: time.clone(),
            stop: feed.stop.clone(),
            phase: feed.phase.clone(),
            token: feed.token.clone(),
            voice: feed.voice.clone(),
            fps,
            size,
        };
        std::thread::Builder::new()
            .name("midulive-source".into())
            .spawn(move || job.run(retry, attempt))?;
        Ok(feed)
    }

    pub fn video(source: &Source, time: &Timebase, size: (u32, u32), fps: u32) -> Result<Self> {
        let kind = source.kind.clone();
        let retry = !matches!(kind, Kind::Screen | Kind::Image { .. });
        Self::spawn(time, size, fps, source.token.clone(), false, retry, move |job| {
            job.video(&kind)
        })
    }

    /// `monitor` records what a playback device plays.
    pub fn sound(input: &Input, monitor: bool, time: &Timebase) -> Result<Self> {
        let device = match (&input.device, monitor) {
            (Some(name), true) => Some(format!("{name}.monitor")),
            (None, true) => Some("@DEFAULT_MONITOR@".to_owned()),
            (name, false) => name.clone(),
        };
        Self::spawn(time, (0, 0), 0, None, input.voice, true, move |job| {
            job.sound(device.as_deref())
        })
    }

    pub fn phase(&self) -> Phase {
        self.phase.lock().clone()
    }

    pub fn token(&self) -> Option<String> {
        self.token.lock().clone()
    }

    pub fn set_voice(&self, on: bool) {
        self.voice.store(on, Ordering::Relaxed);
    }
}

impl Job {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn run(self, retry: bool, attempt: impl Fn(&Self) -> Result<End>) {
        let mut wait = Duration::from_secs(1);
        let mut logged = String::new();
        while !self.stopped() {
            *self.phase.lock() = Phase::Starting;
            let started = Instant::now();
            let result = attempt(&self);
            if matches!(result, Ok(End::Delivered)) {
                return;
            }
            self.port.hide();
            let message = match result {
                Ok(End::Stopped | End::Delivered) => return,
                Ok(End::Revoked) => {
                    *self.phase.lock() = Phase::Ended(tr("Se dejó de compartir", "Sharing ended").to_owned());
                    return;
                }
                Err(error) => format!("{error:#}"),
            };
            if self.stopped() {
                return;
            }
            // An unplugged camera fails the same way until it comes back.
            if message != logged {
                log::warn!("Source stopped: {message}");
                logged.clone_from(&message);
            }
            if !retry {
                *self.phase.lock() = Phase::Ended(message);
                return;
            }
            *self.phase.lock() = Phase::Retrying(message);
            if started.elapsed() > Duration::from_secs(20) {
                wait = Duration::from_secs(1);
            }
            let until = Instant::now() + wait;
            while Instant::now() < until && !self.stopped() {
                std::thread::sleep(POLL);
            }
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    }

    /// Keep the shape and never enlarge. The mixer places the result.
    fn fit(&self) -> String {
        let long = self.size.0.max(self.size.1);
        format!(
            "video/x-raw,format=NV12,width=[2,{long}],height=[2,{long}],pixel-aspect-ratio=1/1 ! appsink name=out sync=false async=false enable-last-sample=false max-buffers=1 drop=true wait-on-eos=false"
        )
    }

    fn video(&self, kind: &Kind) -> Result<End> {
        let (fit, fps) = (self.fit(), self.fps);
        let mut grant = None;
        let mut cache = None;
        let mut silence = None;
        let pipeline = match kind {
            Kind::Screen => {
                let token = self.token.lock().clone();
                let (granted, next) = Grant::request(&self.stop, Some(token.as_deref()))?;
                *self.token.lock() = next;
                let pipeline = parse(&format!(
                    "pipewiresrc name=screen keepalive-time=500 ! {LATEST} ! videoconvertscale n-threads=2 ! {fit}"
                ))?;
                granted.configure(&pipeline.by_name("screen").context("Missing screen source")?, fps)?;
                grant = Some(granted);
                pipeline
            }
            Kind::X11 => {
                let pipeline = parse(&format!(
                    "ximagesrc name=screen use-damage=true ! video/x-raw,framerate={fps}/1 ! {LATEST} ! videoconvertscale name=desktop_convert n-threads=2 ! {fit}"
                ))?;
                cache = Some(desktop_cache::install(&pipeline)?);
                pipeline
            }
            Kind::Camera { device } => {
                silence = Some(SILENCE);
                self.camera(device, &fit)?
            }
            Kind::Image { path } => {
                let pipeline = parse(&format!(
                    "filesrc name=file ! decodebin ! videoconvertscale ! {fit}"
                ))?;
                let path = path.to_str().context("Invalid image path")?;
                pipeline
                    .by_name("file")
                    .context("Missing image source")?
                    .set_property("location", path);
                pipeline
            }
            Kind::Test => parse(&format!(
                "videotestsrc is-live=true pattern=ball ! video/x-raw,format=NV12,width=1280,height=720,framerate={fps}/1 ! videoconvertscale ! {fit}"
            ))?,
            #[cfg(test)]
            Kind::Noise => parse(&format!(
                "videotestsrc is-live=true pattern=snow ! video/x-raw,format=NV12,width=1280,height=720,framerate={fps}/1 ! videoconvertscale ! {fit}"
            ))?,
            Kind::Text { .. } => bail!("Text has no pipeline"),
        };
        let seen = Arc::new(AtomicU64::new(0));
        let (port, time, count, phase) = (
            self.port.clone(),
            self.time.clone(),
            seen.clone(),
            self.phase.clone(),
        );
        end(&pipeline)?.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    port.picture(sample, &time)
                        .map_err(|_| gst::FlowError::NotNegotiated)?;
                    if count.fetch_add(1, Ordering::Relaxed) == 0 {
                        *phase.lock() = Phase::Running;
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let still = matches!(kind, Kind::Image { .. });
        let result = self.play(
            &pipeline,
            grant.as_ref(),
            silence.map(|limit| (limit, &*seen)),
            still,
        );
        // The cached X11 image must go before its display is closed, and the
        // portal session after PipeWire has let go of it.
        drop(cache);
        let _ = pipeline.set_state(gst::State::Null);
        drop(grant);
        result
    }

    fn camera(&self, device: &str, fit: &str) -> Result<gst::Pipeline> {
        ensure!(crate::scene::is_video_device(device), "Invalid camera");
        ensure!(
            std::path::Path::new(device).exists(),
            "{}",
            tr("Cámara desconectada", "Camera disconnected")
        );
        let mode =
            devices::camera_caps(device).and_then(|caps| devices::best_mode(&caps, self.size, self.fps));
        let decode = if mode.is_some_and(|m| m.jpeg) {
            "jpegdec !"
        } else {
            ""
        };
        let pipeline = parse(&format!(
            "v4l2src name=camera ! capsfilter name=mode ! {LATEST} ! {decode} videoconvertscale n-threads=2 ! {fit}"
        ))?;
        let caps = mode.map_or_else(|| gst::Caps::new_empty_simple("video/x-raw"), |m| m.caps());
        log::info!("Camera mode: {caps}");
        pipeline
            .by_name("mode")
            .context("Missing camera mode")?
            .set_property("caps", caps);
        pipeline
            .by_name("camera")
            .context("Missing camera")?
            .set_property("device", device);
        Ok(pipeline)
    }

    fn sound(&self, device: Option<&str>) -> Result<End> {
        let pipeline = parse(
            "pulsesrc name=device provide-clock=false buffer-time=80000 latency-time=10000 ! audioconvert ! audioresample ! audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved ! appsink name=out sync=false async=false enable-last-sample=false max-buffers=32 wait-on-eos=false",
        )?;
        let source = pipeline.by_name("device").context("Missing audio source")?;
        if let Some(device) = device {
            source.set_property("device", device);
        }
        source.set_property("client-name", "Midulive");
        let (port, voice, phase) = (self.port.clone(), self.voice.clone(), self.phase.clone());
        let mut chain: Option<VoiceChain> = None;
        end(&pipeline)?.set_callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let mut buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;
                    if let Ok(mut map) = buffer.make_mut().map_writable()
                        && let Some(frames) = frames_mut(&mut map)
                    {
                        if voice.load(Ordering::Relaxed) {
                            chain.get_or_insert_default().process(frames);
                        } else {
                            chain = None;
                        }
                        port.meter(frames);
                    }
                    port.sound(
                        &gst::Sample::builder()
                            .caps(&sample.caps_owned().ok_or(gst::FlowError::Error)?)
                            .buffer(&buffer)
                            .build(),
                    );
                    let mut phase = phase.lock();
                    if *phase != Phase::Running {
                        *phase = Phase::Running;
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        // A playback device that is asleep sends nothing at all. That is not
        // a failure, so there is no time limit here.
        let result = self.play(&pipeline, None, None, false);
        let _ = pipeline.set_state(gst::State::Null);
        result
    }

    fn play(
        &self,
        pipeline: &gst::Pipeline,
        grant: Option<&Grant>,
        silence: Option<(Duration, &AtomicU64)>,
        still: bool,
    ) -> Result<End> {
        self.time.apply(pipeline);
        let bus = pipeline.bus().context("Missing GStreamer bus")?;
        let mut revoked = grant.map(|grant| grant.watch(pipeline)).transpose()?;
        let started = pipeline.set_state(gst::State::Playing);
        let mut last = (0, Instant::now());
        loop {
            if self.stopped() {
                return Ok(End::Stopped);
            }
            let wait = gst::ClockTime::from_mseconds(POLL.as_millis() as u64);
            if let Some(message) =
                bus.timed_pop_filtered(wait, &[gst::MessageType::Error, gst::MessageType::Eos])
            {
                match message.view() {
                    gst::MessageView::Error(error) => bail!("{}", error.error()),
                    _ if still => return Ok(End::Delivered),
                    _ if grant.is_some() => return Ok(End::Revoked),
                    _ => bail!("{}", tr("El dispositivo se detuvo", "The device stopped")),
                }
            }
            ensure!(started.is_ok(), "Could not start the source");
            if revoked.as_mut().is_some_and(|ended| ended()) {
                return Ok(End::Revoked);
            }
            if let Some((limit, count)) = silence {
                let now = count.load(Ordering::Relaxed);
                if now != last.0 {
                    last = (now, Instant::now());
                }
                ensure!(
                    last.1.elapsed() < limit,
                    "{}",
                    tr("La cámara no envía imagen", "The camera sends no picture")
                );
            }
        }
    }
}

fn end(pipeline: &gst::Pipeline) -> Result<AppSink> {
    pipeline
        .by_name("out")
        .and_then(|el| el.downcast().ok())
        .context("Missing source output")
}
