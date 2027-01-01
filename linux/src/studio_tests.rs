//! The whole studio without a window: synthetic sources, real encoders and
//! local receivers.
use crate::{
    engine::core::fake_server,
    engine::output::DestState,
    feed::Phase,
    program::Snapshot,
    scene::{Collection, Kind, Rect},
    settings::{Encoder, destination},
    studio::Studio,
};
use anyhow::{Context, Result};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "Timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn collection() -> Collection {
    let mut c = Collection::default();
    c.video.height = 720;
    c.video.fps = 30;
    c.video.kbps = 2500;
    c.video.encoder = Encoder::Cpu;
    c
}

/// A solid picture, or one whose right half is transparent.
fn picture(dir: &Path, name: &str, [r, g, b]: [u8; 3], transparent: bool) -> PathBuf {
    let image = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 320, 180).unwrap();
    image.fill(u32::from_be_bytes([r, g, b, 255]));
    if transparent {
        image.new_subpixbuf(160, 0, 160, 180).fill(0);
    }
    let path = dir.join(name);
    image.savev(&path, "png", &[]).unwrap();
    path
}

struct View {
    pixels: gst::MappedBuffer<gst::buffer::Readable>,
    stride: usize,
}

impl View {
    /// A pixel of the preview, by fraction of the canvas.
    fn at(&self, x: f64, y: f64) -> [u8; 3] {
        let (x, y) = ((x * 960.) as usize, (y * 540.) as usize);
        let i = y * self.stride + x * 4;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]]
    }
}

fn view(studio: &Studio) -> Option<View> {
    let (_, preview) = studio.preview()?;
    let sample = preview.sink.try_pull_sample(gst::ClockTime::from_mseconds(200))?;
    let buffer = sample.buffer_owned()?;
    Some(View {
        stride: buffer.size() / 540,
        pixels: buffer.into_mapped_buffer_readable().ok()?,
    })
}

fn close(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 30)
}

fn wait_pixel(studio: &Studio, (x, y): (f64, f64), color: [u8; 3]) -> View {
    let mut seen = [0; 3];
    let start = Instant::now();
    loop {
        if let Some(view) = view(studio) {
            seen = view.at(x, y);
            if close(seen, color) {
                return view;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "Expected {color:?} at {x},{y}. Got {seen:?}"
        );
    }
}

fn wait_snapshot(studio: &Studio, what: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    until(what, || Some(studio.snapshot()).filter(|s| ready(s)))
}

const RED: [u8; 3] = [220, 20, 20];
const BLUE: [u8; 3] = [20, 20, 220];
const GREEN: [u8; 3] = [20, 200, 20];
const BLACK: [u8; 3] = [0, 0, 0];

#[test]
fn layers_text_and_transparency_reach_the_canvas_in_order() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut c = collection();
    let back = c
        .add(
            "back",
            Kind::Image {
                path: picture(dir.path(), "blue.png", BLUE, false),
            },
        )
        .unwrap();
    let front = c
        .add(
            "front",
            Kind::Image {
                path: picture(dir.path(), "green.png", GREEN, false),
            },
        )
        .unwrap();
    let logo = c
        .add(
            "logo",
            Kind::Image {
                path: picture(dir.path(), "red.png", RED, true),
            },
        )
        .unwrap();
    let text = c
        .add(
            "text",
            Kind::Text {
                text: "████████".into(),
                color: 0xff_ffff,
                backdrop: false,
            },
        )
        .unwrap();
    c.layer_mut(back).unwrap().rect = Rect::FULL;
    c.layer_mut(front).unwrap().rect = Rect {
        x: 0.5,
        y: 0.5,
        w: 0.4,
        h: 0.4,
    };
    c.layer_mut(logo).unwrap().rect = Rect {
        x: 0.1,
        y: 0.1,
        w: 0.2,
        h: 0.2,
    };
    c.layer_mut(text).unwrap().visible = false;
    let studio = Studio::start()?;
    studio.update(&c);
    wait_pixel(&studio, (0.7, 0.7), GREEN);
    let v = wait_pixel(&studio, (0.15, 0.2), RED);
    assert!(
        close(v.at(0.25, 0.2), BLUE),
        "transparent half {:?}",
        v.at(0.25, 0.2)
    );
    assert!(close(v.at(0.95, 0.95), BLUE));
    assert_eq!(studio.size(front), Some((320, 180)));
    assert_eq!(studio.phase(logo), Some(Phase::Running));

    // Moving, hiding and reordering need no restart.
    let canvas = studio.canvas();
    c.layer_mut(front).unwrap().rect = Rect {
        x: 0.,
        y: 0.6,
        w: 0.4,
        h: 0.4,
    };
    studio.update(&c);
    let v = wait_pixel(&studio, (0.2, 0.8), GREEN);
    assert!(close(v.at(0.7, 0.7), BLUE));
    c.reorder(front, false);
    studio.update(&c);
    wait_pixel(&studio, (0.2, 0.8), BLUE);
    c.layer_mut(back).unwrap().visible = false;
    c.layer_mut(logo).unwrap().visible = false;
    studio.update(&c);
    let v = wait_pixel(&studio, (0.7, 0.3), BLACK);
    assert!(close(v.at(0.2, 0.8), GREEN) && close(v.at(0.15, 0.2), BLACK));

    // Another scene replaces everything at once, and the first one comes back.
    let first = c.current;
    c.add_scene("second").unwrap();
    c.place(back);
    studio.update(&c);
    let v = wait_pixel(&studio, (0.2, 0.8), BLUE);
    assert!(close(v.at(0.9, 0.1), BLUE));
    c.current = first;
    studio.update(&c);
    wait_pixel(&studio, (0.2, 0.8), GREEN);
    assert_eq!(studio.canvas(), canvas);

    // A vertical canvas is a new one and keeps the pictures it already had.
    c.video.fps = 60;
    studio.update(&c);
    until("the new canvas", || (studio.canvas() != canvas).then_some(()));
    wait_pixel(&studio, (0.2, 0.8), GREEN);
    Ok(())
}

