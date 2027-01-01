//! COM and Media Foundation lifetimes, plus the synchronous and asynchronous MFT protocols.
use anyhow::{Context, Result, bail, ensure};
use std::{
    mem::{ManuallyDrop, MaybeUninit},
    ptr,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::{Com::*, Variant::VARIANT, WinRT::*},
    },
    core::{GUID, Interface},
};

pub struct Apartment;
impl Apartment {
    pub fn new() -> Result<Self> {
        // A capture that has been closed can still be finishing in a thread of
        // the system. Leaving the last apartment would unload that code while
        // it runs and crash, so the process keeps one until it ends.
        static KEEP: std::sync::Once = std::sync::Once::new();
        KEEP.call_once(|| {
            let _ = unsafe { CoIncrementMTAUsage() };
        });
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub struct Media;
impl Media {
    pub fn start() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}
impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

pub fn attributes() -> Result<IMFAttributes> {
    let mut attrs = None;
    unsafe { MFCreateAttributes(&mut attrs, 6)? };
    attrs.context("MFCreateAttributes")
}

/// Both MFTEnum2 and MFEnumDeviceSources return CoTaskMem arrays of owned COM refs.
pub fn enumerate(
    call: impl FnOnce(*mut *mut Option<IMFActivate>, *mut u32) -> windows::core::Result<()>,
) -> Result<Vec<IMFActivate>> {
    let mut base = ptr::null_mut();
    let mut count = 0;
    call(&mut base, &mut count)?;
    let mut entries = Vec::new();
    unsafe {
        if !base.is_null() {
            for i in 0..count {
                entries.extend(base.add(i as usize).read());
            }
            CoTaskMemFree(Some(base.cast()));
        }
    }
    Ok(entries)
}

struct Unlock<'a>(&'a IMFMediaBuffer);
impl Drop for Unlock<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Unlock();
        }
    }
}

/// Borrow the contiguous sample only while locked. The callback may keep the
/// final packet but cannot keep a reference to the encoder's memory.
pub fn with_bytes<T>(sample: &IMFSample, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut data = ptr::null_mut();
        let (mut capacity, mut len) = (0, 0);
        buf.Lock(&mut data, Some(&mut capacity), Some(&mut len))?;
        let _lock = Unlock(&buf);
        ensure!(
            len <= capacity && len as usize <= isize::MAX as usize,
            "Invalid sample length"
        );
        if len == 0 {
            return read(&[]);
        }
        ensure!(!data.is_null(), "Missing sample data");
        read(std::slice::from_raw_parts(data, len as usize))
    }
}

#[cfg(test)]
pub fn bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    with_bytes(sample, |data| Ok(data.to_vec()))
}

pub fn sample(data: &[u8]) -> Result<IMFSample> {
    system_buffer(data.len(), |out| Ok(out.write_copy_of_slice(data)))?.sample()
}

/// Owned system memory only. Neither a graphics surface nor a driver object
/// can be wrapped here. Construction ends the write lock before transfer.
pub struct SystemBuffer(IMFMediaBuffer);

// SAFETY: MFCreateMemoryBuffer is an in-process Media Foundation allocator.
// The capture and encoder threads both run in the same COM MTA (Apartment).
// Ownership moves once, with no pointer or mapping retained by the producer.
// All subsequent sample creation and reuse happen on the encoder thread.
// https://learn.microsoft.com/windows/win32/medfound/media-foundation-and-com
unsafe impl Send for SystemBuffer {}

impl SystemBuffer {
    pub fn sample(&self) -> Result<IMFSample> {
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&self.0)?;
            Ok(sample)
        }
    }
}

/// The callback must return the entire initialized slice. A partial write or
/// an unrelated slice cannot expose uninitialized sample memory to the MFT.
pub fn system_buffer(
    size: usize,
    fill: impl FnOnce(&mut [MaybeUninit<u8>]) -> Result<&mut [u8]>,
) -> Result<SystemBuffer> {
    ensure!(
        size > 0 && size <= isize::MAX as usize,
        "Invalid system buffer size"
    );
    unsafe {
        let len = size.try_into()?;
        let buf = MFCreateMemoryBuffer(len)?;
        let mut dest = ptr::null_mut();
        let mut capacity = 0;
        buf.Lock(&mut dest, Some(&mut capacity), None)?;
        let lock = Unlock(&buf);
        ensure!(!dest.is_null() && capacity >= len, "Invalid system buffer");
        let initialized = fill(std::slice::from_raw_parts_mut(dest.cast(), size))?;
        ensure!(
            initialized.len() == size && initialized.as_mut_ptr() == dest,
            "Incomplete sample"
        );
        std::mem::forget(lock);
        buf.Unlock()?;
        buf.SetCurrentLength(len)?;
        Ok(SystemBuffer(buf))
    }
}

