use super::*;
use super::test_server::{local_output, stream_config};
use crate::config::Platform;
use crate::engine::flv::Amf;

/// Kick no admite los 10 Mbps del lienzo: al sumarlo en pleno directo baja
/// el bitrate, y el dinámico no lo vuelve a subir.
#[test]
fn adding_kick_mid_stream_lowers_the_canvas_bitrate() {
    let mut config = stream_config();
    config.output.video_bitrate_kbps = 10_000;
    config.output.dynamic_bitrate = true;
    let (youtube, _youtube) = local_output(Platform::YouTube, Canvas::Main);
    config.destinations = vec![youtube];
    let (engine, _preview) = Engine::new(&config);
    engine.start_stream(&config).unwrap();
    let bitrates = || {
        let guard = engine.inner.outputs.session.lock();
        let p = guard.as_ref().unwrap().pipelines[0].as_ref().unwrap();
        (p.encoder.bitrate_kbps(), p.governor.as_ref().unwrap().lock().target)
    };
    assert_eq!(bitrates(), (10_000, 10_000));
    let (kick, _kick) = local_output(Platform::Kick, Canvas::Main);
    engine.add_destination(&kick, &config).unwrap();
    assert_eq!(bitrates(), (8_000, 8_000));
    engine.remove_destination(kick.id);
    assert_eq!(bitrates(), (10_000, 10_000));
    engine.stop_stream();
    engine.shutdown();
}

#[test]
fn removing_an_initial_vertical_destination_restores_only_that_canvas() {
    let mut config = stream_config();
    config.vertical.enabled = true;
    config.vertical.bitrate_kbps = 10_000;
    config.output.video_bitrate_kbps = 12_000;
    config.output.dynamic_bitrate = false;
    let (main, _rx1) = local_output(Platform::YouTube, Canvas::Main);
    let (vertical, _rx2) = local_output(Platform::YouTube, Canvas::Vertical);
    let (tiktok, _rx3) = local_output(Platform::TikTok, Canvas::Vertical);
    config.destinations = vec![main, vertical, tiktok];
    let (engine, _preview) = Engine::new(&config);
    engine.start_stream(&config).unwrap();
    let rates = || engine.stats().bitrates.iter().map(|b| (b.canvas, b.current, b.target)).collect::<Vec<_>>();
    assert_eq!(rates(), [(Canvas::Main, 12_000, 12_000), (Canvas::Vertical, 6_000, 6_000)]);
    engine.remove_destination(config.destinations[2].id);
    assert_eq!(rates(), [(Canvas::Main, 12_000, 12_000), (Canvas::Vertical, 10_000, 10_000)]);
    engine.shutdown();
    engine.wait_for_outputs();
}

#[test]
fn secondary_aac_follows_the_last_instagram_across_canvases() {
    let files = tempfile::tempdir().unwrap();
    let mut config = stream_config();
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    config.output.record_quality = crate::config::RecordQuality::SameAsStream;
    config.vertical.enabled = true;
    let (youtube, _yt) = local_output(Platform::YouTube, Canvas::Main);
    let (main, _first) = local_output(Platform::Instagram, Canvas::Main);
    let (vertical, _second) = local_output(Platform::Instagram, Canvas::Vertical);
    let (again, _third) = local_output(Platform::Instagram, Canvas::Vertical);
    config.destinations = vec![youtube, main, vertical];
    let (engine, _preview) = Engine::new(&config);
    let rates = || engine.inner.mixer.active_rates();
    engine.start_record(&config).unwrap();
    engine.start_stream(&config).unwrap();
    assert_eq!(rates(), [48_000, 44_100]);
    engine.remove_destination(config.destinations[1].id);
    assert_eq!(rates(), [48_000, 44_100]);
    engine.remove_destination(config.destinations[2].id);
    assert_eq!(rates(), [48_000]);
    engine.add_destination(&again, &config).unwrap();
    assert_eq!(rates(), [48_000, 44_100]);
    engine.stop_stream();
    assert_eq!(rates(), [48_000]);
    assert!(engine.is_recording());
    engine.shutdown();
    engine.wait_for_outputs();
    assert!(rates().is_empty());
}

