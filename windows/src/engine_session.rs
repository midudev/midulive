//! One H.264/AAC pair per session. Both outputs receive the same packets.
use crate::{
    avc::Avc,
    engine::{
        flv::{self, StreamInfo},
        outputs::Outputs,
        recorder::Recording,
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
    time::{Duration, Instant},
};
use windows::Win32::Media::MediaFoundation::IMFSample;

pub const BLOCK: usize = 1024;
const TICKS: i64 = 10_000_000;
pub fn timestamp(n: u64, rate: u32) -> i64 {
    (n as i64 * TICKS) / i64::from(rate)
}
/// Return to the OS until the earliest audio or video deadline. A hardware
/// encoder without input credit needs a bounded retry, not a spin loop.
pub fn wait_time(elapsed: Duration, next: u64, fps: u32, samples: u64, retry: bool) -> Duration {
    let until = |number: u64, rate: u32| {
        let nanos = (u128::from(number) * 1_000_000_000).div_ceil(u128::from(rate));
        Duration::from_nanos(nanos.saturating_sub(elapsed.as_nanos()).min(50_000_000) as u64)
    };
    let video = if retry {
        Duration::from_millis(1)
    } else {
        until(next, fps)
    };
    video.min(until(samples + BLOCK as u64, 48_000))
}

#[test]
fn clock_sleeps_until_work_and_never_through_backpressure() {
    let wait = |ms, n, pcm, retry| wait_time(Duration::from_millis(ms), n, 60, pcm, retry);
    assert_eq!(wait(0, 1, 0, false).as_nanos(), 16_666_667);
    assert_eq!(wait(17, 2, 0, false).as_nanos(), 4_333_334);
    assert_eq!(wait(17, 1, 0, false), Duration::ZERO);
    assert_eq!(wait(17, 1, 0, true), Duration::from_millis(1));
    assert_eq!(wait(25, 1, 0, true), Duration::ZERO);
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
impl Session {
    pub fn new(gpu: &Gpu, software: bool) -> Result<Self> {
        let video = Video::new(gpu, software).context("Media Foundation H.264")?;
        let audio = Transform::aac().context("Media Foundation AAC")?;
        let idr = Arc::new(AtomicBool::new(true));
        let flag = idr.clone();
        let request: KeyframeRequester = Arc::new(move |_, _| flag.store(true, Ordering::Release));
        let outputs = Outputs::new(stream_info(gpu.format), request);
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
        let mut emit = |sample: &IMFSample| -> Result<()> {
            let time = unsafe { sample.GetSampleTime()? }.max(0);
            let ts = (time / 10_000) as u32;
            mf::with_bytes(sample, |data| {
                self.avc.packetize(data, ts, |packet| {
                    if !packet.header {
                        self.encoded += 1;
                    }
                    self.outputs.push(packet);
                })
            })
        };
        if finish {
            self.video.codec.finish(emit)
        } else {
            self.video.codec.poll(&mut emit)
        }
    }

    pub fn video_ready(&mut self) -> Result<bool> {
        if !self.video.codec.ready() {
            self.video_output(false)?;
        }
        Ok(self.video.codec.ready())
    }

    pub fn video(&mut self, gpu: &Gpu, index: u64) -> Result<bool> {
        if !self.video_ready()? {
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
        let mut emit = |sample: &IMFSample| -> Result<()> {
            let time = unsafe { sample.GetSampleTime()? };
            if time >= 0 {
                let packet = mf::with_bytes(sample, |data| {
                    ensure!(!data.is_empty() && data.len() <= 65536, "Invalid AAC sample");
                    Ok(flv::audio_frame_track(data, (time / 10_000) as u32, 0))
                })?;
                self.outputs.push(packet);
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
        self.outputs
            .detach_file(self.started.elapsed().as_millis() as u32)
    }

    pub fn finish(self) -> Result<Option<Recording>> {
        self.finish_counted().map(|(recording, _)| recording)
    }

    pub fn finish_counted(mut self) -> Result<(Option<Recording>, u64)> {
        let video = self.video_output(true);
        let audio = self.audio_output(true);
        let result = self.outputs.finish();
        video?;
        audio?;
        if let Some(error) = result.as_ref().and_then(Recording::error) {
            anyhow::bail!("{error}");
        }
        ensure!(self.encoded > 0, "H.264 produced no frames");
        Ok((result, self.encoded))
    }
}
