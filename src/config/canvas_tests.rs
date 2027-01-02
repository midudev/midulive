use super::*;

#[test]
fn layouts_are_per_canvas() {
    let mut source = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
    let main = source.layout(Canvas::Main);
    assert_eq!(source.layout(Canvas::Vertical), main, "sin posición vertical se usa la principal");

    let mut view = source.view(Canvas::Vertical);
    view.set_rect((10.0, 20.0, 300.0, 400.0));
    view.visible = false;
    view.name = "Cara".into();
    source.apply_view(Canvas::Vertical, view);
    assert_eq!(source.layout(Canvas::Main), main, "el principal no cambia");
    let vertical = source.layout(Canvas::Vertical);
    assert_eq!((vertical.x, vertical.y, vertical.w, vertical.h, vertical.visible), (10.0, 20.0, 300.0, 400.0, false));
    assert_eq!(source.name, "Cara", "el resto de cambios van a la fuente");
}

#[test]
fn normalize_repairs_both_layouts_and_ids() {
    let mut config = Config::default();
    let mut source = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
    (source.x, source.w, source.crop.left) = (f32::NAN, 0.0, -5.0);
    let crop = Crop { top: f32::NAN, ..Crop::default() };
    source.vertical = Some(Layout { x: 1e9, h: f32::INFINITY, crop, ..source.layout(Canvas::Main) });
    source.id = config.scenes[0].id;
    config.scenes[0].sources.push(source);
    config.normalize();
    let source = &config.scenes[0].sources[0];
    assert_ne!(source.id, config.scenes[0].id, "id repetido");
    let main = source.layout(Canvas::Main);
    assert_eq!((main.x, main.w, main.crop.left), (0.0, 1.0, 0.0));
    let vertical = source.layout(Canvas::Vertical);
    assert_eq!((vertical.x, vertical.h, vertical.crop.top), (32768.0, 64.0, 0.0));
}

#[test]
fn vertical_layouts_fit_the_main_canvas() {
    let mut config = Config::default();
    let mut source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
    source.set_rect((960.0, 540.0, 960.0, 540.0));
    config.scenes[0].sources.push(source);
    config.ensure_vertical_layouts();
    assert!(config.scenes[0].sources[0].vertical.is_none(), "sólo con el vertical activado");
    config.vertical.enabled = true;
    config.ensure_vertical_layouts();
    let layout = config.scenes[0].sources[0].vertical.unwrap();
    assert_eq!((layout.x, layout.y, layout.w, layout.h), (540.0, 960.0, 540.0, 304.0));

    // Las fuentes nuevas llevan su posición por defecto en cada lienzo.
    let camera = config.new_source("Cámara", SourceKind::Camera { device_id: String::new() });
    assert_eq!(camera.rect(), Source::new("", camera.kind.clone(), (1920, 1080)).rect());
    let vertical = camera.layout(Canvas::Vertical);
    assert!(vertical.x + vertical.w <= 1080.0 && vertical.y + vertical.h <= 1920.0);
    let projected = config.scenes[0].for_canvas(Canvas::Vertical);
    assert_eq!(projected.sources[0].rect(), (540.0, 960.0, 540.0, 304.0));
}

