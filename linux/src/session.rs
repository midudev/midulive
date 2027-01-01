use crate::{
    avc::Avc,
    engine::{
        flv::{self, StreamInfo},
        governor::ADAPT_INTERVAL,
        output::DestState,
        outputs::Outputs,
        recorder::Recording,
        video_encoder::{KeyframeNeed, KeyframeRequester},
    },
    graph::{Graph, OPENH264, Preview},
    i18n::tr,
    settings::{Encoder, Settings, Source},
};
use anyhow::{Context, Result, bail, ensure};
use crossbeam_channel::Sender;
use gst::{ClockTime, prelude::*};
use gst_app::AppSink;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub struct Status {
    pub frames: u64,
    pub elapsed: Duration,
    pub encoder: Option<Encoder>,
    pub live: usize,
    pub destinations: usize,
    pub network_drops: u64,
    pub file_drops: u64,
    pub error: Option<String>,
}

impl Status {
    pub fn line(&self) -> String {
        let seconds = self.elapsed.as_secs();
        let clock = format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        );
        let Some(encoder) = self.encoder else {
            return format!("{} · {clock}", tr("Vista previa", "Preview"));
        };
        let fps = self.frames as f64 / self.elapsed.as_secs_f64().max(0.01);
        let mut line = format!("{clock} · {} · {fps:.1} fps", encoder.plugin());
        if self.destinations > 0 {
            line.push_str(&format!(
                " · {}/{} {}",
                self.live,
                self.destinations,
                tr("en directo", "live")
            ));
        }
        if self.file_drops + self.network_drops > 0 {
            line.push_str(&format!(
                " · {} MP4 {} / RTMP {}",
                tr("Descartes", "Drops"),
                self.file_drops,
                self.network_drops
            ));
        }
        if let Some(error) = &self.error {
            let short: String = error.chars().take(120).collect();
            line.push_str(&format!(" · {short}"));
        }
        line
    }
}

pub struct Report {
    pub frames: u64,
    pub audio: u64,
    pub elapsed: Duration,
    pub encoder: Option<Encoder>,
    pub recording: Option<Recording>,
    pub connected: usize,
    pub destinations: usize,
}

impl Report {
    pub fn summary(&self) -> String {
        let Some(enc) = self.encoder else {
            return tr("Vista previa finalizada", "Preview stopped").to_owned();
        };
        let mut summary = format!(
            "{} · {} {} · {} AAC · {:.3} s",
            enc.plugin(),
            self.frames,
            tr("fotogramas", "frames"),
            self.audio,
            self.elapsed.as_secs_f64(),
        );
        if self.destinations > 0 {
            summary.push_str(&format!(
                " · {}/{} {}",
                self.connected,
                self.destinations,
                tr(
                    "destinos conectados durante la sesión",
                    "destinations connected during capture"
                )
            ));
        }
        if let Some(recording) = &self.recording {
            summary.push_str(&format!(
                " · {} {} · {}",
                recording.dropped_packets(),
                tr("paquetes descartados", "dropped packets"),
                recording.path.display()
            ));
        }
        summary
    }
}

struct Sample {
    time: ClockTime,
    sample: gst::Sample,
}

impl Sample {
    fn from(sample: gst::Sample) -> Result<Self> {
        let buffer = sample.buffer().context("Empty encoder sample")?;
        let pts = buffer.pts().context("Missing presentation time")?;
        // Encoder PTS may start hours from zero. Use the same pipeline running
        // time as the audio track, including any initial device offset.
        let time = sample
            .segment()
            .and_then(|s| s.downcast_ref::<ClockTime>())
            .and_then(|segment| segment.to_running_time(pts))
            .context("Invalid media timeline")?;
        Ok(Self { time, sample })
    }

    fn send(self, output: &mut Outputs, avc: Option<&mut Avc>) -> Result<()> {
        let ts = self.time.mseconds() as u32;
        let buffer = self.sample.buffer().context("Empty sample")?;
        let bytes = buffer.map_readable().context("Unreadable sample")?;
        if let Some(avc) = avc {
            avc.packetize(&bytes, ts, |packet| output.push(packet))?;
        } else {
            ensure!(!bytes.is_empty() && bytes.len() <= 65536, "Invalid AAC packet");
            output.push(flv::audio_frame_track(&bytes, ts, 0));
        }
        Ok(())
    }
}

