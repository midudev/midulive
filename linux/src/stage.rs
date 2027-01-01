//! The live canvas and audio mix. It keeps producing frames whatever happens to
//! the sources: each one runs in its own pipeline and only reaches this one
//! through a [`Port`], so a broken device can never stop a broadcast.
use crate::{
    engine::{audio::SAMPLE_RATE, voice::Limiter},
    graph::{LATEST, Preview},
    scene::{Pixels, Rect, Video},
};
use anyhow::{Context, Result, ensure};
use gst::{ClockTime, prelude::*};
use gst_app::{AppSink, AppSinkCallbacks, AppSrc};
use gst_video::VideoOverlayComposition;
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

/// PulseAudio delivers every 10 ms, later on a busy machine. Everything mixed
/// waits this long, so a late block is never cut.
const AUDIO_LATENCY: ClockTime = ClockTime::from_mseconds(80);
/// Raw frames waiting for the encoder. More would only add memory and delay.
const RAW_FRAMES: u64 = 4;
const RAW_SOUND: u64 = 64;

/// Every pipeline of the studio shares one clock and one origin. A timestamp
/// means the same instant in all of them.
#[derive(Clone)]
pub struct Timebase {
    clock: gst::Clock,
    base: ClockTime,
}

impl Timebase {
    pub fn start() -> Self {
        let clock = gst::SystemClock::obtain();
        let base = clock.time();
        Self { clock, base }
    }

    pub fn now(&self) -> ClockTime {
        self.clock.time().saturating_sub(self.base)
    }

    pub fn apply(&self, pipeline: &gst::Pipeline) {
        pipeline.use_clock(Some(&self.clock));
        // Without this, every change to PLAYING would pick a new origin.
        pipeline.set_start_time(ClockTime::NONE);
        pipeline.set_base_time(self.base);
    }
}

pub fn parse(text: &str) -> Result<gst::Pipeline> {
    gst::parse::launch_full(text, None, gst::ParseFlags::FATAL_ERRORS)?
        .downcast::<gst::Pipeline>()
        .ok()
        .context("Invalid media graph")
}

/// Interleaved stereo in the buffer of a 32-bit float stream.
pub fn frames_mut(bytes: &mut [u8]) -> Option<&mut [[f32; 2]]> {
    // SAFETY: every bit pattern is a valid f32, and align_to_mut only returns
    // the part with the alignment and size of a stereo frame.
    let (head, frames, tail) = unsafe { bytes.align_to_mut::<[f32; 2]>() };
    (head.is_empty() && tail.is_empty()).then_some(frames)
}

/// Where a source leaves its frames. It outlives the canvas: after a change of
/// resolution the last frame is handed to the new one.
#[derive(Default)]
pub struct Port {
    target: Mutex<Target>,
    /// Width and height of the picture. Zero while there is nothing to show.
    size: AtomicU64,
    /// Peak since the last reading, as the bits of an f32.
    peak: AtomicU32,
}

#[derive(Default)]
struct Target {
    input: Option<AppSrc>,
    last: Option<gst::Sample>,
}

impl Port {
    pub fn size(&self) -> Option<(u32, u32)> {
        match self.size.load(Ordering::Acquire) {
            0 => None,
            packed => Some(((packed >> 32) as u32, packed as u32)),
        }
    }

    /// Stop showing the source on the next frame.
    pub fn hide(&self) {
        self.size.store(0, Ordering::Release);
        self.target.lock().last = None;
    }

    /// Frames are stamped on arrival. Devices disagree about their own clocks,
    /// and the canvas always wants the latest picture it can get.
    pub fn picture(&self, sample: gst::Sample, time: &Timebase) -> Result<()> {
        let info = gst_video::VideoInfo::from_caps(sample.caps().context("Missing video format")?)?;
        let mut target = self.target.lock();
        if let Some(input) = &target.input {
            push_picture(input, &sample, time)?;
        }
        target.last = Some(sample);
        let size = u64::from(info.width()) << 32 | u64::from(info.height());
        self.size.store(size, Ordering::Release);
        Ok(())
    }

    pub fn sound(&self, sample: &gst::Sample) {
        if let Some(input) = &self.target.lock().input {
            // A full queue only happens while the mixer is being rebuilt.
            let _ = input.push_sample(sample);
        }
    }

