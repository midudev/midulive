//! Shared-mode WASAPI capture. The audio engine converts both endpoints to
//! 48 kHz stereo. The output clock keeps running through loopback silence.
//! Both inputs follow the default device of Windows, and come back on their own
//! if the device is unplugged or changes its format.
use crate::{
    engine::voice::{Limiter, VoiceChain},
    session::BLOCK,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::{Audio::*, Multimedia::WAVE_FORMAT_IEEE_FLOAT},
    System::Com::*,
};
type Stereo = [f32; 2];
const MAX_QUEUED: usize = 4_800; // 100 ms at 48 kHz
/// Frames kept after each block, so that a late packet is not heard.
const CUSHION: usize = 960; // 20 ms
const FADE: usize = 96; // 2 ms
/// How often to look for another default device.
const FOLLOW_EVERY: Duration = Duration::from_secs(2);
/// Keep trying to reopen a lost device for this long before giving up.
const REOPEN_FOR: Duration = Duration::from_secs(10);
const REOPEN_EVERY: Duration = Duration::from_secs(1);

/// Joins the clock of a device with the clock of the output. They never run at
/// exactly the same speed: without correction, every missing frame would be an
/// audible click. Each block takes a few frames more or less than it gives,
/// resampled, to keep the cushion.
#[derive(Default)]
struct Queue {
    frames: VecDeque<Stereo>,
    running: bool,
    /// The last frame of the previous block, for the interpolation.
    last: Stereo,
    /// Average cushion, without the steps of each packet.
    level: f32,
}

impl Queue {
    fn clear(&mut self) {
        self.frames.clear();
        self.running = false;
    }

    /// Make room for `count` frames more, discarding the oldest.
    fn reserve(&mut self, count: usize) {
        let excess = (self.frames.len() + count).saturating_sub(MAX_QUEUED);
        self.frames.drain(..excess.min(self.frames.len()));
    }