fn probe(path: &Path, entries: &str) -> Result<String> {
    let output = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", entries, "-of", "csv=p=0"])
        .arg(path)
        .output()
        .context("ffprobe is needed for this test")?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn streaming_and_recording_start_and_stop_on_their_own() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let directory = dir.path().to_str().unwrap().to_owned();
    let (port, messages) = fake_server();
    let receiver = std::thread::spawn(move || {
        let mut times = Vec::new();
        for m in messages {
            if m.type_id == 9 && m.payload.get(1) == Some(&1) {
                times.push(m.timestamp);
            }
        }
        times
    });
    let mut c = collection();
    let test = c.add("test", Kind::Test).unwrap();
    // No camera here: the source fails again and again without consequences.
    let camera = c
        .add(
            "camera",
            Kind::Camera {
                device: "/dev/video99".into(),
            },
        )
        .unwrap();
    let studio = Studio::start()?;
    studio.update(&c);
    until("the camera to fail", || {
        matches!(studio.phase(camera), Some(Phase::Retrying(_))).then_some(())
    });

    until("the picture", || {
        (studio.phase(test) == Some(Phase::Running)).then_some(())
    });
    let url = format!("rtmp://127.0.0.1:{port}/live");
    studio.stream(vec![destination(&url, "local-test", true)?]);
    wait_snapshot(&studio, "the stream", |s| {
        s.receivers.iter().any(|r| r.state == DestState::Live)
    });
    studio.record(directory.clone());
    let s = wait_snapshot(&studio, "both outputs", |s| {
        s.recording_since.is_some() && s.fps > 0.
    });
    assert!(s.live_since.is_some() && s.encoder == Some(Encoder::Cpu));
    // Switch scenes and remove a source in the middle of both.
    let scene = c.current;
    for _ in 0..5 {
        c.add_scene("other");
        studio.update(&c);
        std::thread::sleep(Duration::from_millis(150));
        c.current = scene;
        studio.update(&c);
        std::thread::sleep(Duration::from_millis(150));
    }
    c.remove_layer(camera);
    studio.update(&c);
    std::thread::sleep(Duration::from_millis(300));
    studio.stop_record();
    let s = wait_snapshot(&studio, "the recording to end", |s| s.saved.is_some());
    assert!(s.live_since.is_some() && s.error.is_none(), "{:?}", s.error);
    let first = s.saved.unwrap();

    studio.record(directory);
    wait_snapshot(&studio, "the second recording", |s| s.recording_since.is_some());
    studio.stop_stream();
    let s = wait_snapshot(&studio, "the stream to end", |s| s.live_since.is_none());
    assert!(s.recording_since.is_some());
    std::thread::sleep(Duration::from_secs(1));
    studio.stop_record();
    let s = wait_snapshot(&studio, "everything to end", |s| !s.active());
    assert_eq!((s.dropped, s.error), (0, None));
    let second = s.saved.unwrap();
    assert_ne!(first, second);
    drop(studio);

    let times = receiver.join().unwrap();
    assert!(times.len() > 55, "{} frames", times.len());
    // Thirty frames per second without a single gap or repetition.
    for pair in times.windows(2) {
        assert!((32..=35).contains(&(pair[1] - pair[0])), "{pair:?}");
    }
    for file in [&first, &second] {
        let streams = probe(file, "stream=codec_name,duration")?;
        let mut lengths = streams
            .lines()
            .filter_map(|l| l.split(',').find_map(|v| v.parse::<f64>().ok()));
        let (a, b) = (lengths.next().unwrap(), lengths.next().unwrap());
        assert!(streams.contains("h264") && streams.contains("aac"), "{streams}");
        assert!(a > 0.9 && (a - b).abs() < 0.08, "{streams}");
        let packets = probe(file, "packet=pts_time")?;
        assert!(packets.lines().count() > 60);
    }
    Ok(())
}

