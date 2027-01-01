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
    assert!(session.threaded(), "CPU H.264 must be pipelined on this path");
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
        let messages: Vec<_> = rx.iter().collect();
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
                    Event::Notice(reason) | Event::End(Some(reason)) => anyhow::bail!("{reason}"),
                    Event::Saved(path) => {
                        assert!(std::fs::metadata(path)?.len() > 4096);
                        saved = true;
                        studio.send(Command::Stop);
                    }
                    Event::End(None) => break 'outer,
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

#[test]
fn reconnect_and_stop_recording_without_interrupting_a_healthy_stream() -> Result<()> {
    use crate::engine::core::{fake_publications, local_output};
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 320,
            height: 180,
            fps: 30,
            kbps: 700,
        },
        None,
        true,
    )?;
    let dir = tempfile::tempdir()?;
    let (healthy, receiver) = local_output(Platform::Custom, crate::config::Canvas::Main);
    let (port, restarted, cut) = fake_publications(None, 1);
    let mut shaky = Destination::new(Platform::Custom);
    shaky.server = format!("rtmp://127.0.0.1:{port}/live");
    shaky.key = "local".into();
    let mut session = Session::new(&gpu, true)?;
    session.outputs.publish(&[healthy, shaky])?;
    session.outputs.record(dir.path().to_str().unwrap())?;
    let statuses = session.outputs.live.as_ref().unwrap().statuses();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !statuses.iter().all(|s| s.state() == DestState::Live) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut file = None;
    let mut layer = None;
    let started = Instant::now();
    for index in 0..105 {
        let due = started + Duration::from_nanos(index * 1_000_000_000 / 30);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if index == 15 {
            cut.send(())?;
        }
        if index == 65 {
            file = session.detach_file();
        }
        gpu.upload(&mut layer, (1, 1), &[20, 100, (index * 2) as u8, 255])?;
        gpu.compose(layer.as_ref(), None, 0)?;
        assert!(session.video(&gpu, index)?);
        while session.audio_samples < (index + 1) * 1600 {
            session.audio(&[0; BLOCK * 2])?;
        }
    }
    session.finish()?;
    let file = file.unwrap();
    assert!(file.error().is_none(), "{:?}", file.error());
    assert_eq!(file.dropped_packets(), 0);
    assert!(std::fs::metadata(file.path)?.len() > 4096);
    let video = |m: &&crate::engine::rtmp::Message| m.type_id == 9 && m.payload.get(1) == Some(&1);
    let connected = receiver.iter().collect::<Vec<_>>();
    assert_eq!(connected.iter().filter(video).count(), 105);
    let recovered = restarted.iter().collect::<Vec<_>>();
    assert_eq!(recovered.iter().filter(|m| m.type_id == 0).count(), 2);
    let last_publish = recovered.iter().rposition(|m| m.type_id == 0).unwrap();
    let first = recovered[last_publish + 1..]
        .iter()
        .find(video)
        .expect("no frames after reconnect");
    assert_eq!(first.timestamp, 0);
    assert_eq!(first.payload[0] >> 4, 1, "restarted without an IDR");
    Ok(())
}

/// Check process-wide handles in an isolated test process so other test
/// threads opening sockets and windows cannot contaminate the count.
#[test]
#[ignore = "Run separately to sample process handles between recordings"]
fn repeated_recordings_release_windows_handles() -> Result<()> {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let handles = || -> Result<u32> {
        let mut count = 0;
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count)? };
        Ok(count)
    };
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 320,
            height: 180,
            fps: 30,
            kbps: 700,
        },
        None,
        true,
    )?;
    let dir = tempfile::tempdir()?;
    let mut layer = None;
    gpu.upload(&mut layer, (1, 1), &[29, 180, 236, 255])?;
    gpu.compose(layer.as_ref(), None, 0)?;
    let mut warm = 0;
    for cycle in 1..=55 {
        let mut session = Session::new(&gpu, true)?;
        session.outputs.record(dir.path().to_str().unwrap())?;
        for i in 0..8 {
            assert!(session.video(&gpu, i)?);
            while session.audio_samples < (i + 1) * 1600 {
                session.audio(&[0; BLOCK * 2])?;
            }
        }
        let file = session.finish()?.unwrap();
        assert_eq!(file.dropped_packets(), 0);
        std::fs::remove_file(file.path)?;
        if cycle % 10 == 5 {
            std::thread::sleep(Duration::from_millis(100));
            let count = handles()?;
            println!("{cycle} recording cycles · {count} process handles");
            if cycle == 5 {
                warm = count;
            }
        }
    }
    assert!(handles()? <= warm + 24, "Growing process handle count");
    Ok(())
}

