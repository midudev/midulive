use super::*;
use super::migrations::old_chat_rect;

#[test]
fn youtube_live_page_is_the_connected_channel() {
    assert_eq!(Platform::YouTube.live_page(), Some("https://studio.youtube.com/"), "sin sesión, ningún canal fijo");
    let mut account = YouTubeAccount {
        channel_id: "UCcanal".into(),
        handle: String::new(),
        title: "Canal".into(),
        access_token: String::new(),
        refresh_token: String::new(),
    };
    assert_eq!(account.live_page().as_deref(), Some("https://studio.youtube.com/channel/UCcanal/livestreaming"));
    account.channel_id.clear();
    assert_eq!(account.live_page(), None);
}

#[test]
fn store_tokens_only_reports_real_changes() {
    let mut account = TwitchAccount {
        user_id: "1".into(),
        login: "canal".into(),
        display_name: "Canal".into(),
        access_token: "a".into(),
        refresh_token: "r".into(),
    };
    assert!(!account.store_tokens("a".into(), "r".into()), "los mismos tokens no obligan a guardar");
    assert!(account.store_tokens("a2".into(), "r".into()));
    assert_eq!((account.access_token.as_str(), account.refresh_token.as_str()), ("a2", "r"));
    assert!(account.store_tokens("a2".into(), "r2".into()), "basta con que cambie uno");
    assert_eq!(account.refresh_token, "r2");
}

#[test]
fn stream_bitrate_respects_every_active_destination() {
    let mut config = Config::default();
    config.output.video_bitrate_kbps = 10_000;
    config.vertical.enabled = true;
    for d in &mut config.destinations {
        d.enabled = matches!(d.platform, Platform::YouTube | Platform::X);
        (d.server, d.key) = ("rtmps://servidor/app".into(), "clave".into());
    }
    assert_eq!(config.stream_bitrate(Canvas::Main), 10_000);
    config.destinations.iter_mut().find(|d| d.platform == Platform::Kick).unwrap().enabled = true;
    assert_eq!(config.stream_bitrate(Canvas::Main), 8_000);
    assert_eq!(config.stream_bitrate(Canvas::Vertical), config.vertical.bitrate_kbps, "cada lienzo, los suyos");
}

#[test]
fn linkedin_only_takes_landscape_1080p30() {
    let exceeded = |size, fps| Platform::LinkedIn.video_limits_exceeded(size, fps).is_some();
    assert!(!exceeded((1920, 1080), 30));
    assert!(!exceeded((1280, 720), 25));
    assert!(exceeded((1920, 1080), 60), "30 fps como máximo");
    assert!(exceeded((2560, 1440), 30), "1080p como máximo");
    assert!(exceeded((1080, 1920), 30), "nada de vertical");
    assert!(exceeded((1080, 1080), 30), "ni cuadrado");
    assert_eq!(Platform::YouTube.video_limits_exceeded((1080, 1920), 60), None);
}

#[test]
fn automatically_linked_twitch_keys_only_use_official_ingest() {
    for server in ["rtmp://live.twitch.tv/app", "rtmps://live.twitch.tv@other.test/app",
                   "rtmps://live.twitch.tv.other.test/app", Platform::Kick.default_server(), ""] {
        let mut cfg = Config::default();
        let custom = Destination::new(Platform::Custom);
        let mut twitch = Destination::new(Platform::Twitch);
        twitch.server = server.into();
        twitch.key = "previous".into();
        cfg.destinations = vec![custom.clone(), twitch];
        assert!(cfg.set_twitch_key("previous".into(), false));
        assert_eq!(cfg.destinations[1].server, Platform::Twitch.default_server());
        assert!(!cfg.destinations[1].enabled);
        assert!(cfg.set_twitch_key("fresh".into(), true));
        assert!(cfg.destinations[1].enabled);
        assert_eq!(cfg.destinations[1].key, "fresh");
        assert_eq!(cfg.destinations[0], custom);
    }
}

#[test]
fn twitch_test_mode_key() {
    let mut d = Destination::new(Platform::Twitch);
    d.key = " live_abc ".into();
    assert_eq!(d.for_stream().key, " live_abc ", "sin modo prueba no cambia");
    d.bandwidth_test = true;
    assert_eq!(d.for_stream().key, "live_abc?bandwidthtest=true");
    d.key = "live_abc?foo=1".into();
    assert_eq!(d.for_stream().key, "live_abc?foo=1&bandwidthtest=true");
    d.key = "live_abc?bandwidthtest=true".into();
    assert_eq!(d.for_stream().key, "live_abc?bandwidthtest=true", "no se duplica");
    d.key = "live_abc?bandwidthtest=false&foo=1".into();
    assert_eq!(d.for_stream().key, "live_abc?foo=1&bandwidthtest=true");
    let mut k = Destination::new(Platform::Kick);
    k.key = "x".into();
    k.bandwidth_test = true;
    assert_eq!(k.for_stream().key, "x", "sólo existe en Twitch");
}