/// Small pictures and webcams use other colors than HD video.
#[test]
fn recorded_colors_are_those_of_the_source() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut c = collection();
    let path = picture(dir.path(), "green.png", GREEN, false);
    c.add("small", Kind::Image { path }).unwrap();
    let studio = Studio::start()?;
    studio.update(&c);
    wait_pixel(&studio, (0.5, 0.5), GREEN);
    studio.record(dir.path().to_str().unwrap().to_owned());
    wait_snapshot(&studio, "the recording", |s| {
        s.recording_since.is_some() && s.fps > 0.
    });
    studio.stop_record();
    let s = wait_snapshot(&studio, "the file", |s| !s.active());
    let output = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(s.saved.context("No recording")?)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "crop=16:16",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()?;
    let pixel = output.stdout.get(..3).context("No picture")?;
    assert!(
        pixel.iter().zip(GREEN).all(|(a, b)| a.abs_diff(b) < 10),
        "{pixel:?} instead of {GREEN:?}"
    );
    Ok(())
}

#[test]
fn a_recording_that_fails_leaves_the_stream_alone() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let (port, messages) = fake_server();
    std::thread::spawn(move || messages.iter().count());
    let mut c = collection();
    c.video.kbps = 12_000;
    c.add("test", Kind::Test).unwrap();
    let studio = Studio::start()?;
    studio.update(&c);
    until("the canvas", || studio.canvas());
    studio.record(dir.path().to_str().unwrap().to_owned());
    wait_snapshot(&studio, "the recording", |s| {
        s.recording_since.is_some() && s.kbps == 12_000
    });
    // Both share one encode. The platform sets its maximum from here on.
    let mut twitch = destination(&format!("rtmp://127.0.0.1:{port}/live"), "local-test", true)?;
    twitch.platform = crate::config::Platform::Twitch;
    let limit = twitch.platform.max_bitrate_kbps();
    studio.stream(vec![twitch]);
    wait_snapshot(&studio, "the stream", |s| {
        s.receivers.iter().any(|r| r.state == DestState::Live)
    });
    wait_snapshot(&studio, "the limit of the platform", |s| s.kbps == limit);
    // The file goes away, as with a disk that is unplugged.
    for file in std::fs::read_dir(dir.path())? {
        std::fs::remove_file(file?.path())?;
    }
    let s = wait_snapshot(&studio, "the failed recording to end", |s| {
        s.recording_since.is_none()
    });
    assert!(s.error.is_some() && s.live_since.is_some() && !s.busy);
    studio.stop_stream();
    let s = wait_snapshot(&studio, "everything to end", |s| !s.active());
    assert!(s.error.is_some());
    Ok(())
}