    pub fn meter(&self, frames: &[[f32; 2]]) {
        let peak = frames.iter().flatten().fold(0f32, |top, x| top.max(x.abs()));
        let _ = self.peak.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            (peak > f32::from_bits(old)).then(|| peak.to_bits())
        });
    }

    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::AcqRel))
    }
}

fn push_picture(input: &AppSrc, sample: &gst::Sample, time: &Timebase) -> Result<()> {
    let mut buffer = sample.buffer_owned().context("Empty frame")?;
    {
        // Copies the descriptor only. The pixels stay shared.
        let frame = buffer.make_mut();
        frame.set_pts(time.now());
        frame.set_dts(ClockTime::NONE);
        frame.set_duration(ClockTime::NONE);
    }
    let _ = input.push_sample(
        &gst::Sample::builder()
            .caps(&sample.caps_owned().context("Missing video format")?)
            .buffer(&buffer)
            .build(),
    );
    Ok(())
}

/// What the next frame has to show. Applied between two frames, so a change of
/// scene is never seen half done.
#[derive(Clone, Default)]
pub struct Look {
    /// From the back to the front.
    pub layers: Vec<(u64, Rect)>,
    pub overlay: Option<VideoOverlayComposition>,
}

struct Picture {
    input: AppSrc,
    pad: gst::Pad,
    port: Arc<Port>,
    shown: Option<(Pixels, u32)>,
}

struct Canvas {
    size: (u32, u32),
    pictures: HashMap<u64, Picture>,
    look: Look,
}

impl Canvas {
    fn apply(&mut self) {
        let (w, h) = self.size;
        let canvas = f64::from(w) / f64::from(h);
        for (id, picture) in &mut self.pictures {
            let layer = self.look.layers.iter().position(|(layer, _)| layer == id);
            let next = layer.zip(picture.port.size()).map(|(z, (pw, ph))| {
                let rect = self.look.layers[z].1;
                let aspect = f64::from(pw) / f64::from(ph);
                (rect.fitted(aspect, canvas).pixels(w, h), z as u32 + 1)
            });
            if next == picture.shown {
                continue;
            }
            if let Some((at, z)) = next {
                picture.pad.set_properties(&[
                    ("xpos", &at.x),
                    ("ypos", &at.y),
                    ("width", &at.w),
                    ("height", &at.h),
                    ("zorder", &z),
                ]);
            }
            picture
                .pad
                .set_property("alpha", if next.is_some() { 1f64 } else { 0. });
            picture.shown = next;
        }
    }
}

struct Sound {
    input: AppSrc,
    pad: gst::Pad,
}

/// Raw frames on their way to an encoder, starting from zero.
pub struct Tap {
    pub video: AppSrc,
    pub audio: AppSrc,
    start: Mutex<Option<ClockTime>>,
    /// Frames the encoder had no time for.
    pub dropped: AtomicU64,
}

impl Tap {
    pub fn new(video: AppSrc, audio: AppSrc) -> Self {
        Self {
            video,
            audio,
            start: Mutex::new(None),
            dropped: AtomicU64::new(0),
        }
    }

    /// The same timeline, for an encoder that replaces another.
    pub fn resume(&self, video: AppSrc, audio: AppSrc) -> Self {
        Self {
            video,
            audio,
            start: Mutex::new(*self.start.lock()),
            dropped: AtomicU64::new(self.dropped.load(Ordering::Relaxed)),
        }
    }

    fn shifted(sample: &gst::Sample, start: ClockTime) -> Option<gst::Buffer> {
        let mut buffer = sample.buffer_owned()?;
        let pts = buffer.pts()?.checked_sub(start)?;
        let data = buffer.make_mut();
        data.set_pts(pts);
        data.set_dts(ClockTime::NONE);
        Some(buffer)
    }

    fn picture(&self, sample: &gst::Sample) {
        let start = *self
            .start
            .lock()
            .get_or_insert_with(|| sample.buffer().and_then(|b| b.pts()).unwrap_or_default());
        if self.video.current_level_buffers() >= RAW_FRAMES {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        } else if let Some(buffer) = Self::shifted(sample, start) {
            let _ = self.video.push_buffer(buffer);
        }
    }

    fn sound(&self, sample: &gst::Sample) {
        // The picture opens the timeline. Earlier sound belongs to no frame.
        let Some(start) = *self.start.lock() else {
            return;
        };
        if self.audio.current_level_buffers() < RAW_SOUND
            && let Some(buffer) = Self::shifted(sample, start)
        {
            let _ = self.audio.push_buffer(buffer);
        }
    }
}