#[test]
fn hex_colors() {
    assert_eq!(parse_hex_color("#FF8800"), Some(0xFF8800));
    assert_eq!(parse_hex_color("abc"), Some(0xAABBCC));
    assert_eq!(parse_hex_color("fff"), Some(0xFFFFFF));
    assert_eq!(parse_hex_color(" #0f0 "), Some(0x00FF00));
    assert_eq!(parse_hex_color("#12345"), None);
    assert_eq!(parse_hex_color("zzzzzz"), None);
    assert_eq!(parse_hex_color(""), None);
    assert_eq!(parse_hex_color("+ab"), None, "un signo no es un color");
    assert_eq!(parse_hex_color("+abcde"), None);
}

#[test]
fn chat_sources_with_the_old_defaults_take_the_new_ones() {
    let mut cfg = Config::default();
    cfg.vertical.enabled = true;
    let (main, vertical) = ((1920.0, 1080.0), (1080.0, 1920.0));
    let old = |source: &mut Source| {
        source.kind = SourceKind::Chat(ChatOverlayStyle { size: 34.0 });
        source.set_geometry(Canvas::Main, old_chat_rect(main.0, main.1), Crop::default());
        source.set_geometry(Canvas::Vertical, old_chat_rect(vertical.0, vertical.1), Crop::default());
    };
    let mut untouched = cfg.new_source("Chat", SourceKind::Chat(Default::default()));
    old(&mut untouched);
    let mut moved = untouched.clone();
    moved.x += 10.0;
    cfg.scenes[0].sources = vec![untouched, moved];
    cfg.normalize();
    let [default, custom] = &cfg.scenes[0].sources[..] else { panic!() };
    let rect = |l: Layout| (l.x, l.y, l.w, l.h);
    assert_eq!(rect(default.layout(Canvas::Main)), chat_rect(main.0, main.1));
    assert_eq!(rect(default.layout(Canvas::Vertical)), chat_rect(vertical.0, vertical.1));
    assert_eq!(default.layout(Canvas::Main).w, 960.0, "la mitad del ancho");
    let v = default.layout(Canvas::Vertical);
    assert_eq!((v.x + v.w / 2.0, v.y + v.h / 2.0), (540.0, 960.0), "centrada en vertical");
    // Movida a mano en horizontal: se respeta; en vertical seguía por defecto.
    assert_eq!(custom.x, old_chat_rect(main.0, main.1).0 + 10.0);
    assert_eq!(rect(custom.layout(Canvas::Vertical)), chat_rect(vertical.0, vertical.1));
    assert!(cfg.scenes[0].sources.iter().all(|s| s.kind == SourceKind::Chat(ChatOverlayStyle::default())));
}

const FULL_HD: (f32, f32) = (1920.0, 1080.0);

#[test]
fn video_source_defaults_to_looping_with_sound() {
    let kind: SourceKind = serde_json::from_str(r#"{"Video":{"path":"/clip.mp4"}}"#).unwrap();
    assert_eq!(kind, SourceKind::Video { path: "/clip.mp4".into(), looping: true, muted: false });
    assert_eq!(kind.type_label(), "Vídeo");
    assert!(kind.supports_crop());
}

#[test]
fn temporary_read_failure_protects_the_profile_until_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    use_test_dir(dir.path().to_path_buf());
    let path = Config::path();
    let mut original = Config::load();
    original.scenes[0].name = "Mi directo".into();
    original.save().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let aside = path.with_extension("offline");
    std::fs::rename(&path, &aside).unwrap();
    std::fs::create_dir(&path).unwrap(); // EISDIR incluso con permisos de administrador
    let fallback = Config::load();
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(aside, &path).unwrap();
    assert!(fallback.clone().save_seq(next_save_seq()).is_err());
    assert!(fallback.save().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let recovered = Config::load();
    assert_eq!(recovered.scenes[0].name, "Mi directo");
    recovered.save().unwrap();
    assert!(fallback.save().is_err());
}

#[test]
fn missing_profile_reappearing_before_first_save_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    use_test_dir(dir.path().to_path_buf());
    let mut original = Config::load();
    original.scenes[0].name = "Guardada".into();
    original.save().unwrap();
    original.clone().save().unwrap();
    let path = Config::path();
    let offline = path.with_extension("offline");
    std::fs::rename(&path, &offline).unwrap();
    let fallback = Config::load();
    std::fs::rename(&offline, &path).unwrap();
    assert!(fallback.clone().save().is_err());
    assert_eq!(Config::load().scenes[0].name, "Guardada");
    assert!(fallback.save().is_err());
    std::fs::rename(&path, &offline).unwrap();
    std::os::unix::fs::symlink(offline.with_extension("missing"), &path).unwrap();
    assert!(Config::load().read_only);
}

