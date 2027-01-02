//! GStreamer owns raw frames. Only compressed access units and an optional,
//! downscaled preview cross the application boundary.
use crate::{
    engine::flv::StreamInfo,
    portal::Grant,
    settings::{Encoder, Settings, Source, VideoPath},
};
use anyhow::{Context, Result, bail, ensure};
use gst::prelude::*;
use gst_app::AppSink;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

pub const LATEST: &str = "queue max-size-buffers=2 max-size-time=0 max-size-bytes=0 leaky=downstream";
pub const NEXT: &str = "queue max-size-buffers=1 max-size-time=0 max-size-bytes=0";

/// Captured pixels to the format of the canvas. A 1440p or 4K screen costs several
/// times more than a 1080p one, and a frame that takes too long is lost. Half of
/// the processor is left for the encoder and everything else.
pub static CONVERT: LazyLock<String> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    format!("videoconvertscale n-threads={}", (cores / 2).clamp(2, 4))
});

// The same compressed ends serve a one-shot session and the studio. `async`
// depends on whether the producers wait for PLAYING.
pub const H264_END: &str = "h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=video sync=false enable-last-sample=false max-buffers=8 wait-on-eos=false";

/// Distributions disagree about which AAC encoder they ship. Arch has no
/// voaacenc, Ubuntu no fdkaacenc, and either may have the one from FFmpeg.
pub fn aac_end() -> Result<String> {
    let encoder = ["fdkaacenc", "avenc_aac", "voaacenc"]
        .into_iter()
        .find(|name| has(name))
        .context("No AAC encoder. Install the GStreamer \"bad\" plugins")?;
    Ok(format!(
        "audioconvert ! audioresample ! {encoder} name=aac bitrate=160000 ! aacparse ! audio/mpeg,mpegversion=4,stream-format=raw,rate=48000,channels=2 ! appsink name=audio sync=false enable-last-sample=false max-buffers=32 wait-on-eos=false"
    ))
}
const PREVIEW: &str = "valve name=gate drop-mode=transform-to-gap ! videorate drop-only=true ! video/x-raw,framerate=15/1 ! videoconvertscale ! video/x-raw,format=RGBA,width=640,height=360,pixel-aspect-ratio=1/1 ! appsink name=preview sync=false async=false enable-last-sample=false max-buffers=1 drop=true wait-on-eos=false";

/// Fedora ships this one instead of x264. It counts bits, not kilobits.
pub const OPENH264: &str = "openh264enc";

fn has(plugin: &str) -> bool {
    gst::ElementFactory::find(plugin).is_some()
}