#[test]
fn unchanged_canvas_preserves_all_frames_and_invalidates_on_change() -> Result<()> {
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 1280,
            height: 720,
            fps: 60,
            kbps: 4000,
        },
        None,
        true,
    )?;
    let dir = tempfile::tempdir()?;
    let mut layer = None;
    for reuse in [false, true] {
        let mut session = Session::new(&gpu, true)?;
        session.outputs.record(dir.path().to_str().unwrap())?;
        let initial = gpu.conversions.get();
        let start = Instant::now();
        for index in 0..120 {
            if index % 60 == 0 {
                let pixels = [0, (index * 3) as u8, 195, 255].repeat(1280 * 720);
                gpu.upload(&mut layer, (1280, 720), &pixels)?;
            }
            if !reuse || index % 60 == 0 {
                gpu.compose(layer.as_ref(), None, 0)?;
            }
            assert!(session.video(&gpu, index)?);
            while session.audio_samples < (index + 1) * 800 {
                session.audio(&[0; BLOCK * 2])?;
            }
        }
        let (file, count) = session.finish_counted()?;
        let conversions = gpu.conversions.get() - initial;
        println!(
            "Static 720p · reuse {reuse} · {count} encoded · {conversions} conversions · {} ms",
            start.elapsed().as_millis()
        );
        assert_eq!(count, 120);
        assert_eq!(conversions, if reuse { 2 } else { 120 });
        assert_eq!(file.unwrap().dropped_packets(), 0);
    }
    Ok(())
}

/// The source leaves the scene, the recording goes on and another source can
/// be chosen before it ends. Only captures windows created by this test.
#[test]
#[ignore = "Requires an interactive Windows desktop with Windows Graphics Capture"]
fn closing_the_captured_window_does_not_end_the_recording() -> Result<()> {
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
        let first = create(w!("Midulive first source"), 60)?;
        let second = create(w!("Midulive second source"), 490)?;
        let preview = create(w!("Midulive preview test"), 920)?;
        let scene = |window: windows::Win32::Foundation::HWND| Scene {
            screen: Some(Target::Window(window.0 as usize, std::process::id())),
            ..Default::default()
        };
        let dir = tempfile::tempdir()?;
        let format = Format {
            width: 1280,
            height: 720,
            fps: 30,
            kbps: 3000,
        };
        let studio = Studio::start(preview, format, scene(first), true)?;
        let (mut recording, mut lost, mut recovered, mut saved) = (false, None, false, false);
        let until = Instant::now() + Duration::from_secs(25);
        'outer: loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            for event in studio.rx.try_iter() {
                match event {
                    Event::Status(status) if status.ready && !recording => {
                        studio.send(Command::Record(dir.path().to_str().unwrap().into()));
                        recording = true;
                    }
                    Event::Status(status) if status.rec && status.ready && lost.is_none() => {
                        DestroyWindow(first)?;
                        lost = Some(None);
                    }
                    Event::VideoLost(0, reason) => {
                        println!("Lost: {reason}");
                        lost = Some(Some(Instant::now()));
                    }
                    Event::Status(status) if status.rec && matches!(lost, Some(Some(_))) => {
                        let since = lost.flatten().unwrap();
                        if !recovered && since.elapsed() > Duration::from_secs(1) {
                            assert!(!status.ready, "the recording goes on without sources");
                            studio.send(Command::Scene(scene(second)));
                            recovered = true;
                        } else if recovered && status.ready {
                            studio.send(Command::StopRecord);
                        }
                    }
                    Event::Saved(path) => {
                        assert!(std::fs::metadata(path)?.len() > 4096);
                        saved = true;
                        studio.send(Command::Stop);
                    }
                    Event::Notice(reason) | Event::End(Some(reason)) => anyhow::bail!("{reason}"),
                    Event::End(None) => break 'outer,
                    _ => {}
                }
            }
            assert!(Instant::now() < until, "lost {lost:?}, recovered {recovered}");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(studio);
        DestroyWindow(second)?;
        DestroyWindow(preview)?;
        assert!(saved && recovered);
    }
    Ok(())
}

#[test]
fn an_encoder_that_fails_is_replaced_without_ending_the_outputs() -> Result<()> {
    let _com = Apartment::new()?;
    let _media = Media::start()?;
    let gpu = Gpu::new(
        Format {
            width: 320,
            height: 180,
            fps: 30,
            kbps: 700,
        },
        None,
        true,
    )?;
    let dir = tempfile::tempdir()?;
    let (dest, receiver) = crate::engine::core::local_output(Platform::Custom, crate::config::Canvas::Main);
    let mut session = Session::new(&gpu, true)?;
    session.outputs.publish(&[dest])?;
    session.outputs.record(dir.path().to_str().unwrap())?;
    let statuses = session.outputs.live.as_ref().unwrap().statuses();
    let deadline = Instant::now() + Duration::from_secs(5);
    while statuses[0].state() != DestState::Live {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut layer = None;
    for index in 0..60 {
        if index == 25 {
            session.flush_submitted()?;
            session.continue_on_cpu(&gpu)?;
        }
        gpu.upload(&mut layer, (1, 1), &[20, 100, (index * 4) as u8, 255])?;
        gpu.compose(layer.as_ref(), None, 0)?;
        assert!(session.video(&gpu, index)?);
        while session.audio_samples < (index + 1) * 1600 {
            session.audio(&[0; BLOCK * 2])?;
        }
    }
    let file = session.finish()?.unwrap();
    assert!(file.error().is_none(), "{:?}", file.error());
    let frames: Vec<_> = receiver
        .iter()
        .filter(|m| m.type_id == 9 && m.payload.get(1) == Some(&1))
        .collect();
    assert_eq!(frames.len(), 60);
    assert_eq!(
        frames[25].payload[0] >> 4,
        1,
        "the new encoder starts with an IDR"
    );
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[0].timestamp < pair[1].timestamp)
    );
    Ok(())
}