    fn block(&mut self) -> [Stereo; BLOCK] {
        let mut out = [[0.; 2]; BLOCK];
        let fade = |i: usize| i.min(FADE) as f32 / FADE as f32;
        let starting = !self.running;
        if starting {
            if self.frames.len() < BLOCK + CUSHION {
                return out;
            }
            self.running = true;
            self.last = [0.; 2];
            self.level = (self.frames.len() - BLOCK) as f32;
        }
        let drift = ((self.level - CUSHION as f32) / 240.).round().clamp(-4., 4.);
        let take = (BLOCK as i32 + drift as i32) as usize;
        // The interpolation reads two frames past the last one it takes.
        if self.frames.len() < take + 2 {
            // The device stopped. Play what is left and wait for a new cushion.
            let left = self.frames.len().min(BLOCK);
            for (i, (out, frame)) in out.iter_mut().zip(self.frames.drain(..left)).enumerate() {
                *out = frame.map(|s| s * fade(left - i));
            }
            self.clear();
        } else {
            let step = take as f64 / BLOCK as f64;
            for (i, out) in out.iter_mut().enumerate() {
                if take == BLOCK {
                    *out = self.frames[i];
                    continue;
                }
                let at = i as f64 * step;
                let (n, t) = (at as usize, at.fract() as f32);
                let before = if n == 0 { self.last } else { self.frames[n - 1] };
                let (a, b, c) = (self.frames[n], self.frames[n + 1], self.frames[n + 2]);
                // Catmull-Rom keeps the treble of a voice, unlike a straight line.
                *out = std::array::from_fn(|ch| {
                    let (p, a, b, c) = (before[ch], a[ch], b[ch], c[ch]);
                    a + 0.5 * t * (b - p + t * (2. * p - 5. * a + 4. * b - c + t * (3. * (a - b) + c - p)))
                });
            }
            self.last = self.frames[take - 1];
            self.frames.drain(..take);
            self.level += (self.frames.len() as f32 - self.level) / 64.;
        }
        if starting {
            for (i, frame) in out.iter_mut().take(FADE).enumerate() {
                *frame = frame.map(|s| s * fade(i));
            }
        }
        out
    }
}

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    devices: IMMDeviceEnumerator,
    /// Identifier of the device, to notice that the default is now another.
    device: String,
    loopback: bool,
    channels: u16,
    capacity: u32,
    queue: Queue,
    peak: f32,
}
fn default_device(devices: &IMMDeviceEnumerator, loopback: bool) -> Result<(IMMDevice, String)> {
    unsafe {
        let device =
            devices.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eMultimedia)?;
        let id = device.GetId()?;
        let name = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        Ok((device, name.context("Audio device")?))
    }
}
impl Input {
    fn new(loopback: bool) -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let device = default_device(&devices, loopback)?;
            // Some microphone drivers only expose a mono capture pin, even
            // with shared-mode sample rate conversion. Use a fresh client on retry.
            let stereo = Self::open(&devices, &device, loopback, 2);
            if loopback {
                stereo
            } else {
                stereo.or_else(|_| Self::open(&devices, &device, false, 1))
            }
        }
    }
    /// Another device is the default now. An error is not news: if this one
    /// has gone, reading from it will say so.
    fn replaced(&self) -> bool {
        default_device(&self.devices, self.loopback).is_ok_and(|(_, id)| id != self.device)
    }
    fn open(
        devices: &IMMDeviceEnumerator,
        (device, id): &(IMMDevice, String),
        loopback: bool,
        channels: u16,
    ) -> Result<Self> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_INPROC_SERVER, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: channels,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 48000 * 4 * u32::from(channels),
                nBlockAlign: 4 * channels,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None)?;
            let capacity = client.GetBufferSize()?;
            ensure!((1..=48_000).contains(&capacity), "Invalid WASAPI buffer capacity");
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                devices: devices.clone(),
                device: id.clone(),
                loopback,
                channels,
                capacity,
                queue: Queue::default(),
                peak: 0.,
            })
        }
    }
    fn poll(&mut self) -> Result<()> {
        unsafe {
            let mut remaining = self.capacity;
            while remaining != 0 && self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                // AUDCLNT_S_BUFFER_EMPTY is a success code with no lease.
                if n == 0 {
                    break;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let data = data.cast::<f32>();
                if n > self.capacity || (!silent && (data.is_null() || !data.is_aligned())) {
                    self.capture.ReleaseBuffer(n)?;
                    anyhow::bail!("Invalid WASAPI packet");
                }
                remaining = remaining.saturating_sub(n);
                let keep = (n as usize).min(MAX_QUEUED);
                self.queue.reserve(keep);
                if silent {
                    self.queue.frames.extend(std::iter::repeat_n([0.; 2], keep));
                } else {
                    let channels = self.channels as usize;
                    // The lease covers n interleaved frames until ReleaseBuffer.
                    let start = (n as usize - keep) * channels;
                    let samples = std::slice::from_raw_parts(data.add(start), keep * channels);
                    for frame in stereo_frames(samples, channels) {
                        self.peak = self.peak.max(frame[0].abs()).max(frame[1].abs());
                        self.queue.frames.push_back(frame);
                    }
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        Ok(())
    }
}
fn stereo_frames(samples: &[f32], channels: usize) -> impl Iterator<Item = Stereo> + '_ {
    samples.chunks_exact(channels).map(move |frame| {
        [frame[0], frame[channels - 1]].map(|x| {
            // A non-finite value must not poison the state of the IIR filter.
            if x.is_finite() { x.clamp(-8., 8.) } else { 0. }
        })
    })
}

#[test]
fn mono_is_centred_and_stereo_preserves_channels() {
    let pcm = [-0.5, 0.1, 0.7, -0.3];
    assert_eq!(stereo_frames(&pcm, 1).collect::<Vec<_>>(), pcm.map(|v| [v, v]));
    assert_eq!(
        stereo_frames(&pcm, 2).collect::<Vec<_>>(),
        [[-0.5, 0.1], [0.7, -0.3]]
    );
    assert_eq!(
        stereo_frames(&[f32::NAN, f32::INFINITY, f32::MAX, -0.75], 2).collect::<Vec<_>>(),
        [[0., 0.], [8., -0.75]]
    );
}
impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// A device that stopped working and may come back.
struct Lost {
    since: Instant,
    retry: Instant,
    error: anyhow::Error,
}

#[derive(Default)]
pub struct Mixer {
    inputs: [Option<Input>; 2],
    lost: [Option<Lost>; 2],
    followed: Option<Instant>,
    voice: VoiceChain,
    limiter: Limiter,
    gains: [f32; 2],
}
impl Mixer {
    pub fn configure(&mut self, volumes: [u32; 2]) -> Vec<(usize, anyhow::Error)> {
        let mut errors = Vec::new();
        for (i, vol) in volumes.into_iter().enumerate() {
            if vol == 0 {
                self.lost[i] = None;
                if self.inputs[i].take().is_some() {
                    // The lookahead buffer may still contain the muted input.
                    self.forget(i);
                }
            } else if self.inputs[i].is_none() && self.lost[i].is_none() {
                match Input::new(i == 1) {
                    Ok(input) => self.inputs[i] = Some(input),
                    Err(error) => errors.push((i, error)),
                }
            }
            self.gains[i] = vol.min(200) as f32 / 100.;
        }
        errors
    }
    fn forget(&mut self, i: usize) {
        self.limiter.reset();
        if i == 0 {
            self.voice.reset();
        }
    }
    /// Read both devices. Returns the ones that are gone for good.
    pub fn poll(&mut self) -> Vec<(usize, anyhow::Error)> {
        let mut errors = Vec::new();
        let now = Instant::now();
        let follow = self.followed.is_none_or(|at| now - at >= FOLLOW_EVERY);
        if follow {
            self.followed = Some(now);
        }
        for i in 0..2 {
            if let Some(input) = &mut self.inputs[i] {
                if let Err(error) = input.poll() {
                    log::warn!("Audio device {i} stopped: {error:#}");
                    self.inputs[i] = None;
                    self.forget(i);
                    self.lost[i] = Some(Lost {
                        since: now,
                        retry: now,
                        error,
                    });
                } else if follow
                    && input.replaced()
                    && let Ok(next) = Input::new(i == 1)
                {
                    log::info!("Audio device {i} follows the new default device");
                    self.inputs[i] = Some(next);
                }
            }
            let Some(lost) = &mut self.lost[i] else { continue };
            if now < lost.retry {
                continue;
            }
            match Input::new(i == 1) {
                Ok(input) => {
                    log::info!("Audio device {i} is back");
                    self.inputs[i] = Some(input);
                    self.lost[i] = None;
                }
                Err(_) if now - lost.since < REOPEN_FOR => lost.retry = now + REOPEN_EVERY,
                Err(_) => errors.extend(self.lost[i].take().map(|lost| (i, lost.error))),
            }
        }
        errors
    }
    pub fn levels(&mut self) -> [f32; 2] {
        std::array::from_fn(|i| {
            self.inputs[i]
                .as_mut()
                .map_or(0., |s| std::mem::take(&mut s.peak))
        })
    }
    pub fn reset(&mut self) {
        for input in self.inputs.iter_mut().flatten() {
            input.queue.clear();
        }
        self.voice.reset();
        self.limiter.reset();
    }
    pub fn pcm(&mut self) -> [i16; BLOCK * 2] {
        if self.inputs.iter().all(Option::is_none) {
            return [0; BLOCK * 2];
        }
        let mut mix = [[0.; 2]; BLOCK];
        for (i, src) in self.inputs.iter_mut().enumerate() {
            let Some(input) = src else { continue };
            let mut chunk = input.queue.block();
            if i == 0 {
                self.voice.process(&mut chunk);
            }
            for (dst, s) in mix.iter_mut().zip(chunk) {
                for channel in 0..2 {
                    dst[channel] += s[channel] * self.gains[i];
                }
            }
        }
        self.limiter.process(&mut mix);
        std::array::from_fn(|i| (mix[i / 2][i % 2] * 32767.).round() as i16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a sine through the queue with a device that runs at `speed`, in
    /// packets of 10 ms. Returns the output and the final cushion.
    fn play(speed: f64, seconds: usize) -> (Vec<f32>, usize) {
        let mut queue = Queue::default();
        let (mut arrived, mut packets) = (0usize, 0usize);
        let mut out = Vec::new();
        for block in 1..=seconds * 48_000 / BLOCK {
            let now = (block * BLOCK) as f64;
            while ((packets + 1) * 480) as f64 <= now * speed {
                packets += 1;
                queue.reserve(480);
                for _ in 0..480 {
                    let s = (arrived as f32 * 440. / 48_000. * std::f32::consts::TAU).sin() * 0.5;
                    queue.frames.push_back([s, -s]);
                    arrived += 1;
                    if arrived.is_multiple_of(4_800) {
                        arrived = 0; // 44 whole periods: keeps the precision of f32.
                    }
                }
            }
            for [left, right] in queue.block() {
                assert!((left + right).abs() < 1e-5);
                out.push(left);
            }
        }
        (out, queue.frames.len())
    }

    #[test]
    fn devices_with_another_clock_are_heard_without_clicks() {
        for ppm in [-300., -50., 0., 50., 300.] {
            let (out, cushion) = play(1. + ppm / 1e6, 120);
            assert!((240..2_000).contains(&cushion), "{ppm} ppm: {cushion}");
            let start = out.iter().position(|s| *s != 0.).unwrap();
            assert!(start < 48_000 / 10, "{ppm} ppm starts at {start}");
            // The steepest step of this sine, with a little for the resampling.
            let steepest = 0.5 * 440. / 48_000. * std::f32::consts::TAU * 1.05;
            let worst = out[start..]
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0., f32::max);
            assert!(worst <= steepest, "{ppm} ppm: jump of {worst}");
            // And it never goes quiet.
            let quiet = out[start + FADE..]
                .chunks(240)
                .any(|c| c.iter().all(|s| s.abs() < 0.1));
            assert!(!quiet, "{ppm} ppm");
        }
    }

    #[test]
    fn a_device_that_stops_fades_out_and_back_in() {
        let mut queue = Queue::default();
        assert_eq!(queue.block(), [[0.; 2]; BLOCK]);
        queue
            .frames
            .extend(std::iter::repeat_n([0.5; 2], BLOCK + CUSHION));
        let first = queue.block();
        assert_eq!((first[0], first[FADE]), ([0.; 2], [0.5; 2]));
        let last = queue.block();
        assert_eq!(last[0], [0.5; 2]);
        assert!(last[CUSHION - 1][0] < 0.01 && last[CUSHION] == [0.; 2]);
        assert!(!queue.running);
        queue.frames.extend(std::iter::repeat_n([0.5; 2], 480));
        assert_eq!(queue.block(), [[0.; 2]; BLOCK], "waits for the cushion");
        queue.reserve(MAX_QUEUED * 2);
        assert!(queue.frames.is_empty());
    }
}