#[test]
fn resizing_a_canvas_keeps_the_composition() {
    let mut config = Config::default();
    config.vertical.enabled = true;
    let screen = SourceKind::Display { display_id: 1, show_cursor: true, uuid: None };
    config.scenes[0].sources = vec![config.new_source("Pantalla", screen)];
    let mut camera = config.new_source("Cámara", SourceKind::Camera { device_id: String::new() });
    camera.set_rect((1440.0, 780.0, 450.0, 270.0));
    camera.crop.left = 30.0;
    camera.effects = Effects { mask: Mask::Rounded, radius: 30.0, border_width: 6.0, ..Effects::default() };
    let text = Source::new("Texto", SourceKind::Text { text: "Hola".into(), size: 48.0, rgb: 0xFFFFFF }, (1920, 1080));
    let countdown = Source::new("Cuenta", SourceKind::Countdown(Countdown::default()), (1920, 1080));
    let feed = ChatFeed { size: 30.0, bg_radius: 15.0, gap: 9.0, ..ChatFeed::default() };
    let feed = Source::new("Chat", SourceKind::ChatFeed(feed), (1920, 1080));
    let ticker = Source::new("Aviso", SourceKind::Ticker(Ticker::default()), (1920, 1080));
    // En otra escena, que también se adapta.
    let mut other = Scene::new("Otra");
    other.sources = vec![camera, text, countdown, feed, ticker];
    config.scenes.push(other);
    config.ensure_vertical_layouts();
    let before = config.clone();

    assert!(config.resize_canvas(Canvas::Main, (1920, 1080)).is_none(), "el mismo tamaño no toca nada");
    assert_eq!(config, before);
    assert!(config.resize_canvas(Canvas::Main, (1280, 720)).is_some());
    assert_eq!(config.canvas_size(Canvas::Main), (1280, 720));
    assert_eq!(config.scenes[0].sources[0].rect(), (0.0, 0.0, 1280.0, 720.0), "sigue a pantalla completa");
    assert_eq!(config.scenes[0].sources[0].effects, Effects::default());
    let camera = &config.scenes[1].sources[0];
    assert_eq!(camera.rect(), (960.0, 520.0, 300.0, 180.0));
    assert_eq!(camera.crop.left, 30.0, "el recorte va en píxeles de la imagen");
    assert_eq!((camera.effects.radius, camera.effects.border_width), (20.0, 4.0));
    for source in &config.scenes[1].sources[1..] {
        match &source.kind {
            SourceKind::Text { size, .. } => assert_eq!(*size, 32.0),
            SourceKind::Countdown(c) => assert_eq!(c.style.size, 80.0),
            SourceKind::ChatFeed(f) => assert_eq!((f.size, f.bg_radius, f.gap), (20.0, 10.0, 6.0)),
            SourceKind::Ticker(t) => assert_eq!((t.size, t.speed), (32.0, 60.0), "avanza píxeles enteros"),
            other => panic!("{other:?}"),
        }
    }
    let vertical = |config: &Config| -> Vec<_> {
        config.scenes.iter().flat_map(|s| &s.sources).map(|s| s.layout(Canvas::Vertical)).collect()
    };
    assert_eq!(vertical(&config), vertical(&before), "el otro lienzo no se mueve");
    config.resize_canvas(Canvas::Main, (1920, 1080));
    let rects = |config: &Config| -> Vec<_> {
        config.scenes.iter().flat_map(|s| &s.sources).map(Source::rect).collect()
    };
    for (now, then) in rects(&config).into_iter().zip(rects(&before)) {
        assert!((now.0 - then.0).abs() <= 1.0 && (now.1 - then.1).abs() <= 1.0, "{now:?} en vez de {then:?}");
        assert!((now.2 - then.2).abs() <= 2.0 && (now.3 - then.3).abs() <= 2.0, "{now:?} en vez de {then:?}");
    }

    // En el vertical sólo cambian las posiciones: la letra es la del principal.
    let kinds = |config: &Config| -> Vec<_> {
        config.scenes.iter().flat_map(|s| &s.sources).map(|s| s.kind.clone()).collect()
    };
    let (main, styles) = (rects(&config), kinds(&config));
    config.resize_canvas(Canvas::Vertical, (720, 1280));
    assert_eq!(config.canvas_size(Canvas::Vertical), (720, 1280));
    assert_eq!((rects(&config), kinds(&config)), (main, styles));
    assert_ne!(vertical(&config), vertical(&before));
}

#[test]
fn a_canvas_with_another_shape_and_back_keeps_every_source() {
    let screen = SourceKind::Display { display_id: 1, show_cursor: true, uuid: None };
    for other in [(720, 1280), (1080, 1920), (1080, 1080)] {
        let mut config = Config::default();
        let mut camera = Source::new("Cámara", SourceKind::Camera { device_id: String::new() }, (1920, 1080));
        camera.set_rect((1440.0, 780.0, 480.0, 300.0));
        config.scenes[0].sources = vec![Source::new("Pantalla", screen.clone(), (1920, 1080)), camera];
        config.resize_canvas(Canvas::Main, other);
        let full = config.scenes[0].sources[0].rect();
        assert_eq!((full.0, full.2), (0.0, other.0 as f32), "cabe entera a lo ancho");
        assert!((full.3 / full.2 - 9.0 / 16.0).abs() < 0.003, "sin deformarse: {full:?}");
        config.resize_canvas(Canvas::Main, (1920, 1080));
        assert_eq!(config.scenes[0].sources[0].rect(), (0.0, 0.0, 1920.0, 1080.0), "{other:?}");
        let (x, y, w, h) = config.scenes[0].sources[1].rect();
        assert!((x - 1440.0).abs() <= 2.0 && (y - 780.0).abs() <= 2.0, "{other:?}: {x}, {y}");
        assert!((x + w, y + h) == (1920.0, 1080.0), "sigue en la esquina: {w}×{h}");
    }

    // Lo que llena un lienzo vertical cabe entero en uno horizontal.
    let mut config = Config::default();
    (config.video.width, config.video.height) = (1080, 1920);
    config.scenes[0].sources = vec![Source::new("Color", SourceKind::Color { rgb: 0 }, (1080, 1920))];
    config.resize_canvas(Canvas::Main, (1920, 1080));
    assert_eq!(config.scenes[0].sources[0].rect(), (656.0, 0.0, 608.0, 1080.0));
}

