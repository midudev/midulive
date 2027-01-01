//! Shared-mode WASAPI capture. The audio engine converts both endpoints to
//! 48 kHz stereo. The output clock keeps running through loopback silence.
use crate::{
    engine::voice::{Limiter, VoiceChain},
    session::BLOCK,
};
use anyhow::{Result, ensure};
use std::collections::VecDeque;
use windows::Win32::{
    Media::{Audio::*, Multimedia::WAVE_FORMAT_IEEE_FLOAT},
    System::Com::*,
};
type Stereo = [f32; 2];
const MAX_QUEUED: usize = 4_800; // 100 ms at 48 kHz

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: u16,
    capacity: u32,
    queue: VecDeque<Stereo>,
    peak: f32,
}
impl Input {
    fn new(loopback: bool) -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let device =
                devices.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eMultimedia)?;
            // Some microphone drivers only expose a mono capture pin, even
            // with shared-mode sample rate conversion. Use a fresh client on retry.
            let stereo = Self::open(&device, loopback, 2);
            if loopback {
                stereo
            } else {
                stereo.or_else(|_| Self::open(&device, false, 1))
            }
        }
    }
    fn open(device: &IMMDevice, loopback: bool, channels: u16) -> Result<Self> {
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
                channels,
                capacity,
                queue: VecDeque::with_capacity(MAX_QUEUED),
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
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    self.queue.clear();
                }
                let keep = (n as usize).min(MAX_QUEUED);
                let excess = (self.queue.len() + keep).saturating_sub(MAX_QUEUED);
                self.queue.drain(..excess);
                if silent {
                    self.queue.extend(std::iter::repeat_n([0.; 2], keep));
                } else {
                    let channels = self.channels as usize;
                    // The lease covers n interleaved frames until ReleaseBuffer.
                    let start = (n as usize - keep) * channels;
                    let samples = std::slice::from_raw_parts(data.add(start), keep * channels);
                    for frame in stereo_frames(samples, channels) {
                        self.peak = self.peak.max(frame[0].abs()).max(frame[1].abs());
                        self.queue.push_back(frame);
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

#[derive(Default)]
pub struct Mixer {
    inputs: [Option<Input>; 2],
    voice: VoiceChain,
    limiter: Limiter,
    gains: [f32; 2],
}
impl Mixer {
    pub fn configure(&mut self, volumes: [u32; 2]) -> Vec<(usize, anyhow::Error)> {
        let mut errors = Vec::new();
        for (i, vol) in volumes.into_iter().enumerate() {
            if vol == 0 {
                if self.inputs[i].take().is_some() {
                    // The lookahead buffer may still contain the muted input.
                    self.limiter.reset();
                    if i == 0 {
                        self.voice.reset();
                    }
                }
            } else if self.inputs[i].is_none() {
                match Input::new(i == 1) {
                    Ok(input) => self.inputs[i] = Some(input),
                    Err(error) => errors.push((i, error)),
                }
            }
            self.gains[i] = vol.min(200) as f32 / 100.;
        }
        errors
    }
    pub fn poll(&mut self) -> Vec<(usize, anyhow::Error)> {
        let mut errors = Vec::new();
        for (i, slot) in self.inputs.iter_mut().enumerate() {
            if let Some(input) = slot
                && let Err(error) = input.poll()
            {
                *slot = None;
                self.limiter.reset();
                if i == 0 {
                    self.voice.reset();
                }
                errors.push((i, error));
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
            let mut chunk =
                std::array::from_fn::<_, BLOCK, _>(|_| input.queue.pop_front().unwrap_or_default());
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