impl Encoder {
    pub fn plugin(self) -> &'static str {
        match self {
            Self::Cpu if has("x264enc") || !has(OPENH264) => "x264enc",
            Self::Cpu => OPENH264,
            Self::Va => "vah264enc",
            Self::Nvidia => "nvh264enc",
            Self::Auto => "auto",
        }
    }

    pub fn resolve(self, s: &StreamInfo) -> Result<Self> {
        if self != Self::Auto {
            ensure!(has(self.plugin()), "Missing {}", self.plugin());
            return Ok(self);
        }
        for encoder in [Self::Nvidia, Self::Va, Self::Cpu] {
            if has(encoder.plugin()) && (encoder == Self::Cpu || encoder.supports(s)) {
                return Ok(encoder);
            }
        }
        bail!("No H.264 encoder. Install the GStreamer x264 or OpenH264 plugin")
    }

    fn supports(self, s: &StreamInfo) -> bool {
        // A registered plugin is not proof of an available GPU or a usable
        // encoder session. Probe the actual preset before asking for access
        // to the desktop, microphone or any network destinations.
        let description = format!(
            "videotestsrc num-buffers=1 pattern=black ! video/x-raw,format=NV12,width={},height={},framerate={}/1 ! {} ! h264parse ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=probe sync=false wait-on-eos=false",
            s.width,
            s.height,
            s.fps,
            self.description(s)
        );
        let Some(pipeline) = gst::parse::launch_full(&description, None, gst::ParseFlags::FATAL_ERRORS)
            .ok()
            .and_then(|el| el.downcast::<gst::Pipeline>().ok())
        else {
            return false;
        };
        let graph = Graph {
            pipeline,
            encoder: Some(self),
            grant: None,
            desktop_cache: None,
        };
        let Ok(sink) = graph.sink("probe") else {
            return false;
        };
        let Some(bus) = graph.pipeline.bus() else {
            return false;
        };
        graph.pipeline.set_state(gst::State::Playing).is_ok()
            && bus
                .timed_pop_filtered(
                    gst::ClockTime::from_seconds(3),
                    &[gst::MessageType::Eos, gst::MessageType::Error],
                )
                .is_some_and(|msg| msg.type_() == gst::MessageType::Eos)
            && sink.try_pull_sample(gst::ClockTime::ZERO).is_some()
    }

    pub fn description(self, s: &StreamInfo) -> String {
        let gop = s.fps * 2;
        let mode = match self {
            Self::Cpu if self.plugin() == OPENH264 => {
                return format!(
                    "videoconvertscale n-threads=2 ! video/x-raw,format=I420 ! {OPENH264} name=encoder bitrate={} gop-size={gop} rate-control=bitrate complexity=low scene-change-detection=false",
                    s.video_kbps * 1000
                );
            }
            Self::Nvidia => format!("gop-size={gop} bframes=0 zerolatency=true rc-mode=cbr"),
            Self::Va => format!("key-int-max={gop} b-frames=0 rate-control=cbr"),
            Self::Cpu => {
                // Zero-latency x264 uses slices per frame. Additional slices
                // beyond eight cost CPU and bits at our maximum of 1080p.
                // Keep x264's own selection for smaller or constrained hosts.
                let threads = if std::thread::available_parallelism().is_ok_and(|n| n.get() > 8) {
                    8
                } else {
                    0
                };
                format!(
                    "key-int-max={gop} bframes=0 tune=zerolatency speed-preset=superfast byte-stream=true threads={threads}"
                )
            }
            Self::Auto => unreachable!(),
        };
        format!("{} name=encoder bitrate={} {mode}", self.plugin(), s.video_kbps)
    }
}

