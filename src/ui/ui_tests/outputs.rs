use super::{frame, open_shell, settings, test_config, test_support};
use crate::engine::{DestState, DestStats, Stats, core::fake_server};
use crate::ui::main_view::stream_indicator;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};
use std::time::{Duration, Instant};

#[test]
fn stream_status_follows_connections() {
    use DestState::*;
    let label = |states: &[DestState]| {
        let dests = states.iter().map(|state| DestStats { state: Some(state.clone()), ..Default::default() }).collect();
        stream_indicator(&Stats { streaming: true, stream_secs: 75, dests, ..Default::default() }).0
    };
    let retry = Reconnecting { attempt: 2, error: "timeout".into() };
    let failed = Failed("offline".into());
    assert_eq!(label(&[]), "Sin conexión");
    assert_eq!(label(&[failed.clone(), Stopped]), "Sin conexión");
    assert_eq!(label(&[Connecting, failed.clone()]), "Conectando…");
    assert_eq!(label(&[retry.clone(), failed]), "Reconectando…");
    assert!(label(&[Live, retry, Live]).starts_with("2/3 conectados"));
    assert!(label(&[Live, Live]).starts_with("EN VIVO"));
    let test = DestStats { state: Some(Live), test_mode: true, ..Default::default() };
    assert!(stream_indicator(&Stats { streaming: true, dests: vec![test], ..Default::default() }).0.starts_with("PRUEBA"));
}

#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "usa selectores de depuración")]
fn deleting_a_destination_stops_only_that_publication_after_confirmation(cx: &mut TestAppContext) {
    let files = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    config.output.record_quality = crate::config::RecordQuality::SameAsStream;
    let mut receivers = Vec::new();
    config.destinations = (0..2).map(|_| {
        let (port, received) = fake_server();
        receivers.push(received);
        let mut dest = test_support::local_dest();
        dest.server = format!("rtmp://127.0.0.1:{port}/live");
        dest
    }).collect();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.update(|window, cx| {
        main.update(cx, |m, cx| {
            m.start_stream(window, cx);
            m.start_stream(window, cx);
            assert!(m.starting_output());
            assert!(!m.stats.streaming);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        main.update(cx, |m, cx| {
            assert!(m.stats.streaming && !m.starting_output());
            m.engine.start_record(&m.config).unwrap();
            settings::open(m, window, cx);
        });
    });
    let click = |cx: &mut VisualTestContext, selector| {
        main.update(cx, |_, cx| cx.notify());
        cx.update(frame);
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
    };
    let timeout = Duration::from_secs(10);
    for (i, rx) in receivers.iter().enumerate() {
        let deadline = Instant::now() + timeout;
        while rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap().type_id != 9 {}
        click(&mut cx, "settings-dest-0");
        click(&mut cx, "remove-destination-0");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancelar");
        cx.run_until_parked();
        main.read_with(&cx, |m, _| {
            assert_eq!(m.config.destinations.len(), 2 - i);
            assert_eq!(m.engine.stats().dests.len(), 2 - i);
        });
        click(&mut cx, "remove-destination-0");
        cx.simulate_prompt_answer("Eliminar");
        cx.run_until_parked();
        main.read_with(&cx, |m, _| {
            assert_eq!(m.config.destinations.len(), 1 - i);
            assert_eq!(m.stats.dests.len(), 1 - i);
            assert_eq!(m.engine.is_streaming(), i == 0);
            assert!(m.engine.is_recording(), "el MP4 sigue usando el codificador compartido");
        });
        // El receptor termina al cerrar el socket, incluso con el otro destino emitiendo.
        while rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok() {}
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }
    main.update(&mut cx, |m, _| {
        m.engine.shutdown();
        m.engine.wait_for_outputs();
        assert!(m.engine.stats().record_error.is_none());
    });
}

#[gpui_kit::test]
fn read_only_profile_shows_a_persistent_warning_and_cannot_save_on_close(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.read_only = true;
    let path = crate::config::Config::path();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.executor().advance_clock(Duration::from_secs(7));
    cx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    main.update(&mut cx, |m, _| {
        m.save_now();
        assert!(!path.exists());
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn lost_recording_stops_rec_and_leaves_a_persistent_error(cx: &mut TestAppContext) {
    // El hilo real del MP4 despierta la tarea de notificación de GPUI.
    cx.executor().allow_parking();
    let files = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    config.destinations = vec![test_support::local_dest()];
    config.output.auto_reconnect = false;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    main.update(&mut cx, |m, _| m.engine.start_stream(&m.config).unwrap());
    let toggle = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| main.update(cx, |m, cx| {
            let start = !m.stats.recording;
            m.toggle_record(window, cx);
            if start {
                assert!(m.starting_output());
                assert!(!m.stats.recording);
                m.toggle_record(window, cx);
            }
        }));
        cx.run_until_parked();
    };
    toggle(&mut cx);
    assert!(main.read_with(&cx, |m, _| m.stats.recording));
    let path = files.path().read_dir().unwrap().next().unwrap().unwrap().path();
    std::fs::remove_file(path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while main.read_with(&cx, |m, _| m.stats.recording) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
    main.read_with(&cx, |m, _| {
        assert!(!m.engine.is_recording());
        assert_eq!(m.stats.record_secs, 0);
        assert!(m.stats.record_error.is_some());
        assert_eq!(m.stats.encoders.len(), 1, "sólo queda el codificador de emisión");
        assert!(m.engine.is_streaming());
        assert_eq!(stream_indicator(&m.stats).0, "Sin conexión");
        m.engine.stop_stream();
    });
    cx.executor().advance_clock(Duration::from_secs(7));
    cx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    toggle(&mut cx);
    main.read_with(&cx, |m, _| {
        assert!(m.stats.recording);
        assert!(m.stats.record_error.is_none());
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while main.read_with(&cx, |m, _| m.engine.stats().record_bytes < 100) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    toggle(&mut cx);
    main.read_with(&cx, |m, _| m.engine.wait_for_outputs());
    cx.run_until_parked();
    cx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 2));
    main.read_with(&cx, |m, _| {
        assert!(m.stats.record_error.is_none());
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn failed_destination_start_rolls_back_without_stopping_the_stream(cx: &mut TestAppContext) {
    let mut config = test_config();
    let mut invalid = test_support::local_dest();
    invalid.server = "invalid".into();
    invalid.enabled = false;
    let id = invalid.id;
    config.destinations = vec![test_support::local_dest(), invalid];
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.update(|window, cx| main.update(cx, |m, cx| {
        m.engine.start_stream(&m.config).unwrap();
        m.set_destination_enabled(id, true, window, cx);
        assert!(m.starting_output());
    }));
    cx.run_until_parked();
    main.read_with(&cx, |m, _| {
        assert!(!m.starting_output());
        assert!(!m.config.destinations[1].enabled);
        assert!(m.stats.streaming);
        assert_eq!(m.stats.dests.len(), 1);
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn queued_recording_cannot_start_after_shutdown(cx: &mut TestAppContext) {
    let files = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.update(|window, cx| main.update(cx, |m, cx| {
        m.toggle_record(window, cx);
        assert!(m.starting_output());
        m.engine.shutdown();
    }));
    cx.run_until_parked();
    main.read_with(&cx, |m, _| {
        assert!(!m.starting_output());
        assert!(!m.engine.is_recording());
        assert!(m.stats.encoders.is_empty());
    });
    assert!(files.path().read_dir().unwrap().next().is_none());
}