pub struct Stage {
    pipeline: gst::Pipeline,
    video: Mutex<Video>,
    time: Timebase,
    canvas: Arc<Mutex<Canvas>>,
    sounds: Mutex<HashMap<&'static str, Sound>>,
    tap: Arc<Mutex<Option<Arc<Tap>>>>,
}

pub fn preview_size(video: &Video) -> (i32, i32) {
    if video.vertical { (540, 960) } else { (960, 540) }
}

impl Stage {
    pub fn new(video: &Video, time: Timebase) -> Result<Self> {
        let (w, h) = video.size();
        let (pw, ph) = preview_size(video);
        let fps = video.fps;
        let pipeline = parse(&format!(
            "compositor name=mix background=black force-live=true ignore-inactive-pads=true ! video/x-raw,format=NV12,width={w},height={h},framerate={fps}/1,pixel-aspect-ratio=1/1 ! overlaycomposition name=overlay ! tee name=split \
             split. ! {LATEST} ! valve name=gate drop-mode=transform-to-gap ! videorate drop-only=true ! video/x-raw,framerate=30/1 ! videoconvertscale ! video/x-raw,format=RGBA,width={pw},height={ph},pixel-aspect-ratio=1/1 ! appsink name=preview sync=false async=false enable-last-sample=false max-buffers=1 drop=true wait-on-eos=false \
             split. ! queue max-size-buffers=3 max-size-time=0 max-size-bytes=0 ! appsink name=video sync=false async=false enable-last-sample=false max-buffers=2 wait-on-eos=false \
             audiomixer name=sound force-live=true ignore-inactive-pads=true latency={} ! audio/x-raw,format=F32LE,rate={SAMPLE_RATE},channels=2,layout=interleaved ! identity name=master ! audioconvert ! audio/x-raw,format=S16LE ! appsink name=audio sync=false async=false enable-last-sample=false max-buffers=32 wait-on-eos=false",
            AUDIO_LATENCY.nseconds()
        ))?;
        time.apply(&pipeline);
        let canvas = Arc::new(Mutex::new(Canvas {
            size: (w, h),
            pictures: HashMap::new(),
            look: Look::default(),
        }));
        let element = |name: &str| pipeline.by_name(name).context("Missing canvas element");

        let state = canvas.clone();
        element("mix")?
            .static_pad("src")
            .and_then(|pad| {
                pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                    state.lock().apply();
                    gst::PadProbeReturn::Ok
                })
            })
            .context("Missing canvas output")?;
        let state = canvas.clone();
        element("overlay")?.connect("draw", false, move |_| {
            // A null composition leaves the frame untouched.
            Some(state.lock().look.overlay.clone().to_value())
        });

        // Nothing leaves above −1 dBFS, whatever the sources add up to.
        let limiter = Mutex::new(Limiter::default());
        element("master")?
            .static_pad("src")
            .and_then(|pad| {
                pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                    if let Some(buffer) = info.buffer_mut()
                        && let Ok(mut map) = buffer.make_mut().map_writable()
                        && let Some(frames) = frames_mut(&mut map)
                    {
                        limiter.lock().process(frames);
                    }
                    gst::PadProbeReturn::Ok
                })
            })
            .context("Missing audio output")?;

        let tap: Arc<Mutex<Option<Arc<Tap>>>> = Arc::default();
        for (name, picture) in [("video", true), ("audio", false)] {
            let tap = tap.clone();
            element(name)?
                .downcast::<AppSink>()
                .ok()
                .context("Missing canvas end")?
                .set_callbacks(
                    AppSinkCallbacks::builder()
                        .new_sample(move |sink| {
                            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                            let tap = tap.lock().clone();
                            match tap {
                                Some(tap) if picture => tap.picture(&sample),
                                Some(tap) => tap.sound(&sample),
                                None => {}
                            }
                            Ok(gst::FlowSuccess::Ok)
                        })
                        .build(),
                );
        }
        Ok(Self {
            pipeline,
            video: Mutex::new(video.clone()),
            time,
            canvas,
            sounds: Mutex::default(),
            tap,
        })
    }

    pub fn play(&self) -> Result<()> {
        ensure!(
            self.pipeline.set_state(gst::State::Playing).is_ok(),
            "Could not start the canvas"
        );
        Ok(())
    }

    pub fn video(&self) -> Video {
        self.video.lock().clone()
    }

    /// Encoder settings. The size and the rate of a running canvas are fixed.
    pub fn configure(&self, video: &Video) {
        *self.video.lock() = video.clone();
    }

    /// An internal failure of the canvas itself. None is expected.
    pub fn error(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        let message = bus.pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(e) => Some(e.error().to_string()),
            _ => None,
        }
    }

    fn input(&self, name: &str, mixer: &str) -> Result<(AppSrc, gst::Pad)> {
        let input = AppSrc::builder()
            .name(name)
            .format(gst::Format::Time)
            .is_live(true)
            .build();
        self.pipeline.add(&input)?;
        let mixer = self.pipeline.by_name(mixer).context("Missing mixer")?;
        let pad = mixer
            .request_pad_simple("sink_%u")
            .context("No free mixer input")?;
        input
            .static_pad("src")
            .context("Missing source output")?
            .link(&pad)?;
        Ok((input, pad))
    }

    pub fn add_picture(&self, id: u64, port: &Arc<Port>) -> Result<()> {
        let (input, pad) = self.input(&format!("picture-{id}"), "mix")?;
        input.set_max_buffers(2);
        input.set_leaky_type(gst_app::AppLeakyType::Downstream);
        // Hidden until the first frame has arrived and the scene asks for it.
        pad.set_property("alpha", 0f64);
        input.sync_state_with_parent()?;
        let mut target = port.target.lock();
        if let Some(last) = &target.last {
            push_picture(&input, last, &self.time)?;
        }
        target.input = Some(input.clone());
        self.canvas.lock().pictures.insert(
            id,
            Picture {
                input,
                pad,
                port: port.clone(),
                shown: None,
            },
        );
        Ok(())
    }

    fn detach(&self, input: &AppSrc, pad: &gst::Pad) {
        // Stop pushing before unlinking. A running source without a peer
        // would report an error for the whole canvas.
        let _ = input.set_state(gst::State::Null);
        if let Some(mixer) = pad.parent_element() {
            mixer.release_request_pad(pad);
        }
        let _ = self.pipeline.remove(input);
    }

    pub fn remove_picture(&self, id: u64) {
        let Some(picture) = self.canvas.lock().pictures.remove(&id) else {
            return;
        };
        picture.port.target.lock().input = None;
        self.detach(&picture.input, &picture.pad);
    }

    pub fn add_sound(&self, name: &'static str, port: &Arc<Port>, gain: f64) -> Result<()> {
        let (input, pad) = self.input(name, "sound")?;
        input.set_max_buffers(RAW_SOUND);
        input.set_leaky_type(gst_app::AppLeakyType::Downstream);
        pad.set_property("volume", gain);
        input.sync_state_with_parent()?;
        port.target.lock().input = Some(input.clone());
        self.sounds.lock().insert(name, Sound { input, pad });
        Ok(())
    }

    pub fn set_gain(&self, name: &str, gain: f64) {
        if let Some(sound) = self.sounds.lock().get(name) {
            sound.pad.set_property("volume", gain);
        }
    }

    pub fn remove_sound(&self, name: &str, port: &Port) {
        port.target.lock().input = None;
        let removed = self.sounds.lock().remove(name);
        if let Some(sound) = removed {
            self.detach(&sound.input, &sound.pad);
        }
    }

    pub fn show(&self, look: Look) {
        self.canvas.lock().look = look;
    }

    pub fn set_tap(&self, tap: Option<Arc<Tap>>) {
        *self.tap.lock() = tap;
    }

    pub fn preview(&self) -> Result<Preview> {
        Ok(Preview {
            sink: self
                .pipeline
                .by_name("preview")
                .and_then(|el| el.downcast().ok())
                .context("Missing preview")?,
            gate: self.pipeline.by_name("gate").context("Missing preview switch")?,
        })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Raw format on both sides of a [`Tap`].
pub fn raw_caps(video: &Video) -> (gst::Caps, gst::Caps) {
    let (w, h) = video.size();
    (
        gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .field("width", w as i32)
            .field("height", h as i32)
            .field("framerate", gst::Fraction::new(video.fps as i32, 1))
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .build(),
        gst::Caps::builder("audio/x-raw")
            .field("format", "S16LE")
            .field("rate", SAMPLE_RATE as i32)
            .field("channels", 2i32)
            .field("layout", "interleaved")
            .build(),
    )
}
