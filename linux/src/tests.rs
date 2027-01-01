use crate::{
    engine::core::fake_server,
    session,
    settings::{Encoder, Settings, Source, destination},
};
use anyhow::Result;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

fn synthetic(dir: &std::path::Path) -> Settings {
    Settings {
        source: Source::Test,
        height: 720,
        fps: 60,
        encoder: Encoder::Cpu,
        directory: Some(dir.to_str().unwrap().to_owned()),
        seconds: Some(2),
        ..Default::default()
    }
}

#[test]
fn one_encode_three_local_receivers_and_private_recording() -> Result<()> {
    record_and_publish_locally(720, 2)
}

#[test]
#[ignore = "90 seconds of real-time 1080p60 output to loopback receivers"]
fn sustained_multistream_and_recording() -> Result<()> {
    record_and_publish_locally(1080, 90)
}

fn record_and_publish_locally(height: u32, seconds: u32) -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut s = synthetic(dir.path());
    s.height = height;
    s.seconds = Some(seconds);
    let mut receivers = Vec::new();
    for _ in 0..3 {
        let (port, receiver) = fake_server();
        // Count packets as they arrive instead of retaining three copies
        // of the entire stream until the end of the test.
        receivers.push(std::thread::spawn(move || {
            let mut counts = [0u64; 2];
            let mut last = [0u32; 2];
            for message in receiver {
                if !matches!(message.type_id, 8 | 9) || message.payload.get(1) != Some(&1) {
                    continue;
                }
                let i = usize::from(message.type_id - 8);
                assert!(message.timestamp >= last[i]);
                last[i] = message.timestamp;
                counts[i] += 1;
            }
            (counts, last)
        }));
        s.destinations.push(destination(
            &format!("rtmp://127.0.0.1:{port}/live"),
            "local-test",
            true,
        )?);
    }
    let report = session::run(s, Arc::default(), |_| {}, None)?;
    assert_eq!(report.frames, u64::from(seconds) * 60);
    // Some encoders also deliver the blocks of their own delay.
    let blocks = (u64::from(seconds) * 48_000).div_ceil(1024);
    assert!(
        (blocks..=blocks + 3).contains(&report.audio),
        "{} of {blocks} blocks",
        report.audio
    );
    assert_eq!((report.connected, report.destinations), (3, 3));
    let recording = report.recording.unwrap();
    assert_eq!(recording.dropped_packets(), 0);
    let bytes = std::fs::read(&recording.path)?;
    for tag in [b"avcC", b"mp4a", b"mdat", b"moov"] {
        assert!(bytes.windows(4).any(|s| s == tag));
    }
    for (i, rx) in receivers.into_iter().enumerate() {
        let ([audio, video], [a, v]) = rx.join().unwrap();
        println!("Receiver {i} · {video} video · {audio} audio · last timestamps {v} and {a} ms");
        // Allow a short handshake at startup, independent of session length.
        assert!(video + 20 >= report.frames && audio + 17 >= report.audio);
        assert!(a.abs_diff(v) < 125);
    }
    Ok(())
}

#[test]
fn unavailable_stream_does_not_report_success_or_expose_the_key() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut s = synthetic(dir.path());
    s.directory = None;
    s.seconds = Some(1);
    let sink = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let host = format!("rtmp://{}/live", sink.local_addr()?);
    s.destinations.push(destination(&host, "fake-local-only", true)?);
    // Close a local connection before it can complete a handshake.
    sink.set_nonblocking(true)?;
    let receiver = std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if sink.accept().is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("No connection attempted");
    });
    let result = session::run(s, Arc::default(), |_| {}, None);
    let error = result.err().expect("unpublished stream").to_string();
    assert!(error.contains("No streaming destination connected"));
    assert!(!error.contains("fake-local-only"));
    receiver.join().unwrap();
    Ok(())
}