#[test]
fn recording_first_uses_actual_destinations_and_recovers_the_canvas_target() {
    let files = tempfile::tempdir().unwrap();
    for dynamic in [true, false] {
        let mut config = stream_config();
        config.output.video_bitrate_kbps = 10_000;
        config.output.dynamic_bitrate = dynamic;
        config.output.record_dir = files.path().to_string_lossy().into_owned();
        config.output.record_quality = crate::config::RecordQuality::SameAsStream;
        let (engine, _preview) = Engine::new(&config);
        engine.start_record(&config).unwrap();
        let check = |current, target| {
            let stats = engine.stats();
            assert_eq!(stats.bitrates, [stats::CanvasBitrate { canvas: Canvas::Main, current, target }]);
            let guard = engine.inner.outputs.session.lock();
            let p = guard.as_ref().unwrap().pipelines[0].as_ref().unwrap();
            assert_eq!(p.governor.as_ref().map(|g| g.lock().target), dynamic.then_some(target));
        };
        check(10_000, 10_000);
        let (kick, rx) = local_output(Platform::Kick, Canvas::Main);
        let (facebook, _facebook_rx) = local_output(Platform::Facebook, Canvas::Main);
        let (youtube, _youtube_rx) = local_output(Platform::YouTube, Canvas::Main);
        config.destinations = vec![kick, facebook, youtube];
        engine.start_stream(&config).unwrap();
        check(8_000, 8_000);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut metadata = false;
        loop {
            let msg = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            if msg.type_id == 18 {
                let values = flv::amf_decode_all(&msg.payload);
                let rate = values.iter().find_map(|v| v.get("videodatarate")).and_then(Amf::as_f64);
                assert_eq!(rate, Some(8_000.));
                metadata = true;
            }
            if msg.type_id == 8 && msg.payload.get(1) == Some(&1) {
                assert!(metadata);
                break;
            }
        }
        engine.remove_destination(config.destinations[0].id);
        check(9_000, 9_000);
        {
            let guard = engine.inner.outputs.session.lock();
            assert!(guard.as_ref().unwrap().pipelines[0].as_ref().unwrap().encoder.set_bitrate(5_000));
        }
        adapt_bitrate(&engine.inner, Instant::now());
        check(if dynamic { 5_000 } else { 9_000 }, 9_000);
        engine.remove_destination(config.destinations[1].id);
        check(if dynamic { 5_000 } else { 10_000 }, 10_000);
        engine.stop_stream();
        check(10_000, 10_000);
        assert!(engine.is_recording());
        engine.shutdown();
        engine.wait_for_outputs();
        assert!(engine.stats().record_error.is_none());
    }
}

#[test]
fn recording_quality_uses_dedicated_high_bitrate_encoder_and_releases_cleanly() {
    use crate::config::{RecordCodec, RecordQuality};
    let files = tempfile::tempdir().unwrap();
    for (codec, expected_kind) in [
        (RecordCodec::Hevc, EncoderKind::HevcHardware),
        (RecordCodec::H264, EncoderKind::H264Hardware),
    ] {
        let mut cfg = Config::default();
        cfg.audio.mic_enabled = false;
        cfg.audio.system_enabled = false;
        cfg.video.width = 1280;
        cfg.video.height = 720;
        cfg.video.fps = 30;
        cfg.output.video_bitrate_kbps = 2500;
        cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
        cfg.output.record_quality = RecordQuality::High;
        cfg.output.record_codec = codec;
        // Un Intel sin HEVC por hardware graba en H.264.
        let hevc = codec == RecordCodec::Hevc && crate::engine::video_encoder::hevc_available();
        let expected_kind = if hevc { expected_kind } else { EncoderKind::H264Hardware };

        let (engine, _preview) = Engine::new(&cfg);
        let path = engine.start_record(&cfg).unwrap().path;
        {
            let guard = engine.inner.outputs.session.lock();
            let session = guard.as_ref().unwrap();
            assert!(session.pipelines[0].is_none(), "no crea pipeline de emisión sólo por grabar");
            let rec = session.recording.as_ref().expect("codificador dedicado de grabación");
            assert_eq!(rec.kind, expected_kind);
            assert_eq!(rec.info.hevc, hevc);
            assert_eq!(rec.info.video_kbps, RecordQuality::High.bitrate_kbps(1280, 720, 30).unwrap());
            assert!(rec.info.video_kbps > cfg.output.video_bitrate_kbps);
            assert!(rec.governor.is_none(), "el bitrate dinámico de red no debe degradar la grabación");
        }
        let stats = engine.stats();
        assert!(stats.encoders.iter().any(|e| e.detail.as_deref() == Some("Grabación") && e.kind == expected_kind));
        let until = Instant::now() + Duration::from_secs(5);
        while engine.stats().frames_encoded < 2 {
            assert!(Instant::now() < until, "la grabación no produjo dos fotogramas a tiempo");
            std::thread::sleep(Duration::from_millis(3));
        }
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.inner.outputs.session.lock().is_none(), "al parar la grabación se suelta la sesión");
        assert!(engine.stats().record_error.is_none());
        assert!(path.metadata().unwrap().len() > 0);
        engine.shutdown();
    }
}