#[test]
fn destinations_use_the_vertical_canvas_only_when_enabled() {
    let mut config = Config::default();
    let tiktok = config.destinations.iter().find(|d| d.platform == Platform::TikTok).unwrap().clone();
    assert_eq!(tiktok.canvas, Canvas::Vertical);
    assert_eq!(config.dest_canvas(&tiktok), Canvas::Main);
    config.vertical.enabled = true;
    assert_eq!(config.dest_canvas(&tiktok), Canvas::Vertical);
    assert_eq!(config.canvas_bitrate(Canvas::Vertical), config.vertical.bitrate_kbps);
}

#[test]
fn second_youtube_signal_goes_vertical() {
    let mut config = Config::default();
    let main_id = config.primary_destination(Platform::YouTube).unwrap().id;
    let vertical = config.add_vertical_destination(Platform::YouTube);
    assert_eq!((vertical.name.as_str(), vertical.canvas, vertical.enabled), ("YouTube vertical", Canvas::Vertical, false));
    assert!(vertical.needs_vertical());
    // Va justo detrás del YouTube principal, que sigue siendo el vinculado a la cuenta.
    let ix = config.destinations.iter().position(|d| d.id == vertical.id).unwrap();
    assert_eq!(config.destinations[ix - 1].id, main_id);
    assert_eq!(config.primary_destination(Platform::YouTube).unwrap().id, main_id);
    // Las plataformas verticales no dependen del interruptor.
    assert!(!Destination::new(Platform::TikTok).needs_vertical());
}

#[test]
fn saved_profiles_get_new_platforms_before_custom_destinations() {
    let mut config = Config::default();
    config.destinations.retain(|d| d.platform != Platform::Facebook);
    let custom = Destination::new(Platform::Custom);
    config.destinations.push(custom.clone());
    config.normalize();
    let facebook = config.destinations.iter().position(|d| d.platform == Platform::Facebook).unwrap();
    assert!(!config.destinations[facebook].enabled);
    assert_eq!(config.destinations[facebook].server, "rtmps://live-api-s.facebook.com:443/rtmp");
    assert_eq!(config.destinations[facebook + 1].id, custom.id, "antes de los personalizados");
    let before = config.destinations.len();
    config.normalize();
    assert_eq!(config.destinations.len(), before, "no se duplica");
    assert_eq!(Config::default().destinations.len(), Platform::ALL.len() - 1, "sin personalizado de serie");
}

#[test]
fn old_configs_load_without_new_fields() {
    let source = Source::new("Pantalla", SourceKind::Display { display_id: 1, show_cursor: true, uuid: None }, (1920, 1080));
    let json = serde_json::to_value(&source).unwrap();
    assert!(json.get("vertical").is_none() && json.get("effects").is_none(), "no se guardan si no se usan");
    let loaded: Source = serde_json::from_value(json).unwrap();
    assert_eq!(loaded.effects, Effects::default());
    let dest: Destination =
        serde_json::from_str(r#"{"id":1,"platform":"Twitch","name":"Twitch","enabled":true,"server":"s","key":"k"}"#).unwrap();
    assert_eq!(dest.canvas, Canvas::Main);
    let config: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(config.transition, TransitionSettings::default());
    assert!(!config.vertical.enabled && config.output.dynamic_bitrate);
    assert!(config.hide_notifications, "los avisos se ocultan por defecto, también en configuraciones de antes");
    assert!(config.check_updates, "se buscan versiones nuevas por defecto");
    assert_eq!(config.last_version, "0.4.0", "un perfil de antes viene de la 0.4.0 o de una anterior");
    assert_eq!(Config::default().last_version, env!("CARGO_PKG_VERSION"), "uno nuevo, de esta");
}

#[test]
fn browser_urls_are_normalized() {
    let url = |u: &str| BrowserSource { url: u.into(), ..BrowserSource::default() }.resolved_url();
    assert_eq!(url(""), None);
    assert_eq!(url("streamlabs.com/alert"), Some("https://streamlabs.com/alert".into()));
    assert_eq!(url("http://localhost:3000"), Some("http://localhost:3000".into()));
    assert_eq!(url("/Users/yo/overlay.html"), Some("file:///Users/yo/overlay.html".into()));
    assert!(url("~/overlay.html").unwrap().starts_with("file:///"));
}

#[test]
fn transition_durations() {
    let mut t = TransitionSettings::default();
    assert_eq!(t.duration(), std::time::Duration::from_millis(300));
    t.kind = TransitionKind::Cut;
    assert!(t.duration().is_zero());
}