#[test]
fn invalid_profile_is_never_replaced_by_defaults() {
    let dir = tempfile::tempdir().unwrap();
    use_test_dir(dir.path().to_path_buf());
    let path = Config::path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // P. ej. un campo que cambió de tipo entre versiones.
    let broken = br#"{"destinations":[{"id":1,"platform":"Desconocida"}]}"#;
    std::fs::write(&path, broken).unwrap();
    let config = Config::load();
    assert_eq!(config.scenes.len(), 1, "arranca con la configuración por defecto");
    assert!(config.read_only);
    assert!(config.save().is_err());
    assert_eq!(std::fs::read(path).unwrap(), broken);
}

#[test]
fn crop_is_clamped_to_the_image() {
    let crop = Crop { left: -5.0, top: 10.4, right: 5000.0, bottom: 1200.0 }.clamped(FULL_HD);
    assert_eq!(crop, Crop { left: 0.0, top: 10.0, right: 1912.0, bottom: 1062.0 });
    assert_eq!(crop.visible(FULL_HD), (MIN_VISIBLE, MIN_VISIBLE));
}

#[test]
fn crop_uv_covers_the_visible_region() {
    let crop = Crop { left: 480.0, top: 270.0, right: 480.0, bottom: 0.0 };
    assert_eq!(crop.uv(FULL_HD), [0.25, 0.25, 0.75, 1.0]);
    assert_eq!(Crop::default().uv(FULL_HD), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn recrop_keeps_scale_and_position() {
    // Pantalla 1920×1080 dibujada a la mitad en (100, 100).
    let rect = (100.0, 100.0, 960.0, 540.0);
    let crop = Crop { left: 200.0, top: 100.0, right: 0.0, bottom: 0.0 };
    assert_eq!(Crop::default().recrop_rect(crop, rect, FULL_HD), (200.0, 150.0, 860.0, 490.0));
    // Deshacer el recorte devuelve la caja original.
    assert_eq!(crop.recrop_rect(Crop::default(), (200.0, 150.0, 860.0, 490.0), FULL_HD), rect);
}

#[test]
fn recrop_ignores_letterboxing_of_the_box() {
    // Caja más ancha que la imagen: el contenido (16:9) va centrado con barras.
    let rect = (0.0, 0.0, 1920.0, 540.0);
    let crop = Crop { right: 960.0, ..Crop::default() };
    assert_eq!(Crop::default().recrop_rect(crop, rect, FULL_HD), (480.0, 0.0, 480.0, 540.0));
}

#[test]
fn set_crop_without_native_size_only_stores_it() {
    let mut source = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
    let rect = source.rect();
    source.set_crop(Crop { left: 10.6, top: -3.0, ..Crop::default() }, None);
    assert_eq!(source.rect(), rect);
    assert_eq!(source.crop, Crop { left: 11.0, ..Crop::default() });
}

#[test]
fn sources_move_onto_the_place_of_another() {
    let mut scene = Scene::new("Escena");
    scene.sources = (1..=4)
        .map(|id| {
            let mut s = Source::new("Color", SourceKind::Color { rgb: 0 }, (1920, 1080));
            s.id = id;
            s
        })
        .collect();
    let order = |scene: &Scene| scene.sources.iter().map(|s| s.id).collect::<Vec<_>>();
    // De detrás hacia delante: queda justo delante de la de destino.
    assert!(scene.move_source(1, 3));
    assert_eq!(order(&scene), [2, 3, 1, 4]);
    // De delante hacia detrás: queda justo detrás.
    assert!(scene.move_source(4, 2));
    assert_eq!(order(&scene), [4, 2, 3, 1]);
    assert!(!scene.move_source(3, 3));
    assert!(!scene.move_source(9, 3));
    assert_eq!(order(&scene), [4, 2, 3, 1]);
}

#[test]
fn screen_sources_follow_their_display_uuid() {
    let screen = |display_id, uuid: Option<&str>| {
        let kind = SourceKind::Display { display_id, show_cursor: true, uuid: uuid.map(Into::into) };
        Source::new("Pantalla", kind, (1920, 1080))
    };
    let displays = [(1, "MAIN".to_string()), (9, "AAAA-MSI".to_string()), (3, "BBBB-MSI".to_string())];

    let mut moved = screen(2, Some("aaaa-msi"));
    assert!(moved.sync_display(&displays));
    assert_eq!(moved.kind, screen(9, Some("aaaa-msi")).kind, "toma el id nuevo y conserva el UUID");
    assert!(!moved.sync_display(&displays), "ya al día");

    let mut gone = screen(5, Some("CCCC"));
    assert!(!gone.sync_display(&displays), "desconectada: se queda como estaba");

    let mut legacy = screen(3, None);
    assert!(legacy.sync_display(&displays));
    assert_eq!(legacy.kind, screen(3, Some("BBBB-MSI")).kind, "las antiguas toman el UUID de su pantalla");
    let mut legacy_gone = screen(2, None);
    assert!(!legacy_gone.sync_display(&displays), "sin su pantalla no se adivina cuál era");

    // Las configuraciones de antes no tienen `uuid`.
    let mut json = serde_json::to_value(screen(2, None)).unwrap();
    assert!(json["kind"].to_string().contains("display_id") && !json["kind"].to_string().contains("uuid"));
    json["kind"].as_object_mut().unwrap().values_mut().for_each(|v| {
        v.as_object_mut().map(|o| o.remove("uuid"));
    });
    let loaded: Source = serde_json::from_value(json).unwrap();
    assert_eq!(loaded.kind, screen(2, None).kind);
}

#[test]
fn old_configs_load_without_crop() {
    let mut source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
    source.crop = Crop { left: 4.0, ..Crop::default() };
    let mut json = serde_json::to_value(&source).unwrap();
    json.as_object_mut().unwrap().remove("crop");
    let loaded: Source = serde_json::from_value(json).unwrap();
    assert!(loaded.crop.is_empty());
}

#[test]
fn tickers_span_each_canvas_and_are_sanitized() {
    let mut config = Config::default();
    config.vertical.enabled = true;
    let ticker = Ticker { text: "Hola".into(), size: f32::NAN, speed: 1.0e9, ..Ticker::default() };
    let mut source = config.new_source("Texto", SourceKind::Ticker(Ticker { text: "Hola".into(), ..Ticker::default() }));
    for canvas in Canvas::ALL {
        let (layout, (w, h)) = (source.layout(canvas), config.canvas_size(canvas));
        assert_eq!((layout.x, layout.w), (0.0, w as f32), "{canvas:?}");
        assert!(layout.y > h as f32 / 2.0 && layout.y + layout.h <= h as f32, "{canvas:?}");
    }
    source.kind = SourceKind::Ticker(ticker);
    config.scenes[0].sources.push(source);
    config.normalize();
    let SourceKind::Ticker(ticker) = &config.scenes[0].sources[0].kind else { panic!() };
    assert_eq!((ticker.size, ticker.speed), (Ticker::default().size, *Ticker::SPEEDS.end()));
    let saved = serde_json::to_string(&config.scenes[0].sources[0].kind).unwrap();
    assert_eq!(serde_json::from_str::<SourceKind>(&saved).unwrap(), config.scenes[0].sources[0].kind);
}

#[test]
fn normalize_sanitizes_non_finite_values_and_duplicate_ids() {
    let mut cfg = Config::default();
    let dup_id = cfg.scenes[0].id;
    let mut s2 = Scene::new("Segunda");
    s2.id = dup_id;
    let mut src = Source::new("Texto", SourceKind::Text { text: "x".into(), size: f32::NAN, rgb: 0 }, (1920, 1080));
    src.id = dup_id;
    src.x = f32::INFINITY;
    src.w = f32::NEG_INFINITY;
    src.opacity = f32::NAN;
    s2.sources.push(src);
    cfg.scenes.push(s2);
    cfg.audio.mic_volume = f32::NAN;
    cfg.normalize();

    assert_ne!(cfg.scenes[0].id, cfg.scenes[1].id);
    assert_ne!(cfg.scenes[1].id, cfg.scenes[1].sources[0].id);
    assert!(cfg.scenes[1].sources[0].x.is_finite());
    assert!(cfg.scenes[1].sources[0].w >= 1.0 && cfg.scenes[1].sources[0].w.is_finite());
    assert_eq!(cfg.scenes[1].sources[0].opacity, 1.0);
    assert_eq!(cfg.audio.mic_volume, 1.0);
}

#[test]
fn save_seq_ignores_stale_background_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    use_test_dir(dir.path().to_path_buf());
    let mut old = Config::default();
    old.scenes[0].name = "Antigua".into();
    let old_seq = next_save_seq();

    let mut newer = old.clone();
    newer.scenes[0].name = "Nueva".into();
    newer.save().unwrap();

    // El hilo en segundo plano termina más tarde con `old_seq`: no debe pisar `newer`.
    old.save_seq(old_seq).unwrap();
    let loaded = Config::load();
    assert_eq!(loaded.scenes[0].name, "Nueva");
}
