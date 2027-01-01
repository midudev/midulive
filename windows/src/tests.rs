use crate::{
    config::{Destination, Platform},
    engine::{core::fake_server, output::DestState},
    gpu::Gpu,
    mf::{Apartment, Format, Media},
    session::{BLOCK, Session},
};
use anyhow::Result;
use std::time::{Duration, Instant};

#[test]
fn warp_to_two_rtmp_receivers_and_mp4() -> Result<()> {
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    let format = Format {
        width: 1920,
        height: 1080,
        fps: 60,
        kbps: 6000,
    };
    let gpu = Gpu::new(format, None, true)?;
    let dir = tempfile::tempdir()?;
    let mut session = Session::new(&gpu, true)?;
    let (mut receivers, mut dests) = (Vec::new(), Vec::new());
    for i in 0..2 {
        let (port, rx) = fake_server();
        receivers.push(rx);
        let mut dest = Destination::new(Platform::Custom);
        dest.server = format!("rtmp://127.0.0.1:{port}/live");
        dest.key = format!("local{i}");
        dests.push(dest);
    }
    session.outputs.record(dir.path().to_str().unwrap())?;
    session.outputs.publish(&dests)?;
    let statuses = session.outputs.live.as_ref().unwrap().statuses();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !statuses.iter().all(|s| s.state() == DestState::Live) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut layer = None;
    let mut pip = None;
    gpu.upload(&mut pip, (1, 1), &[0, 255, 0, 255])?;
    for index in 0..120 {
        gpu.upload(&mut layer, (1, 1), &[0, 0, (index * 4) as u8, 255])?;
        gpu.compose(layer.as_ref(), pip.as_ref(), 0)?;
        assert!(session.video(&gpu, index)?);
        while session.audio_samples < (index + 1) * 800 {
            let pcm = std::array::from_fn::<_, { BLOCK * 2 }, _>(|i| if i % 100 < 50 { 3000 } else { -3000 });
            session.audio(&pcm)?;
        }
    }
    let recording = session.finish()?.unwrap();
    assert_eq!(recording.dropped_packets(), 0);
    let bytes = std::fs::read(&recording.path)?;
    if let Some(path) = std::env::var_os("MIDULIVE_TEST_MP4") {
        std::fs::copy(&recording.path, path)?;
    }
    for tag in [b"avcC", b"mp4a", b"mdat", b"moov"] {
        assert!(bytes.windows(4).any(|s| s == tag));
    }
    for rx in receivers {
        let messages: Vec<_> = rx.try_iter().collect();
        let count = |id| {
            messages
                .iter()
                .filter(|m| m.type_id == id && m.payload.get(1) == Some(&1))
                .count()
        };
        assert_eq!(count(9), 120);
        assert!(count(8) >= 88);
    }
    Ok(())
}

#[test]
fn stereo_silence_without_endpoints() {
    let mut mixer = crate::sound::Mixer::default();
    assert!(mixer.pcm().iter().all(|v| *v == 0));
}

#[test]
fn encoder_clock_does_not_accumulate_roundoff() {
    for fps in [30, 60, 48_000] {
        let units = 24 * 3600 * fps as u64;
        assert_eq!(crate::session::timestamp(units, fps), 864_000_000_000);
    }
}

/// Only captures a window created by this test, never a user's desktop.
#[test]
#[ignore = "Requires an interactive Windows desktop with Windows Graphics Capture"]
fn capture_window_resize_preview_and_record() -> Result<()> {
    use crate::{
        capture::Target,
        studio::{Command, Event, Scene, Studio},
    };
    use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    unsafe {
        let create = |title, x| {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                title,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                x,
                80,
                400,
                300,
                None,
                None,
                None,
                None,
            )
        };
        let source = create(w!("Midulive capture test"), 60)?;
        let preview = create(w!("Midulive preview test"), 490)?;
        let dir = tempfile::tempdir()?;
        let format = Format {
            width: 1280,
            height: 720,
            fps: 30,
            kbps: 3000,
        };
        let scene = Scene {
            screen: Some(Target::Window(source.0 as usize, std::process::id())),
            ..Default::default()
        };
        let studio = Studio::start(preview, format, scene, true)?;
        let mut started = None;
        let mut resized = false;
        let mut stopped = false;
        let mut saved = false;
        let until = Instant::now() + Duration::from_secs(22);
        'outer: loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            for event in studio.rx.try_iter() {
                match event {
                    Event::Status(status) if status.ready && started.is_none() => {
                        studio.send(Command::Record(dir.path().to_str().unwrap().into()));
                        started = Some(Instant::now());
                    }
                    Event::Notice(reason) => anyhow::bail!("{reason}"),
                    Event::Saved(path) => {
                        assert!(std::fs::metadata(path)?.len() > 4096);
                        saved = true;
                        studio.send(Command::Stop);
                    }
                    Event::End => break 'outer,
                    _ => {}
                }
            }
            if let Some(start) = started {
                if !resized && start.elapsed() > Duration::from_millis(800) {
                    MoveWindow(source, 60, 80, 472, 320, true)?;
                    resized = true;
                }
                if !stopped && start.elapsed() > Duration::from_secs(3) {
                    studio.send(Command::StopRecord);
                    stopped = true;
                }
            }
            assert!(Instant::now() < until, "No capture or recording completion");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(studio);
        DestroyWindow(source)?;
        DestroyWindow(preview)?;
        assert!(saved && resized);
    }
    Ok(())
}
