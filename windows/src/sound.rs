//! Shared-mode WASAPI capture. The audio engine converts both endpoints to
//! 48 kHz stereo. The output clock keeps running through loopback silence.
use crate::{
    engine::voice::{Limiter, VoiceChain},
    session::BLOCK,
};
use anyhow::Result;
use std::collections::VecDeque;
use windows::Win32::{
    Media::{Audio::*, Multimedia::WAVE_FORMAT_IEEE_FLOAT},
    System::Com::*,
};
type Stereo = [f32; 2];

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    channels: u16,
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
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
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
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                channels,
                queue: VecDeque::with_capacity(8192),
                peak: 0.,
            })
        }
    }
    fn poll(&mut self) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    self.queue.clear();
                }
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.queue.extend(std::iter::repeat_n([0.; 2], n as usize));
                } else {
                    let channels = self.channels as usize;
                    let samples = std::slice::from_raw_parts(data.cast::<f32>(), n as usize * channels);
                    for frame in stereo_frames(samples, channels) {
                        self.peak = self.peak.max(frame[0].abs()).max(frame[1].abs());
                        self.queue.push_back(frame);
                    }
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        // A stalled display or encoder cannot create unbounded A/V delay.
        let excess = self.queue.len().saturating_sub(4800);
        self.queue.drain(..excess);
        Ok(())
    }
}
fn stereo_frames(samples: &[f32], channels: usize) -> impl Iterator<Item = Stereo> + '_ {
    samples
        .chunks_exact(channels)
        .map(move |frame| [frame[0], frame[channels - 1]])
}

#[test]
fn mono_is_centred_and_stereo_preserves_channels() {
    let pcm = [-0.5, 0.1, 0.7, -0.3];
    assert_eq!(stereo_frames(&pcm, 1).collect::<Vec<_>>(), pcm.map(|v| [v, v]));
    assert_eq!(
        stereo_frames(&pcm, 2).collect::<Vec<_>>(),
        [[-0.5, 0.1], [0.7, -0.3]]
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
                self.inputs[i] = None;
                if i == 0 {
                    self.voice.reset();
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
