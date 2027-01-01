//! One H.264/AAC pair per session. Both outputs receive the same packets.
use crate::{
    encoder::Timing,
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

/// Keep the same catch-up budget at both frame rates. Presentation times
/// may trail the current tick by at most 1/30 s. Longer stalls immediately
/// resync to the clock. Each accepted tick still goes through capture and
/// encoding, with no extra frame queue.
pub fn scheduled_tick(now: u64, next: u64, fps: u32) -> u64 {
    let budget = u64::from((fps / 30).min(2));
    if now.saturating_sub(next) <= budget {
        now.min(next)
    } else {
        now
    }
}

#[test]
fn clock_recovers_brief_stalls_without_early_or_duplicate_submissions() {
    for (fps, expected) in [
        (30, &[0, 1, 2, 5, 6, 10, 36000][..]),
        (60, &[0, 1, 2, 3, 4, 5, 6, 10, 36000][..]),
    ] {
        let mut next = 0;
        let mut submitted = Vec::new();
        for now in [0, 0, 2, 2, 5, 5, 5, 5, 6, 10, 36000] {
            let tick = scheduled_tick(now, next, fps);
            assert!(tick <= now && (now - tick) * 30 <= u64::from(fps));
            if tick >= next {
                submitted.push(tick);
                next = tick + 1;
            }
        }
        assert_eq!(submitted, expected);
    }
}

#[test]
fn clock_does_not_accumulate_debt_during_sustained_overload() {
    for fps in [30, 60] {
        let mut next = 0;
        for now in (0..36000).step_by(2) {
            let tick = scheduled_tick(now, next, fps);
            assert!(tick >= next && tick <= now);
            assert!((now - tick) * 30 <= u64::from(fps));
            next = tick + 1;
        }
        assert_eq!(scheduled_tick(3600000, next, fps), 3600000);
    }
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
    idr: Arc<AtomicBool>,
    last_idr: u64,
    pub frames: u64,
    pub audio_samples: u64,
    pub encoded: u64,
    pub clock: crate::studio::Clock,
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
        Ok(Self {
            video,
            audio,
            idr,
            frames: 0,
            encoded: 0,
            last_idr: 0,
            audio_samples: 0,
            clock: crate::studio::Clock::new(),
            started: Instant::now(),
            outputs,
        })
    }
    pub fn accelerated(&self) -> bool {
        self.video.accelerated()
    }

    /// A driver can lose its encoder halfway through a broadcast. Continue on
    /// the CPU, with new headers and a keyframe, instead of ending the outputs.
    pub fn continue_on_cpu(&mut self, gpu: &Gpu) -> Result<()> {
        self.video = Video::new(gpu, true).context("Media Foundation H.264")?;
        self.idr.store(true, Ordering::Release);
        Ok(())
    }

    #[cfg(test)]
    pub fn threaded(&self) -> bool {
        matches!(self.video.codec, crate::encoder::Codec::Threaded(_))
    }

    pub fn fallback_reason(&self) -> Option<&str> {
        self.video.fallback_reason.as_deref()
    }

    fn video_output(&mut self, wait: bool, finish: bool) -> Result<()> {
        self.video.codec.drain(wait, finish, |packet| {
            if !packet.header {
                self.encoded += 1;
            }
            self.outputs.push(packet);
        })
    }

    pub fn flush_submitted(&mut self) -> Result<()> {
        self.video_output(true, false)
    }

    pub fn video_ready(&mut self) -> Result<bool> {
        if !self.video.codec.ready() {
            self.video_output(false, false)?;
        }
        Ok(self.video.codec.ready())
    }

    pub fn video(&mut self, gpu: &Gpu, index: u64) -> Result<bool> {
        if !self.video_ready()? {
            return Ok(false);
        }
        let Some(sample) = self.video.sample(gpu)? else {
            return Ok(false);
        };
        let fps = gpu.format.fps;
        let idr = self.idr.swap(false, Ordering::AcqRel) || index - self.last_idr >= 2 * u64::from(fps);
        if idr {
            self.last_idr = index;
        }
        let time = timestamp(index, fps);
        let timing = Timing {
            time,
            duration: timestamp(index + 1, fps) - time,
            idr,
        };
        if !self.accelerated() {
            self.flush_submitted()?;
        }
        self.video.codec.input(sample, timing)?;
        self.frames += 1;
        // Deliver the first keyframe before the first block of audio.
        self.video_output(self.frames == 1, false)?;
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
        let video = self.video_output(true, true);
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