struct Track {
    sink: AppSink,
    pending: Option<Sample>,
    last: Option<ClockTime>,
    ended: bool,
    count: u64,
}

impl Track {
    fn new(sink: AppSink) -> Self {
        Self {
            sink,
            pending: None,
            last: None,
            ended: false,
            count: 0,
        }
    }

    #[cfg(feature = "desktop")]
    fn restart(&mut self, sink: AppSink) {
        self.sink = sink;
        self.pending = None;
        self.ended = false;
    }

    fn pull(&mut self, timeout: ClockTime) -> Result<()> {
        if self.pending.is_some() || self.ended {
            return Ok(());
        }
        if let Some(sample) = self.sink.try_pull_sample(timeout) {
            let frame = Sample::from(sample)?;
            ensure!(
                self.last.is_none_or(|last| frame.time >= last),
                "Encoder timestamps regressed"
            );
            self.pending = Some(frame);
        } else if self.sink.is_eos() {
            self.ended = true;
        }
        Ok(())
    }

    fn pop(&mut self) -> Option<Sample> {
        let sample = self.pending.take()?;
        self.last = Some(sample.time);
        self.count += 1;
        Some(sample)
    }
}

fn sink(pipeline: &gst::Pipeline, name: &str) -> Result<AppSink> {
    pipeline
        .by_name(name)
        .and_then(|el| el.downcast().ok())
        .context("Missing media sink")
}

pub struct Media {
    video: Track,
    audio: Track,
    avc: Avc,
    keyframe: Arc<AtomicBool>,
    encoder: gst::Element,
    pub outputs: Outputs,
    opened: bool,
    /// The most that every connected platform accepts, in kbps.
    pub limit: u32,
}

impl Media {
    /// Read the encoders named `encoder`, `video` and `audio`. With `adaptive`
    /// the bitrate follows the network while every destination is congested.
    pub fn new(pipeline: &gst::Pipeline, info: StreamInfo, adaptive: bool) -> Result<Self> {
        let keyframe = Arc::new(AtomicBool::new(false));
        let flag = keyframe.clone();
        // Everybody shares the encode. One slow receiver waits for the next
        // regular keyframe instead of spending the bitrate of the others.
        let request: KeyframeRequester = Arc::new(move |_, need| {
            if need == KeyframeNeed::Now {
                flag.store(true, Ordering::Release);
            }
        });
        Ok(Self {
            video: Track::new(sink(pipeline, "video")?),
            audio: Track::new(sink(pipeline, "audio")?),
            avc: Avc::default(),
            keyframe,
            encoder: pipeline.by_name("encoder").context("Missing H.264 encoder")?,
            outputs: Outputs::new(info, request, adaptive),
            opened: false,
            limit: u32::MAX,
        })
    }

    /// Continue the same outputs and timeline with another encoder.
    #[cfg(feature = "desktop")]
    pub fn resume(&mut self, pipeline: &gst::Pipeline) -> Result<()> {
        self.video.restart(sink(pipeline, "video")?);
        self.audio.restart(sink(pipeline, "audio")?);
        self.encoder = pipeline.by_name("encoder").context("Missing H.264 encoder")?;
        self.avc = Avc::default();
        Ok(())
    }

    #[cfg(feature = "desktop")]
    pub fn frames(&self) -> u64 {
        self.video.count
    }

    /// Time of the last frame sent, on the timeline of the outputs.
    #[cfg(feature = "desktop")]
    pub fn position(&self) -> ClockTime {
        self.video.last.unwrap_or_default()
    }

    #[cfg(feature = "desktop")]
    pub fn ended(&self) -> bool {
        self.video.ended && self.audio.ended
    }

    /// How many of the encoder's bitrate units make one kilobit per second.
    fn unit(&self) -> u32 {
        let openh264 = self.encoder.factory().is_some_and(|f| f.name() == OPENH264);
        if openh264 { 1000 } else { 1 }
    }

    pub fn bitrate(&self) -> u32 {
        self.encoder.property::<u32>("bitrate") / self.unit()
    }

    pub fn adapt(&mut self, now: Instant) {
        let current = self.bitrate();
        let wanted = self.outputs.adapt(current, now).unwrap_or(current);
        let kbps = wanted.min(self.limit);
        if kbps != current {
            self.encoder.set_property("bitrate", kbps * self.unit());
            log::info!("Bitrate: {current} → {kbps} kbps");
        }
    }

