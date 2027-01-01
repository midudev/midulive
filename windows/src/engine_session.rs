//! One H.264/AAC pair per session. Both outputs receive the same packets.
use crate::{
    avc::Avc,
    config::Destination,
    engine::{
        flv::{self, MediaPacket, StreamInfo},
        output::{BroadcastOptions, Broadcaster, Headers, OutputWorkers},
        recorder::{Recorder, Recording},
        video_encoder::KeyframeRequester,
    },
    gpu::{Gpu, Video},
    mf::{self, Format, Transform},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use windows::Win32::Media::MediaFoundation::IMFSample;

pub const BLOCK: usize = 1024;
const TICKS: i64 = 10_000_000;
pub fn timestamp(n: u64, rate: u32) -> i64 {
    (n as i64 * TICKS) / i64::from(rate)
}

pub struct Session {
    video: Video,
    audio: Transform,
    avc: Avc,
    idr: Arc<AtomicBool>,
    last_idr: u64,
    pub frames: u64,
    pub audio_samples: u64,
    pub encoded: u64,
    pub started: Instant,
    pub outputs: Outputs,
}

pub struct Outputs {
    tails: Vec<(u32, crate::engine::audio::AudioSinkFn)>,
    workers: OutputWorkers,
    pub live: Option<Broadcaster>,
    pub file: Option<(Recorder, Recording)>,
    headers: Headers,
    request: KeyframeRequester,
    format: Format,
}

fn stream_info(f: Format) -> StreamInfo {
    StreamInfo {
        width: f.width,
        height: f.height,
        fps: f.fps,
        video_kbps: f.kbps,
        audio_kbps: 160,
        hevc: false,
    }
}
impl Outputs {
    fn push(&mut self, packet: MediaPacket) {
        if !packet.header && packet.kind == flv::PacketKind::Audio {
            self.tails.retain(|(end, send)| {
                if (packet.ts_ms.wrapping_sub(*end) as i32) >= 0 {
                    return false;
                }
                send(packet.clone());
                true
            });
        }
        self.headers.update(&packet);
        if let Some((recorder, _)) = &self.file {
            recorder.push(&packet);
        }
        if let Some(live) = &self.live {
            live.push(&packet);
        }
    }
    pub fn record(&mut self, dir: &str) -> Result<()> {
        ensure!(self.file.is_none(), "Already recording");
        self.file = Some(Recorder::start(
            dir,
            stream_info(self.format),
            self.headers.clone(),
            self.request.clone(),
            &self.workers,
        )?);
        (self.request)(Some(0), crate::engine::video_encoder::KeyframeNeed::Now);
        Ok(())
    }
    pub fn publish(&mut self, destinations: &[Destination]) -> Result<()> {
        ensure!(
            !destinations.is_empty() && destinations.iter().all(Destination::is_configured),
            "Missing server or key"
        );
        ensure!(self.live.is_none(), "Already streaming");
        let options = BroadcastOptions {
            hevc: false,
            auto_reconnect: true,
            max_reconnect_attempts: None,
            video_tracks: 1,
        };
        self.live = Some(Broadcaster::start(
            self.workers.clone(),
            destinations,
            options,
            self.headers.clone(),
            self.request.clone(),
        ));
        Ok(())
    }
    pub fn stop_stream(&mut self) {
        if let Some(live) = self.live.take() {
            live.stop();
        }
    }
    pub fn close_file(&mut self) -> Option<Recording> {
        self.file.take().map(|(recorder, recording)| {
            drop(recorder);
            recording
        })
    }
}
impl Drop for Outputs {
    fn drop(&mut self) {
        self.tails.clear();
        self.stop_stream();
        self.close_file();
        self.workers.wait();
    }
}

impl Session {
    pub fn new(gpu: &Gpu, software: bool) -> Result<Self> {
        let video = Video::new(gpu, software).context("Media Foundation H.264")?;
        let audio = Transform::aac().context("Media Foundation AAC")?;
        let idr = Arc::new(AtomicBool::new(true));
        let flag = idr.clone();
        let request: KeyframeRequester = Arc::new(move |_, _| flag.store(true, Ordering::Release));
        let mut headers = Headers::default();
        headers.update(&flv::metadata_packet(&stream_info(gpu.format)));
        headers.update(&flv::audio_sequence_header());
        let outputs = Outputs {
            tails: Vec::new(),
            workers: OutputWorkers::default(),
            live: None,
            file: None,
            headers,
            request,
            format: gpu.format,
        };
        let mut avc = Avc::default();
        if let Some(data) = video.codec.sequence_header() {
            avc.packetize(&data, 0, |_| {})?;
        }
        Ok(Self {
            video,
            audio,
            avc,
            idr,
            frames: 0,
            encoded: 0,
            last_idr: 0,
            audio_samples: 0,
            started: Instant::now(),
            outputs,
        })
    }
    pub fn accelerated(&self) -> bool {
        self.video.accelerated()
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.video.fallback_reason.as_deref()
    }

    fn video_output(&mut self, finish: bool) -> Result<()> {
        let mut emit = |sample: IMFSample| -> Result<()> {
            let time = unsafe { sample.GetSampleTime()? }.max(0);
            let ts = (time / 10_000) as u32;
            self.avc.packetize(&mf::bytes(&sample)?, ts, |packet| {
                if !packet.header {
                    self.encoded += 1;
                }
                self.outputs.push(packet);
            })
        };
        if finish {
            self.video.codec.finish(emit)
        } else {
            self.video.codec.poll(&mut emit)
        }
    }

    pub fn video(&mut self, gpu: &Gpu, index: u64) -> Result<bool> {
        self.video_output(false)?;
        if !self.video.codec.ready() {
            return Ok(false);
        }
        let fps = gpu.format.fps;
        if self.idr.swap(false, Ordering::AcqRel) || index - self.last_idr >= 2 * u64::from(fps) {
            self.video.codec.request_idr();
            self.last_idr = index;
        }
        let ts = timestamp(index, fps);
        self.video.frame(gpu, ts, timestamp(index + 1, fps) - ts)?;
        self.frames += 1;
        self.video_output(false)?;
        Ok(true)
    }

    fn audio_output(&mut self, finish: bool) -> Result<()> {
        let mut emit = |sample: IMFSample| -> Result<()> {
            let time = unsafe { sample.GetSampleTime()? };
            if time >= 0 {
                self.outputs.push(flv::audio_frame_track(
                    &mf::bytes(&sample)?,
                    (time / 10_000) as u32,
                    0,
                ));
            }
            Ok(())
        };
        if finish {
            self.audio.finish(emit)
        } else {
            self.audio.poll(&mut emit)
        }
    }
    pub fn audio(&mut self, pcm: &[i16; BLOCK * 2]) -> Result<()> {
        let ts = timestamp(self.audio_samples, 48_000);
        self.audio_samples += BLOCK as u64;
        let data = unsafe { std::slice::from_raw_parts(pcm.as_ptr().cast::<u8>(), size_of_val(pcm)) };
        self.audio
            .input(&mf::sample(data)?, ts, timestamp(self.audio_samples, 48_000) - ts)?;
        self.audio_output(false)
    }

    pub fn detach_file(&mut self) -> Option<Recording> {
        let (recorder, file) = self.outputs.file.take()?;
        if let Some(tail) =
            recorder.finish_audio(self.started.elapsed().as_millis() as u32, self.outputs.format.fps)
        {
            self.outputs.tails.push(tail);
        }
        Some(file)
    }

    pub fn finish(self) -> Result<Option<Recording>> {
        self.finish_counted().map(|(recording, _)| recording)
    }

    pub fn finish_counted(mut self) -> Result<(Option<Recording>, u64)> {
        let video = self.video_output(true);
        let audio = self.audio_output(true);
        self.outputs.tails.clear();
        self.outputs.stop_stream();
        let result = self.outputs.close_file();
        self.outputs.workers.wait();
        video?;
        audio?;
        if let Some(error) = result.as_ref().and_then(Recording::error) {
            anyhow::bail!("{error}");
        }
        ensure!(self.encoded > 0, "H.264 produced no frames");
        Ok((result, self.encoded))
    }
}
