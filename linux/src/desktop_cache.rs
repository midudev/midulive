//! ximagesrc can deliver an unchanged image at every requested tick. Keep
//! one before/after pair around the synchronous, one-in one-out converter.
//! Only the timestamp descriptor is new on an exact cache hit.
use anyhow::{Context, Result};
use gst::prelude::*;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
struct Cache {
    input: Option<gst::Buffer>,
    converted: Option<gst::Buffer>,
    misses: u8,
    skip: u8,
}

fn same(a: &gst::Buffer, b: &gst::Buffer) -> bool {
    if a.size() != b.size() || a.n_memory() != 1 || b.n_memory() != 1 {
        return false;
    }
    match (a.map_readable(), b.map_readable()) {
        (Ok(previous), Ok(current)) => previous.as_slice() == current.as_slice(),
        _ => false,
    }
}

impl Cache {
    fn lookup(&mut self, frame: &gst::Buffer) -> Option<gst::Buffer> {
        if self.skip != 0 {
            self.skip -= 1;
            return None;
        }
        if frame.size() > 4096 * 2160 * 4 {
            *self = Self::default();
            return None;
        }
        if let (Some(input), Some(converted)) = (&self.input, &self.converted) {
            if same(input, frame) {
                let mut output = converted.clone();
                let flags = gst::BufferCopyFlags::TIMESTAMPS | gst::BufferCopyFlags::FLAGS;
                if frame.copy_into(output.make_mut(), flags, ..).is_ok() {
                    self.misses = 0;
                    return Some(output);
                }
            }
            self.misses += 1;
            if self.misses >= 3 {
                // A moving display should not pay for a full comparison on
                // every tick. Probe again after a short cooldown.
                *self = Self {
                    skip: 12,
                    ..Self::default()
                };
                return None;
            }
        }
        self.input = Some(frame.clone());
        self.converted = None;
        None
    }
}

pub struct Handle(Arc<Mutex<Option<Cache>>>);

impl Drop for Handle {
    fn drop(&mut self) {
        // Release the XImage while the display is still open. Holding it
        // through ximagesrc's transition to NULL can strand a SysV segment.
        self.0.lock().take();
    }
}

pub fn install(pipeline: &gst::Pipeline) -> Result<Handle> {
    let filter = pipeline
        .by_name("desktop_convert")
        .context("Missing X11 converter")?;
    let sink = filter.static_pad("sink").context("Missing converter input")?;
    let output = filter.static_pad("src").context("Missing converter output")?;
    let cache = Arc::new(Mutex::new(Some(Cache::default())));
    let handle = Handle(cache.clone());
    let store = cache.clone();
    output
        .add_probe(
            gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_UPSTREAM,
            move |_, info| {
                let mut locked = store.lock();
                let Some(state) = locked.as_mut() else {
                    return gst::PadProbeReturn::Ok;
                };
                if let Some(frame) = info.buffer() {
                    if state.input.is_some() && state.converted.is_none() {
                        state.converted = Some(frame.clone());
                    }
                } else if info
                    .event()
                    .is_some_and(|e| e.type_() == gst::EventType::Reconfigure)
                {
                    *state = Cache::default();
                }
                gst::PadProbeReturn::Ok
            },
        )
        .context("Failed to monitor X11 output")?;
    sink.add_probe(
        gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::EVENT_FLUSH,
        move |_, info| {
            let mut locked = cache.lock();
            let Some(state) = locked.as_mut() else {
                return gst::PadProbeReturn::Ok;
            };
            let Some(frame) = info.buffer() else {
                // Always renegotiate on new caps, stream segments and flushes.
                *state = Cache::default();
                return gst::PadProbeReturn::Ok;
            };
            if frame.flags().contains(gst::BufferFlags::DISCONT) || output.needs_reconfigure() {
                *state = Cache::default();
                return gst::PadProbeReturn::Ok;
            }
            let cached = state.lookup(frame);
            drop(locked);
            if let Some(buffer) = cached {
                info.take_buffer();
                // The converter's output pad preserves downstream backpressure.
                // Never hold the cache lock while running downstream code.
                info.flow_res = output.push(buffer);
                return gst::PadProbeReturn::Handled;
            }
            gst::PadProbeReturn::Ok
        },
    )
    .context("Failed to monitor X11 input")?;
    Ok(handle)
}

#[test]
fn identical_pixels_reuse_conversion_but_keep_timestamps_and_final_pixel_changes() -> Result<()> {
    use crate::graph::Graph;
    use gst::ClockTime;
    use std::sync::atomic::{AtomicUsize, Ordering};
    gst::init()?;
    let mut graph = Graph {
        pipeline: gst::parse::launch_full(
            "appsrc name=input format=time caps=video/x-raw,format=BGRx,width=64,height=36,framerate=60/1 ! videoconvertscale name=desktop_convert ! video/x-raw,format=NV12 ! appsink name=out max-buffers=1 sync=false async=false wait-on-eos=false",
            None,
            gst::ParseFlags::FATAL_ERRORS,
        )?.downcast::<gst::Pipeline>().unwrap(),
        encoder: None,
        grant: None,
        desktop_cache: None,
    };
    graph.desktop_cache = Some(install(&graph.pipeline)?);
    let source = graph
        .pipeline
        .by_name("input")
        .unwrap()
        .downcast::<gst_app::AppSrc>()
        .unwrap();
    let sink = graph.sink("out")?;
    let conversions = Arc::new(AtomicUsize::new(0));
    let count = conversions.clone();
    graph
        .pipeline
        .by_name("desktop_convert")
        .unwrap()
        .static_pad("sink")
        .unwrap()
        .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        })
        .unwrap();
    graph.pipeline.set_state(gst::State::Playing)?;
    let mut previous = 0;
    for (n, white) in [false, false, false, true, true, false, false]
        .into_iter()
        .enumerate()
    {
        let ts = ClockTime::from_nseconds(n as u64 * 1_000_000_000 / 60);
        let mut pixels = vec![0; 64 * 36 * 4];
        if white {
            pixels[(64 * 36 - 1) * 4..].fill(255);
        }
        let mut frame = gst::Buffer::from_mut_slice(pixels);
        let buffer = frame.make_mut();
        buffer.set_pts(ts);
        buffer.set_duration(ClockTime::from_nseconds(16_666_666));
        if n == 6 {
            buffer.set_flags(gst::BufferFlags::DISCONT);
        }
        source.push_buffer(frame)?;
        let sample = sink
            .try_pull_sample(ClockTime::from_seconds(2))
            .context("Missing X11 conversion")?;
        let frame = sample.buffer().unwrap();
        assert_eq!(frame.pts(), Some(ts));
        assert_eq!(frame.duration(), Some(ClockTime::from_nseconds(16_666_666)));
        let data = frame.map_readable()?;
        assert_eq!(data[64 * 36 - 1] > 128, white);
        let now = conversions.load(Ordering::Relaxed);
        if n == 2 || n == 4 {
            assert_eq!(previous, now);
        }
        if n == 3 || n == 5 || n == 6 {
            assert_eq!(previous + 1, now);
        }
        previous = now;
    }
    source.end_of_stream()?;
    Ok(())
}