    /// Deliver one packet. `open` runs once, when both codecs have negotiated.
    pub fn pump(
        &mut self,
        until: Option<ClockTime>,
        open: impl FnOnce(&mut Outputs) -> Result<()>,
    ) -> Result<bool> {
        // Keep one compressed packet per track. Wait only for the missing track,
        // never poll an empty raw-frame queue at the desktop refresh rate.
        const WAIT: ClockTime = ClockTime::from_mseconds(20);
        self.video.pull(WAIT)?;
        self.audio.pull(WAIT)?;
        // A live source may produce a frame exactly on the deadline while
        // the encoders are draining. Keep the requested interval half-open.
        if let Some(end) = until {
            for track in [&mut self.video, &mut self.audio] {
                if track.pending.as_ref().is_some_and(|p| p.time >= end) {
                    track.pending = None;
                }
            }
        }
        let video = match (&self.video.pending, &self.audio.pending) {
            (Some(video), Some(audio)) => video.time <= audio.time,
            (Some(_), None) if self.audio.ended => true,
            (None, Some(_)) if self.video.ended => false,
            _ => return Ok(false),
        };
        // Open files/streams only after the actual source and codecs negotiated.
        if !self.opened {
            open(&mut self.outputs)?;
            self.opened = true;
        }
        if self.keyframe.swap(false, Ordering::AcqRel) && self.video.count != 0 {
            let pad = self.encoder.static_pad("src").context("Missing H.264 output")?;
            pad.send_event(
                gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build(),
            );
        }
        if video {
            self.video
                .pop()
                .unwrap()
                .send(&mut self.outputs, Some(&mut self.avc))?;
        } else {
            self.audio.pop().unwrap().send(&mut self.outputs, None)?;
        }
        Ok(true)
    }

    fn status(&self, status: &mut Status) -> Result<()> {
        status.frames = self.video.count;
        if let Some(live) = &self.outputs.live {
            for dest in live.statuses() {
                status.destinations += 1;
                match dest.state() {
                    DestState::Live => status.live += 1,
                    DestState::Failed(error) | DestState::Reconnecting { error, .. } => {
                        if status.error.is_none() {
                            status.error = Some(error);
                        }
                    }
                    DestState::Connecting | DestState::Stopped => {}
                }
                status.network_drops += dest.dropped_frames.load(Ordering::Relaxed);
            }
        }
        if let Some((_, file)) = &self.outputs.file {
            status.file_drops = file.dropped_packets();
            if let Some(error) = file.error() {
                // A full disk must not end the broadcast. The final report fails.
                ensure!(self.outputs.live.is_some(), "{error}");
                status.error = Some(error);
            }
        }
        Ok(())
    }
}

pub fn bus_messages(bus: &gst::Bus) -> Result<bool> {
    let mut ended = false;
    while let Some(message) = bus.pop() {
        match message.view() {
            gst::MessageView::Error(error) => bail!("GStreamer · {}", error.error()),
            gst::MessageView::Eos(_) => ended = true,
            _ => (),
        }
    }
    Ok(ended)
}