#[test]
fn pictures_are_read_again_for_a_larger_canvas() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let small = gtk::gdk_pixbuf::Pixbuf::from_file(picture(dir.path(), "small.png", GREEN, false))?;
    let large = small
        .scale_simple(2400, 1350, gtk::gdk_pixbuf::InterpType::Nearest)
        .context("No memory")?;
    let path = dir.path().join("large.png");
    large.savev(&path, "png", &[])?;
    let mut c = collection();
    let id = c.add("large", Kind::Image { path }).unwrap();
    let studio = Studio::start()?;
    for (height, vertical, size) in [
        (720, false, (1280, 720)),
        (1080, false, (1920, 1080)),
        (1080, true, (1920, 1080)),
    ] {
        c.video.height = height;
        c.video.vertical = vertical;
        studio.update(&c);
        until("the picture", || (studio.size(id) == Some(size)).then_some(()));
    }
    Ok(())
}

/// Forward a connection, limiting how fast it can send while `slow` is set.
fn throttled(port: u16, kbps: u64, slow: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<u16> {
    use std::sync::atomic::Ordering;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    // Small kernel buffers, like a real uplink. Accepted sockets inherit it.
    rustix::net::sockopt::set_socket_recv_buffer_size(&listener, 16 * 1024)?;
    let local = listener.local_addr()?.port();
    std::thread::spawn(move || -> Result<()> {
        let (mut client, _) = listener.accept()?;
        let mut server = TcpStream::connect(("127.0.0.1", port))?;
        let (mut from, mut to) = (server.try_clone()?, client.try_clone()?);
        std::thread::spawn(move || std::io::copy(&mut from, &mut to));
        let mut data = [0u8; 4096];
        loop {
            let n = client.read(&mut data)?;
            if n == 0 {
                return Ok(());
            }
            if slow.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_micros(n as u64 * 8 * 1000 / kbps));
            }
            server.write_all(&data[..n])?;
        }
    });
    Ok(local)
}