#[test]
#[ignore = "50 ciclos con codificación de hardware, MP4 y RTMP local"]
fn repeated_publications_release_native_sessions() {
    let files = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
    let mut destination = Destination::new(Platform::Custom);
    destination.key = "selftest".into();
    destination.enabled = true;
    cfg.destinations = vec![destination];
    let (engine, _preview) = Engine::new(&cfg);
    for _ in 0..50 {
        let (port, received) = fake_server();
        cfg.destinations[0].server = format!("rtmp://127.0.0.1:{port}/live");
        let recording = engine.start_record(&cfg).unwrap();
        engine.start_stream(&cfg).unwrap();
        let (encoder, hub) = {
            let guard = engine.inner.outputs.session.lock();
            let pipeline = guard.as_ref().unwrap().pipelines[0].as_ref().unwrap();
            (Arc::downgrade(&pipeline.encoder), Arc::downgrade(&pipeline.hub))
        };
        let mut media = [false; 2];
        let deadline = Instant::now() + Duration::from_secs(5);
        while !media.iter().all(|seen| *seen) {
            let m = received.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            if m.payload.get(1) == Some(&1) {
                media[0] |= m.type_id == 9;
                media[1] |= m.type_id == 8;
            }
        }
        engine.stop_stream();
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.stats().record_error.is_none());
        assert!(recording.path.metadata().unwrap().len() > 0);
        // El compositor puede conservar el último snapshot hasta su siguiente tick.
        let deadline = Instant::now() + Duration::from_secs(2);
        while encoder.strong_count() != 0 || hub.strong_count() != 0 {
            assert!(Instant::now() < deadline, "la sesión detenida aún retiene el codificador o sus salidas");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    engine.shutdown();
}

#[test]
fn composition_losses_belong_to_the_session_not_each_destination() {
    let mut config = stream_config();
    let (youtube, _yt) = local_output(Platform::YouTube, Canvas::Main);
    let (kick, _kick) = local_output(Platform::Kick, Canvas::Main);
    config.destinations = vec![youtube];
    let (engine, _preview) = Engine::new(&config);
    engine.start_stream(&config).unwrap();
    let snapshot = engine.inner.render_session.lock().clone().unwrap();
    snapshot.composition.skipped.fetch_add(3, Ordering::Relaxed);
    snapshot.composition.failed.fetch_add(1, Ordering::Relaxed);
    engine.add_destination(&kick, &config).unwrap();
    let stats = engine.stats();
    assert_eq!(stats.dests.len(), 2);
    assert!(stats.losses.composition_skipped >= 3);
    assert_eq!(stats.losses.composition_failed, 1);
    assert_eq!(stats.losses.encoding_late, 0);
    assert_eq!(stats.losses.network_dropped, 0);
    assert_eq!(stats.losses.recording_packets, 0);
    engine.remove_destination(kick.id);
    assert_eq!(engine.stats().losses.composition_failed, 1);
    engine.stop_stream();
    assert_eq!(engine.stats().losses, stats::LossStats::default());
    engine.shutdown();
    engine.wait_for_outputs();
}