#[test]
fn stalled_preview_does_not_block_the_recording() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut s = synthetic(dir.path());
    s.seconds = Some(1);
    let (tx, rx) = crossbeam_channel::bounded(1);
    let report = session::run(s, Arc::default(), |_| {}, Some(tx))?;
    assert!(rx.try_recv().is_ok());
    assert_eq!(report.recording.unwrap().dropped_packets(), 0);
    assert!(report.frames >= 55);
    Ok(())
}

#[test]
fn graceful_stop_flushes_the_file_and_exits() -> Result<()> {
    gst::init()?;
    let dir = tempfile::tempdir()?;
    let mut s = synthetic(dir.path());
    s.seconds = None;
    let stop = Arc::new(AtomicBool::new(false));
    let before = Instant::now();
    let report = session::run(
        s,
        stop.clone(),
        |_| stop.store(true, std::sync::atomic::Ordering::Release),
        None,
    )?;
    assert!(before.elapsed() < Duration::from_secs(8));
    assert!(report.frames > 0 && report.audio > 0);
    assert_eq!(report.recording.unwrap().dropped_packets(), 0);
    Ok(())
}

#[test]
#[ignore = "Only on a disposable Xvfb desktop"]
fn x11_recordings_release_shared_images() -> Result<()> {
    anyhow::ensure!(
        std::env::var("MIDULIVE_TEST_XVFB").as_deref() == Ok("1"),
        "Use an isolated Xvfb display for the capture test"
    );
    crate::init()?;
    let segments = || -> Result<usize> {
        Ok(std::fs::read_to_string("/proc/self/maps")?
            .lines()
            .filter(|l| l.contains("/SYSV"))
            .count())
    };
    let initial = segments()?;
    let dir = tempfile::tempdir()?;
    for _ in 0..5 {
        let mut s = synthetic(dir.path());
        s.source = Source::X11;
        s.seconds = None;
        let stop = Arc::new(AtomicBool::new(false));
        let flags = stop.clone();
        let report = session::run(
            s,
            stop,
            move |status| {
                if status.frames > 0 {
                    flags.store(true, std::sync::atomic::Ordering::Release);
                }
            },
            None,
        )?;
        assert!(report.frames > 0 && report.audio > 0);
        assert_eq!(report.recording.unwrap().dropped_packets(), 0);
        assert_eq!(segments()?, initial, "X11 image held after recording");
    }
    Ok(())
}

#[test]
#[ignore = "Requires a release build and an idle machine"]
fn compare_single_source_paths() -> Result<()> {
    let cpu = || {
        use rustix::time::{ClockId, clock_gettime};
        let t = clock_gettime(ClockId::ProcessCPUTime);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    gst::init()?;
    let dir = tempfile::tempdir()?;
    use crate::settings::VideoPath::{Composited, Queued, Serial};
    // First pass warms each path. Rotate their order for each of the
    // three measured rounds and change only the scheduling boundary.
    for desktop in [false, true] {
        let format = if desktop { "BGRx" } else { "NV12" };
        let mut order = [Serial, Queued, Composited];
        for round in 0..4 {
            for path in order {
                let mut s = synthetic(dir.path());
                s.path = path;
                s.simulate_desktop = desktop;
                s.height = 1080;
                s.seconds = Some(if round == 0 { 1 } else { 6 });
                s.offline = true;
                let expected = u64::from(s.seconds.unwrap()) * 60;
                let start = Instant::now();
                let used = cpu();
                let report = session::run(s, Arc::default(), |_| {}, None)?;
                let elapsed = start.elapsed();
                assert_eq!(report.frames, expected);
                let recording = report.recording.unwrap();
                assert_eq!(recording.dropped_packets(), 0);
                println!(
                    "1080p60 · {format} · {path:?} · {expected} frames · {} ms · {} CPU ms · {} bytes",
                    elapsed.as_millis(),
                    (cpu() - used).as_millis(),
                    std::fs::metadata(&recording.path)?.len()
                );
                std::fs::remove_file(recording.path)?;
            }
            order.rotate_left(1);
        }
    }
    Ok(())
}