#[test]
fn incomplete_buffer_is_never_submitted() -> Result<()> {
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    assert!(system_buffer(32, |out| Ok(out[..2].write_copy_of_slice(&[1, 2]))).is_err());
    assert_eq!(bytes(&sample(&[1, 2, 3])?)?, [1, 2, 3]);
    Ok(())
}

pub fn media_type(major: GUID, subtype: GUID) -> Result<IMFMediaType> {
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        Ok(ty)
    }
}

pub fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

#[derive(Clone, Copy)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}
impl Format {
    pub fn video_type(self, subtype: GUID) -> Result<IMFMediaType> {
        let t = media_type(MFMediaType_Video, subtype)?;
        unsafe {
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(self.width, self.height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(self.fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as _)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as _)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as _)?;
            if subtype == MFVideoFormat_H264 {
                t.SetUINT32(&MF_MT_AVG_BITRATE, self.kbps * 1000)?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as _)?;
            }
        }
        Ok(t)
    }
}

pub struct Transform {
    inner: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    input_credit: u32,
    draining: bool,
    activation: Option<IMFActivate>,
    output_buffer: Option<(u32, u32, IMFMediaBuffer)>,
}

impl Transform {
    fn start(inner: IMFTransform, activation: Option<IMFActivate>) -> Result<Self> {
        unsafe {
            let events = if activation.is_some() {
                Some(inner.cast()?)
            } else {
                None
            };
            inner.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            inner.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                inner,
                events,
                input_credit: 0,
                draining: false,
                activation,
                output_buffer: None,
            })
        }
    }
    pub fn aac() -> Result<Self> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            let input = media_type(MFMediaType_Audio, MFAudioFormat_PCM)?;
            let output = media_type(MFMediaType_Audio, MFAudioFormat_AAC)?;
            for t in [&input, &output] {
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            }
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)?;
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            mft.SetInputType(0, &input, 0).context("AAC input")?;
            mft.SetOutputType(0, &output, 0).context("AAC output")?;
            Self::start(mft, None)
        }
    }
    pub fn h264(format: Format, hardware: Option<(&IMFActivate, &IMFDXGIDeviceManager)>) -> Result<Self> {
        unsafe {
            let mft: IMFTransform = if let Some((activation, manager)) = hardware {
                let mft: IMFTransform = activation.ActivateObject()?;
                let attrs = mft.GetAttributes()?;
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                ensure!(
                    attrs.GetUINT32(&MF_SA_D3D11_AWARE)? != 0,
                    "Encoder requires CPU samples"
                );
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
                mft
            } else {
                CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)?
            };
            let codec: ICodecAPI = mft.cast()?;
            // The CPU encoder's realtime preset leaves headroom for capture and
            // compositing at 1080p60. Keep the driver's default on hardware.
            if hardware.is_none() && format.width >= 1920 && format.fps >= 60 {
                let _ = codec.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(33u32));
            }
            for (key, value) in [
                (CODECAPI_AVLowLatencyMode, VARIANT::from(true)),
                (CODECAPI_AVEncCommonRateControlMode, VARIANT::from(0u32)),
                (CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32)),
                (CODECAPI_AVEncMPVGOPSize, VARIANT::from(format.fps * 2)),
            ] {
                // Older drivers expose a subset. Also force a regular IDR from the frame clock.
                let _ = codec.SetValue(&key, &value);
            }
            mft.SetOutputType(0, &format.video_type(MFVideoFormat_H264)?, 0)
                .context("H.264 output")?;
            mft.SetInputType(0, &format.video_type(MFVideoFormat_NV12)?, 0)
                .context("NV12 input")?;
            Self::start(mft, hardware.map(|(a, _)| a.clone()))
        }
    }

    pub fn sequence_header(&self) -> Option<Vec<u8>> {
        unsafe {
            let t = self.inner.GetOutputCurrentType(0).ok()?;
            let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
            if n == 0 || n > 65536 {
                return None;
            }
            let mut data = vec![0; n as usize];
            t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut data, None).ok()?;
            Some(data)
        }
    }

    pub fn request_idr(&self) {
        unsafe {
            if let Ok(api) = self.inner.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
    }

    pub fn input(&mut self, sample: &IMFSample, ts: i64, duration: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(ts)?;
            sample.SetSampleDuration(duration)?;
            if self.events.is_some() {
                ensure!(self.input_credit > 0, "MFT not ready");
                self.input_credit -= 1;
            }
            self.inner.ProcessInput(0, sample, 0)?;
        }
        Ok(())
    }
    pub fn ready(&self) -> bool {
        self.events.is_none() || self.input_credit > 0
    }

    fn output(&mut self) -> Result<Option<IMFSample>> {
        unsafe {
            let info = self.inner.GetOutputStreamInfo(0)?;
            let mut out = MFT_OUTPUT_DATA_BUFFER::default();
            if info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                == 0
            {
                let sample = MFCreateSample()?;
                let size = info.cbSize.max(4096);
                let alignment = info.cbAlignment.saturating_sub(1);
                if self.events.is_none() {
                    // The synchronous consumer finishes reading before the next
                    // ProcessOutput. Requirements may change after any call.
                    let buffer = match &self.output_buffer {
                        Some((n, a, buffer)) if *n >= size && *a == alignment => buffer,
                        _ => {
                            &self
                                .output_buffer
                                .insert((size, alignment, MFCreateAlignedMemoryBuffer(size, alignment)?))
                                .2
                        }
                    };
                    buffer.SetCurrentLength(0)?;
                    sample.AddBuffer(buffer)?;
                } else {
                    sample.AddBuffer(&MFCreateAlignedMemoryBuffer(size, alignment)?)?;
                }
                out.pSample = ManuallyDrop::new(Some(sample));
            }
            let result = self
                .inner
                .ProcessOutput(0, std::slice::from_mut(&mut out), &mut 0);
            let sample = ManuallyDrop::take(&mut out.pSample);
            ManuallyDrop::drop(&mut out.pEvents);
            match result {
                Ok(()) if out.dwStatus & 0x300 == 0x300 => Ok(None),
                Ok(()) => Ok(sample),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let ty = self.inner.GetOutputAvailableType(0, 0)?;
                    self.inner.SetOutputType(0, &ty, 0)?;
                    Ok(None)
                }
                Err(e) => Err(e.into()),
            }
        }
    }

    #[allow(non_upper_case_globals)]
    pub fn poll(&mut self, mut emit: impl FnMut(&IMFSample) -> Result<()>) -> Result<()> {
        unsafe {
            if self.events.is_some() {
                while let Some(events) = self.events.as_ref() {
                    let event = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                        Ok(e) => e,
                        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                        Err(e) => return Err(e.into()),
                    };
                    event.GetStatus()?.ok()?;
                    match MF_EVENT_TYPE(event.GetType()? as i32) {
                        METransformNeedInput => self.input_credit += 1,
                        METransformHaveOutput => {
                            if let Some(sample) = self.output()? {
                                emit(&sample)?;
                            }
                        }
                        METransformDrainComplete => self.draining = false,
                        _ => {}
                    }
                }
            } else {
                while let Some(sample) = self.output()? {
                    emit(&sample)?;
                }
            }
        }
        Ok(())
    }
    pub fn finish(&mut self, mut emit: impl FnMut(&IMFSample) -> Result<()>) -> Result<()> {
        unsafe {
            self.inner.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.inner.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        self.draining = self.events.is_some();
        let limit = Instant::now() + Duration::from_secs(3);
        loop {
            self.poll(&mut emit)?;
            if !self.draining {
                return Ok(());
            }
            if Instant::now() >= limit {
                bail!("H.264 encoder drain timeout");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Drop for Transform {
    fn drop(&mut self) {
        unsafe {
            let _ = self.inner.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(a) = self.activation.take() {
                let _ = a.ShutdownObject();
            }
        }
    }
}