pub fn run(
    s: Settings,
    stop: Arc<AtomicBool>,
    mut notify: impl FnMut(Status),
    preview: Option<Sender<Preview>>,
) -> Result<Report> {
    s.validate()?;
    let graph = Graph::new(&s, preview.is_some(), &stop)?;
    if let Some(sender) = preview {
        sender
            .try_send(graph.preview()?)
            .map_err(|_| anyhow::anyhow!("Preview unavailable"))?;
    }
    let encoder = graph.encoder;
    let mut media = encoder
        .map(|_| Media::new(&graph.pipeline, s.info(), true))
        .transpose()?;
    // Release every device and the portal grant before waiting for a slow
    // network writer, including on error or permission revocation.
    let elapsed = capture(graph, &s, &stop, &mut notify, &mut media)?;
    let mut report = Report {
        frames: 0,
        audio: 0,
        elapsed,
        encoder,
        recording: None,
        connected: 0,
        destinations: s.destinations.len(),
    };
    if let Some(mut media) = media {
        report.frames = media.video.count;
        report.audio = media.audio.count;
        if let Some(live) = &media.outputs.live {
            // total_frames is incremented only while the connection is Live.
            report.connected = live
                .statuses()
                .iter()
                .filter(|status| status.total_frames.load(Ordering::Relaxed) != 0)
                .count();
        }
        report.recording = media.outputs.finish();
        if let Some(error) = report.recording.as_ref().and_then(Recording::error) {
            bail!("{error}");
        }
        ensure!(
            report.frames > 0 && report.audio > 0,
            "No audio or video captured"
        );
        ensure!(
            report.recording.is_some() || report.connected > 0,
            "No streaming destination connected"
        );
        if s.diagnostic && !stop.load(Ordering::Acquire) {
            let expected = u64::from(s.seconds.unwrap()) * u64::from(s.fps);
            ensure!(
                report.frames == expected,
                "Diagnostic frame loss. {} / {expected}",
                report.frames
            );
            ensure!(
                report
                    .recording
                    .as_ref()
                    .is_some_and(|r| r.dropped_packets() == 0),
                "Diagnostic packet loss"
            );
        }
    }
    Ok(report)
}

fn capture(
    graph: Graph,
    s: &Settings,
    stop: &AtomicBool,
    notify: &mut impl FnMut(Status),
    media: &mut Option<Media>,
) -> Result<Duration> {
    let pipeline = &graph.pipeline;
    let mut revoked = graph
        .grant
        .as_ref()
        .map(|grant| grant.watch(pipeline))
        .transpose()?;
    let bus = pipeline.bus().context("Missing GStreamer bus")?;
    if pipeline.set_state(gst::State::Playing).is_err() {
        bus_messages(&bus)?;
        bail!("Could not start capture");
    }
    let start = Instant::now();
    let mut update = start;
    let mut adapt = start;
    let mut progress = start;
    let mut stopping = None;
    let mut eos = false;
    // These sources count their own frames. A slow start delays all of them,
    // and a deadline would then discard the last ones.
    let finite = s.source == Source::Test && !s.mic && !s.system && s.seconds.is_some();
    let mut until = s
        .seconds
        .filter(|_| !finite)
        .map(|secs| ClockTime::from_seconds(u64::from(secs)));
    loop {
        eos |= bus_messages(&bus)?;
        let elapsed = start.elapsed();
        let expired = !finite && s.seconds.is_some_and(|secs| elapsed.as_secs() >= u64::from(secs));
        if stopping.is_none()
            && (stop.load(Ordering::Acquire) || expired || revoked.as_mut().is_some_and(|f| f()))
        {
            if media.as_ref().is_none_or(|m| !m.opened) {
                break;
            }
            if !expired {
                until = pipeline.current_running_time();
            }
            graph.drain()?;
            stopping = Some(Instant::now());
        }
        if let Some(since) = stopping {
            ensure!(
                since.elapsed() < Duration::from_secs(5),
                "Capture shutdown timed out"
            );
        }
        if update.elapsed() >= Duration::from_millis(500) {
            let mut status = Status {
                frames: 0,
                elapsed,
                encoder: graph.encoder,
                live: 0,
                destinations: 0,
                network_drops: 0,
                file_drops: 0,
                error: None,
            };
            if let Some(media) = media.as_ref() {
                media.status(&mut status)?;
            }
            notify(status);
            update = Instant::now();
        }
        if adapt.elapsed() >= ADAPT_INTERVAL {
            if let Some(media) = media.as_mut() {
                media.adapt(Instant::now());
            }
            adapt = Instant::now();
        }
        if let Some(media) = media.as_mut() {
            if media.pump(until, |outputs| {
                if let Some(dir) = &s.directory {
                    outputs.record(dir)?;
                }
                if !s.destinations.is_empty() {
                    outputs.publish(&s.destinations)?;
                }
                Ok(())
            })? {
                progress = Instant::now();
            }
            if media.video.ended && media.audio.ended {
                bus_messages(&bus)?;
                break;
            }
            if stopping.is_none() && !finite && (media.video.ended || media.audio.ended) {
                bail!("A capture device stopped");
            }
            ensure!(
                progress.elapsed() < Duration::from_secs(10),
                "No frames received for 10 seconds"
            );
        } else {
            if eos {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    Ok(start.elapsed())
}