#[test]
fn a_congested_network_lowers_the_bitrate_and_recovers() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    gst::init()?;
    let (port, messages) = fake_server();
    std::thread::spawn(move || messages.iter().count());
    let slow = Arc::new(AtomicBool::new(true));
    let port = throttled(port, 1200, slow.clone())?;
    let mut c = collection();
    c.video.kbps = 6000;
    let noise = c.add("noise", Kind::Noise).unwrap();
    let studio = Studio::start()?;
    studio.update(&c);
    until("the noise", || {
        (studio.phase(noise) == Some(Phase::Running)).then_some(())
    });
    studio.stream(vec![destination(
        &format!("rtmp://127.0.0.1:{port}/live"),
        "local-test",
        true,
    )?]);
    wait_snapshot(&studio, "a lower bitrate", |s| {
        s.live_since.is_some() && (1..2500).contains(&s.kbps)
    });
    slow.store(false, Ordering::Relaxed);
    let low = studio.snapshot().kbps;
    let start = Instant::now();
    // Increases wait for ten calm seconds.
    while studio.snapshot().kbps <= low {
        assert!(start.elapsed() < Duration::from_secs(20), "stuck at {low} kbps");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Needs the display and the audio server of `linux/check-devices.sh`.
#[test]
#[ignore = "Only with a disposable display and audio server"]
fn a_virtual_desktop_and_microphone_record_without_gaps() -> Result<()> {
    anyhow::ensure!(
        std::env::var("MIDULIVE_TEST_DEVICES").as_deref() == Ok("1"),
        "Use isolated virtual devices"
    );
    crate::init()?;
    let dir = tempfile::tempdir()?;
    let mut c = collection();
    let screen = c.add("desktop", Kind::X11).unwrap();
    c.mic.enabled = true;
    c.mic.voice = false;
    let studio = Studio::start()?;
    studio.update(&c);
    until("the desktop", || studio.size(screen));
    until("the microphone", || {
        (studio.sound_phase(true) == Some(Phase::Running)).then_some(())
    });
    until("the meter", || (studio.peak(true) > 0.05).then_some(()));
    assert!(
        crate::devices::microphones()
            .iter()
            .all(|d| !d.id.ends_with(".monitor"))
    );
    assert!(!crate::devices::speakers().is_empty());
    studio.record(dir.path().to_str().unwrap().to_owned());
    wait_snapshot(&studio, "the recording", |s| s.recording_since.is_some());
    std::thread::sleep(Duration::from_secs(4));
    // Louder, then silent, without touching the recording.
    c.mic.muted = true;
    studio.update(&c);
    std::thread::sleep(Duration::from_secs(1));
    studio.stop_record();
    let s = wait_snapshot(&studio, "the file", |s| !s.active());
    assert_eq!((s.dropped, s.error), (0, None));
    let file = s.saved.unwrap();
    let output = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-i"])
        .arg(&file)
        .args(["-af", "silencedetect=noise=-50dB:d=0.005", "-f", "null", "-"])
        .output()?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    let mut silences: Vec<f64> = text
        .lines()
        .filter_map(|l| {
            l.split("silence_start: ")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .filter(|start| *start > 0.2)
        .collect();
    // The encoder rings for an instant at the very moment of muting.
    silences.dedup_by(|next, start| *next - *start < 0.05);
    // Only the muted end. A late or lost block would be another silence.
    assert_eq!(silences.len(), 1, "{text}");
    assert!((3.5..5.5).contains(&silences[0]), "{silences:?}");
    Ok(())
}

/// CPU time of the whole studio for a full HD stream with a moving camera and
/// a title. Prints the result; only a release build on an idle machine counts.
#[test]
#[ignore = "Requires a release build and an idle machine"]
fn measure_a_full_hd_scene() -> Result<()> {
    use rustix::time::{ClockId, clock_gettime};
    gst::init()?;
    let cpu = || {
        let t = clock_gettime(ClockId::ProcessCPUTime);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let dir = tempfile::tempdir()?;
    for (name, layers, record) in [
        ("canvas with one source", 1, false),
        ("canvas with camera and title", 3, false),
        ("the same while recording", 3, true),
    ] {
        let mut c = collection();
        (c.video.height, c.video.fps, c.video.kbps) = (1080, 60, 6000);
        c.add("screen", Kind::Test).unwrap();
        if layers > 1 {
            let camera = c.add("camera", Kind::Noise).unwrap();
            c.layer_mut(camera).unwrap().rect = Rect {
                x: 0.72,
                y: 0.7,
                w: 0.25,
                h: 0.25,
            };
            c.add(
                "title",
                Kind::Text {
                    text: "Midulive".into(),
                    color: 0xff_ffff,
                    backdrop: true,
                },
            );
        }
        let studio = Studio::start()?;
        studio.update(&c);
        until("the canvas", || view(&studio));
        if record {
            studio.record(dir.path().to_str().unwrap().to_owned());
            wait_snapshot(&studio, "the recording", |s| s.recording_since.is_some());
        }
        std::thread::sleep(Duration::from_secs(1));
        let (start, used) = (Instant::now(), cpu());
        std::thread::sleep(Duration::from_secs(8));
        let (elapsed, used) = (start.elapsed(), cpu() - used);
        let s = studio.snapshot();
        println!(
            "1080p60 · {name} · {:.0} % of a core · {:.1} fps · {} dropped",
            used.as_secs_f64() / elapsed.as_secs_f64() * 100.,
            s.fps,
            s.dropped
        );
        if record {
            assert!(
                s.fps > 58. && s.dropped == 0,
                "{} fps, {} dropped",
                s.fps,
                s.dropped
            );
        }
    }
    Ok(())
}