fn audio(s: &Settings, preroll: bool) -> Result<String> {
    let pulse = |monitor: bool| {
        let device = if monitor { "device=@DEFAULT_MONITOR@" } else { "" };
        format!(
            "pulsesrc {device} provide-clock=false buffer-time=80000 latency-time=10000 ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2,format=S16LE ! mix."
        )
    };
    let source = match (s.mic, s.system) {
        (mic, system) if mic || system => {
            // A sleeping playback sink may send no samples at all. Keep the
            // pipeline clock independent of Pulse and mix silence until it wakes.
            let mic = if mic { pulse(false) } else { String::new() };
            let system = if system { pulse(true) } else { String::new() };
            format!(
                "{mic} {system} audiomixer name=mix force-live=true ignore-inactive-pads=true latency=20000000"
            )
        }
        _ => {
            let wave = if s.diagnostic {
                "sine volume=0.1"
            } else {
                "silence"
            };
            let limit = if s.source == Source::Test && !s.overlay {
                s.seconds
                    .map(|secs| format!("num-buffers={}", (u64::from(secs) * 48_000).div_ceil(1024)))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            format!(
                "audiotestsrc wave={wave} is-live={} samplesperbuffer=1024 {limit}",
                s.realtime()
            )
        }
    };
    let codec = aac_end()?;
    Ok(format!(
        "{source} ! audio/x-raw,rate=48000,channels=2,format=S16LE ! {codec} async={preroll}"
    ))
}

fn video(s: &Settings) -> String {
    let info = s.info();
    // A standalone preview doesn't need an encoder-sized canvas or a YUV
    // round trip. Negotiate the actual preview dimensions at the source.
    let (w, h, fps, format) = if s.recording_or_live() {
        (info.width, info.height, info.fps, "NV12")
    } else {
        (640, 360, 15, "RGBA")
    };
    let caps =
        format!("video/x-raw,format={format},width={w},height={h},pixel-aspect-ratio=1/1,framerate={fps}/1");
    let camera = "v4l2src name=camera do-timestamp=true ! video/x-raw";
    let convert = CONVERT.as_str();
    let variable_rate = |source: &str| {
        format!(
            "{source} ! {LATEST} ! videorate drop-only=true max-rate={fps} ! {convert} ! video/x-raw,format={format},width={w},height={h},pixel-aspect-ratio=1/1 ! videorate skip-to-first=true max-duplication-time=1000000000 ! {caps}"
        )
    };
    let main = match s.source {
        Source::Test => {
            let limit = s
                .seconds
                .filter(|_| !s.mic && !s.system)
                .map(|sec| format!("num-buffers={}", sec * fps))
                .unwrap_or_default();
            let source = format!("videotestsrc pattern=ball is-live={} {limit}", s.realtime());
            #[cfg(test)]
            let source = if s.simulate_desktop {
                format!(
                    "{source} ! video/x-raw,format=BGRx,width={w},height={h},framerate={fps}/1 ! videoconvertscale n-threads=2"
                )
            } else {
                source
            };
            format!("{source} ! {caps}")
        }
        Source::X11 => format!(
            "ximagesrc name=screen use-damage=true ! video/x-raw,framerate={fps}/1 ! {LATEST} ! {convert} name=desktop_convert ! {caps}"
        ),
        // Duplicate already-converted buffers when a camera has a lower rate.
        Source::Camera => variable_rate(camera),
        // Pace the most recent converted frame, even on an idle desktop.
        // A sparse keepalive also wakes pipewiresrc to notice a lost node
        // if a portal backend crashes without sending Session.Closed.
        Source::Portal => format!(
            "pipewiresrc name=screen keepalive-time=500 ! {LATEST} ! {convert} ! video/x-raw,format={format},width={w},height={h},pixel-aspect-ratio=1/1 ! imagefreeze is-live=true allow-replace=true ! {caps}"
        ),
    };
    // Avoid a second full-frame pass entirely when there is no overlay.
    if s.video_path() != VideoPath::Composited {
        return main;
    }
    let overlay = if s.overlay {
        let (cw, ch) = (w / 4, h / 4);
        format!(
            "{camera} ! {LATEST} ! videoconvertscale ! video/x-raw,format={format},width={cw},height={ch} ! mix_video.sink_1"
        )
    } else {
        String::new()
    };
    let position = if s.overlay {
        format!(
            "sink_1::xpos={} sink_1::ypos={} sink_1::zorder=1",
            w * 3 / 4 - 24,
            h * 3 / 4 - 24
        )
    } else {
        String::new()
    };
    format!("{main} ! mix_video.sink_0 {overlay} compositor name=mix_video {position} ! {caps}")
}

// Only enums, bounded numeric values and static strings go through the parser.
// Network data, recording paths and device names never enter the graph text.
fn description(s: &Settings, encoder: Option<Encoder>, preview: bool) -> Result<String> {
    let source = video(s);
    let Some(encoder) = encoder else {
        return Ok(format!("{source} ! {PREVIEW}"));
    };
    let preview_path = if preview {
        format!("tee name=split split. ! {LATEST} ! {PREVIEW} split. ! {NEXT} !")
    } else if encoder == Encoder::Cpu && s.source != Source::Portal && s.video_path() == VideoPath::Queued {
        // The compositor normally supplies a scheduling boundary. Without
        // one, conversion of frame N+1 would wait for H.264 of frame N.
        format!("{NEXT} !")
    } else {
        String::new()
    };
    let codec = encoder.description(&s.info());
    // Let both offline sinks preroll asynchronously. A fast non-live source
    // can fill its queue before set_state(Playing) returns. Live producers
    // wait for PLAYING and need the original clock from the very first frame.
    let preroll = !s.realtime();
    Ok(format!(
        "{source} ! {preview_path} {codec} ! {H264_END} async={preroll} {}",
        audio(s, preroll)?
    ))
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub struct Preview {
    pub sink: AppSink,
    pub gate: gst::Element,
}

pub struct Graph {
    pub pipeline: gst::Pipeline,
    pub encoder: Option<Encoder>,
    // Drop only after the pipeline has released its PipeWire connection.
    pub grant: Option<Grant>,
    pub desktop_cache: Option<crate::desktop_cache::Handle>,
}

impl Graph {
    pub fn new(s: &Settings, preview: bool, stop: &AtomicBool) -> Result<Self> {
        let encoder = if s.recording_or_live() {
            Some(s.encoder.resolve(&s.info())?)
        } else {
            None
        };
        ensure!(preview || encoder.is_some(), "Select a recording or stream");
        let text = description(s, encoder, preview)?;
        let pipeline = gst::parse::launch_full(&text, None, gst::ParseFlags::FATAL_ERRORS)?
            .downcast::<gst::Pipeline>()
            .ok()
            .context("Invalid media graph")?;
        if let Some(camera) = pipeline.by_name("camera") {
            camera.set_property("device", format!("/dev/video{}", s.camera));
        }
        let desktop_cache = (s.source == Source::X11)
            .then(|| crate::desktop_cache::install(&pipeline))
            .transpose()?;
        let grant = if s.source == Source::Portal {
            let (grant, _) = Grant::request(stop, None)?;
            pipeline.use_clock(Some(&gst::SystemClock::obtain()));
            let fps = if encoder.is_some() { s.fps } else { 15 };
            grant.configure(
                &pipeline.by_name("screen").context("Missing screen source")?,
                Arc::new(AtomicU32::new(fps)),
            )?;
            Some(grant)
        } else {
            None
        };
        ensure!(!stop.load(Ordering::Acquire), "Capture cancelled");
        Ok(Self {
            pipeline,
            encoder,
            grant,
            desktop_cache,
        })
    }

    pub fn sink(&self, name: &str) -> Result<AppSink> {
        self.pipeline
            .by_name(name)
            .and_then(|el| el.downcast().ok())
            .context("Missing media sink")
    }

    pub fn drain(&self) -> Result<()> {
        // A force-live audio mixer can keep producing silence past upstream
        // EOS on GStreamer 1.24. End each codec directly and drain both
        // compressed queues concurrently with the two serialized events.
        for name in ["encoder", "aac"] {
            let codec = self.pipeline.by_name(name).context("Missing encoder")?;
            codec.call_async(|codec| {
                codec.send_event(gst::event::Eos::new());
            });
        }
        Ok(())
    }

    pub fn preview(&self) -> Result<Preview> {
        Ok(Preview {
            sink: self.sink("preview")?,
            gate: self.pipeline.by_name("gate").context("Missing preview switch")?,
        })
    }
}
impl Drop for Graph {
    fn drop(&mut self) {
        self.desktop_cache.take();
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gst::ClockTime;

    #[test]
    fn both_tracks_preroll_before_bounded_queues_can_fill() -> Result<()> {
        gst::init()?;
        let mut settings = Settings {
            source: Source::Test,
            encoder: Encoder::Cpu,
            directory: Some("/unused".into()),
            height: 720,
            seconds: Some(1),
            ..Default::default()
        };
        let live = Graph::new(&settings, false, &AtomicBool::new(false))?;
        for track in ["audio", "video"] {
            assert!(!live.sink(track)?.property::<bool>("async"));
        }
        drop(live);
        settings.offline = true;
        let graph = Graph::new(&settings, false, &AtomicBool::new(false))?;
        let tracks = [graph.sink("audio")?, graph.sink("video")?];
        for sink in &tracks {
            assert!(sink.property::<bool>("async"));
            sink.set_max_buffers(1);
        }
        graph.pipeline.set_state(gst::State::Paused)?;
        let (ready, state, _) = graph.pipeline.state(ClockTime::from_seconds(5));
        ready?;
        assert_eq!(state, gst::State::Paused);
        for sink in tracks {
            assert!(sink.try_pull_preroll(ClockTime::ZERO).is_some());
        }
        Ok(())
    }

    #[test]
    fn test_encoder_preset_with_a_real_access_unit() -> Result<()> {
        gst::init()?;
        assert!(Encoder::Cpu.supports(&Settings::default().info()));
        Ok(())
    }

    #[test]
    fn all_device_combinations_parse_without_starting_capture() -> Result<()> {
        gst::init()?;
        for source in [Source::Portal, Source::Camera, Source::X11, Source::Test] {
            for (mic, system) in [(true, true), (false, true), (true, false), (false, false)] {
                let s = Settings {
                    source,
                    mic,
                    system,
                    overlay: matches!(source, Source::Portal | Source::X11),
                    directory: Some("/unused".into()),
                    ..Default::default()
                };
                let graph = description(&s, Some(Encoder::Cpu), true)?;
                let pipeline = gst::parse::launch_full(&graph, None, gst::ParseFlags::FATAL_ERRORS)?;
                assert_eq!(pipeline.current_state(), gst::State::Null);
            }
        }
        Ok(())
    }

    #[test]
    fn a_single_portal_frame_keeps_video_paced_without_more_input() -> Result<()> {
        gst::init()?;
        let s = Settings {
            source: Source::Portal,
            height: 720,
            directory: Some("/unused".into()),
            ..Default::default()
        };
        let source = video(&s).replace(
            "pipewiresrc name=screen keepalive-time=500",
            "videotestsrc num-buffers=1 pattern=green ! video/x-raw,format=BGRx,width=1280,height=720,framerate=0/1",
        );
        let text =
            format!("{source} ! appsink name=out sync=false async=false max-buffers=1 wait-on-eos=false");
        let graph = Graph {
            pipeline: gst::parse::launch_full(&text, None, gst::ParseFlags::FATAL_ERRORS)?
                .downcast::<gst::Pipeline>()
                .unwrap(),
            encoder: None,
            grant: None,
            desktop_cache: None,
        };
        let out = graph.sink("out")?;
        graph.pipeline.set_state(gst::State::Playing)?;
        let mut last = None;
        for _ in 0..6 {
            let frame = out
                .try_pull_sample(ClockTime::from_seconds(2))
                .context("Stalled desktop")?;
            let pts = frame.buffer().unwrap().pts().unwrap();
            assert!(last.is_none_or(|t| pts > t));
            last = Some(pts);
        }
        Ok(())
    }

    #[test]
    fn synthetic_lower_rate_camera_and_overlay_negotiate_nv12() -> Result<()> {
        gst::init()?;
        // Exercise the same filters and compositor with deterministic raw
        // samples. No real device is opened on development or CI machines.
        for overlay in [false, true] {
            let s = Settings {
                source: if overlay { Source::X11 } else { Source::Camera },
                overlay,
                directory: Some("/unused".into()),
                ..Default::default()
            };
            let graph = video(&s)
                .replace("v4l2src name=camera do-timestamp=true ! video/x-raw",
                    "videotestsrc is-live=true num-buffers=12 pattern=green ! video/x-raw,format=YUY2,width=640,height=480,framerate=30/1")
                .replace("ximagesrc name=screen use-damage=true", "videotestsrc is-live=true num-buffers=24 pattern=blue");
            let graph = format!("{graph} ! appsink name=out sync=false wait-on-eos=false max-buffers=1");
            let pipeline = gst::parse::launch_full(&graph, None, gst::ParseFlags::FATAL_ERRORS)?
                .downcast::<gst::Pipeline>()
                .unwrap();
            let graph = Graph {
                pipeline,
                encoder: None,
                grant: None,
                desktop_cache: None,
            };
            let sink = graph.sink("out")?;
            graph.pipeline.set_state(gst::State::Playing)?;
            let sample = sink
                .try_pull_sample(ClockTime::from_seconds(3))
                .context("Missing camera frame")?;
            let info = gst_video::VideoInfo::from_caps(sample.caps().unwrap())?;
            assert_eq!(info.format(), gst_video::VideoFormat::Nv12);
            assert_eq!((info.width(), info.height()), (1920, 1080));
            assert_eq!(info.fps(), gst::Fraction::new(60, 1));
            if overlay {
                // The two live inputs can start at different times. Verify
                // the overlay is visible on several successive frames.
                for n in 1..=8 {
                    let frame = sink
                        .try_pull_sample(ClockTime::from_seconds(2))
                        .context("Missing overlay")?;
                    if n >= 5 {
                        let plane = frame.buffer().unwrap().map_readable()?;
                        let at = |x, y| plane[y * 1920usize + x];
                        assert!(at(1660usize, 900usize) > at(300usize, 300usize));
                    }
                }
            }
        }
        Ok(())
    }
}
