use super::*;
use crate::config::{Scene, Source};

fn frame_of(comp: &mut Compositor, scene: &Scene) -> PixelBuffer {
    let layers = comp.compose(scene, |_| None);
    // La primera capa con imagen (la tarjeta del chat lleva antes su sombra).
    let frame = layers.into_iter().find_map(|l| match l.content {
        LayerContent::Frame(frame) => Some(frame),
        _ => None,
    });
    frame.expect("sin imagen").buffer().clone()
}

#[test]
fn clearing_a_highlight_releases_both_wrapped_cards() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        let mut scene = Scene::new("Chat");
        scene.sources.push(Source::new("Chat", SourceKind::Chat(Default::default()), (400, 300)));
        let id = scene.sources[0].id;
        let keep = HashMap::from([(id, true)]);
        let chat = ChatHighlight { name: "Midu".into(), color: 0xffffff, text: "Un mensaje de prueba".into(), ..Default::default() };
        comp.retain_sources(&keep, Some(std::sync::Arc::new(chat)));
        scene.sources[0].w = 400.0;
        let wide = frame_of(&mut comp, &scene);
        scene.sources[0].w = 180.0;
        assert_ne!(frame_of(&mut comp, &scene), wide);
        scene.sources[0].w = 400.0;
        assert_eq!(frame_of(&mut comp, &scene), wide);
        comp.retain_sources(&keep, None);
        comp.set_clock(comp.clock + CHAT_EXIT);
        assert!(comp.compose(&scene, |_| None).is_empty());
        assert!(!comp.cache.borrow().contains_key(&id), "al acabar de salir suelta sus tarjetas");
    });
}

#[test]
fn raster_texture_is_shared_and_released_on_idle() {
    objc2::rc::autoreleasepool(|_| {
        let metal = MetalResources::prepare().unwrap();
        let (mut main, mut vertical) = (Compositor::new(metal.clone()), Compositor::new(metal));
        vertical.share_images(&main);
        let mut scene = Scene::new("Prueba");
        scene.sources.push(Source::new("Texto", SourceKind::Text { text: "GPU".into(), size: 24., rgb: 0xffffff }, (128, 64)));
        let id = scene.sources[0].id;
        let mut texture: Option<Texture> = None;
        for comp in [&mut main, &mut vertical] {
            comp.set_canvas(128, 64);
            let layers = comp.compose(&scene, |_| None);
            comp.render(&layers, Target::Program).unwrap();
            let cache = comp.cache.borrow();
            let raster = cache[&id][0].raster.as_ref().unwrap();
            let current = raster.texture.get().unwrap();
            if let Some(previous) = &texture {
                assert!(std::ptr::eq(&**current, &**previous));
            }
            texture = Some(current.clone());
        }
        let weak = std::rc::Rc::downgrade(main.cache.borrow()[&id][0].raster.as_ref().unwrap());
        drop(texture);
        main.retain_sources(&HashMap::from([(id, false)]), None);
        // Oculta se conserva (volver a mostrarla es inmediato) hasta que falte sitio.
        assert!(weak.upgrade().is_some());
        evict_hidden(&mut main.cache.borrow_mut(), 0);
        assert!(weak.upgrade().is_none());
        assert!(main.native_sizes.contains_key(&id));
        frame_of(&mut main, &scene);
        main.clear_images();
        assert!(vertical.cache.borrow().is_empty());
    });
}

/// Los dos lienzos comparten las imágenes rasterizadas; al cambiar la fuente
/// se rehace y la versión anterior se suelta.
#[test]
fn canvases_share_rasterized_images() {
    objc2::rc::autoreleasepool(|_| {
        let metal = MetalResources::prepare().expect("Metal");
        let (mut main, mut vertical) = (Compositor::new(metal.clone()), Compositor::new(metal));
        vertical.share_images(&main);
        let mut scene = Scene::new("Prueba");
        let text = SourceKind::Text { text: "Hola".into(), size: 48.0, rgb: 0xFFFFFF };
        scene.sources.push(Source::new("Texto", text, (1920, 1080)));
        let first = frame_of(&mut main, &scene);
        assert_eq!(frame_of(&mut vertical, &scene), first, "el vertical reutiliza la imagen");
        assert_eq!(frame_of(&mut main, &scene), first);

        scene.sources[0].kind = SourceKind::Text { text: "Adiós".into(), size: 48.0, rgb: 0xFFFFFF };
        let second = frame_of(&mut vertical, &scene);
        assert_ne!(second, first);
        assert_eq!(frame_of(&mut main, &scene), second);
        let id = scene.sources[0].id;
        assert_eq!(main.cache.borrow()[&id].len(), 1, "no se queda la imagen del texto anterior");
    });
}

#[test]
fn memory_pressure_only_expires_hidden_images() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        let mut scene = Scene::new("Prueba");
        for name in ["Visible", "Oculta"] {
            let kind = SourceKind::Text { text: name.into(), size: 24., rgb: 0xffffff };
            scene.sources.push(Source::new(name, kind, (640, 480)));
        }
        let (visible, hidden) = (scene.sources[0].id, scene.sources[1].id);
        for (pressure, ttl) in [(1, 180), (2, 15), (4, 0)] {
            frame_of(&mut comp, &scene);
            comp.retain_sources(&HashMap::from([(visible, true)]), None);
            let mut cache = comp.cache.borrow_mut();
            let since = cache[&hidden][0].hidden_since.unwrap();
            if ttl > 0 {
                trim_images(&mut cache, since + std::time::Duration::from_secs(ttl - 1), pressure);
                assert!(cache.contains_key(&hidden));
            }
            trim_images(&mut cache, since + std::time::Duration::from_secs(ttl), pressure);
            assert!(!cache.contains_key(&hidden));
            assert!(cache.contains_key(&visible));
        }
    });
}

#[test]
fn images_of_another_scene_stay_rasterized_within_a_budget() {
    objc2::rc::autoreleasepool(|_| {
        let metal = MetalResources::prepare().expect("Metal");
        let mut comp = Compositor::new(metal);
        let mut scene = Scene::new("Prueba");
        for text in ["Uno", "Dos"] {
            let kind = SourceKind::Text { text: text.into(), size: 48.0, rgb: 0xFFFFFF };
            scene.sources.push(Source::new(text, kind, (1920, 1080)));
        }
        frame_of(&mut comp, &scene);
        let (first, second) = (scene.sources[0].id, scene.sources[1].id);
        let raster = |comp: &Compositor, id| comp.cache.borrow()[&id][0].raster.clone().unwrap();
        let before = raster(&comp, first);
        // Se cambia a una escena sin ellas: siguen rasterizadas…
        comp.retain_sources(&HashMap::from([(first, false)]), None);
        std::thread::sleep(std::time::Duration::from_millis(2));
        comp.retain_sources(&HashMap::new(), None);
        assert_eq!(comp.cache.borrow().len(), 2);
        // …y al volver se usa la misma imagen, sin rasterizarla otra vez.
        comp.retain_sources(&HashMap::from([(first, true), (second, true)]), None);
        frame_of(&mut comp, &scene);
        assert!(std::rc::Rc::ptr_eq(&before, &raster(&comp, first)));
        assert!(comp.cache.borrow()[&first][0].hidden_since.is_none());
        // Sin sitio para las dos ocultas, se suelta la que lleva más tiempo oculta.
        comp.retain_sources(&HashMap::from([(second, true)]), None);
        std::thread::sleep(std::time::Duration::from_millis(2));
        comp.retain_sources(&HashMap::new(), None);
        let one = { let r = raster(&comp, second); r.buffer.width() as u64 * r.buffer.height() as u64 * 4 };
        evict_hidden(&mut comp.cache.borrow_mut(), one);
        let cache = comp.cache.borrow();
        assert!(!cache.contains_key(&first) && cache.contains_key(&second));
    });
}

#[test]
fn file_images_load_off_the_compositor_thread() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("logo.png");
        let card = rasterize_card(&text_card("Logo", 64.0, 0xFFFFFF).unwrap()).unwrap();
        platform::ci::write_png(&card, png.to_str().unwrap()).unwrap();
        let mut scene = Scene::new("Prueba");
        let kind = SourceKind::Image { path: png.to_string_lossy().into() };
        scene.sources.push(Source::new("Logo", kind, (1920, 1080)));
        let wait = |comp: &mut Compositor, scene: &Scene| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut layers = comp.compose(scene, |_| None);
            while comp.waiting_for_images() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
                layers = comp.compose(scene, |_| None);
            }
            layers
        };
        assert!(comp.compose(&scene, |_| None).is_empty(), "no espera a la imagen");
        assert!(comp.waiting_for_images());
        scene.sources[0].opacity = 0.;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while comp.waiting_for_images() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
            comp.poll_images();
        }
        assert!(comp.has_fresh_images());
        assert!(comp.compose(&scene, |_| None).is_empty());
        assert!(!comp.has_fresh_images());
        scene.sources[0].opacity = 1.;
        assert_eq!(comp.compose(&scene, |_| None).len(), 1);
        assert!(!comp.waiting_for_images());
        // Un archivo que no existe no deja la composición esperando.
        scene.sources[0].kind = SourceKind::Image { path: dir.path().join("no.png").to_string_lossy().into() };
        assert!(wait(&mut comp, &scene).is_empty());
        assert!(!comp.waiting_for_images());
    });
}

/// Lo que cuesta en el hilo de composición la primera aparición de una
/// imagen y las siguientes. `MIDULIVE_BENCH_IMAGES=a.png,b.png`.
#[test]
#[ignore = "medición de rendimiento"]
fn image_first_appearance_cost() {
    let paths = std::env::var("MIDULIVE_BENCH_IMAGES").unwrap_or_default();
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        for path in paths.split(',').filter(|p| !p.is_empty()) {
            let mut scene = Scene::new("Bench");
            scene.sources.push(Source::new("Imagen", SourceKind::Image { path: path.into() }, (1920, 1080)));
            let start = std::time::Instant::now();
            assert!(comp.compose(&scene, |_| None).is_empty());
            let composing = start.elapsed();
            while comp.compose(&scene, |_| None).is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let ready = start.elapsed();
            let start = std::time::Instant::now();
            frame_of(&mut comp, &scene);
            println!(
                "{path}: lista en {:.1} ms (en otro hilo), primera composición {:.3} ms, siguientes {:.3} ms",
                ready.as_secs_f64() * 1e3, composing.as_secs_f64() * 1e3, start.elapsed().as_secs_f64() * 1e3,
            );
        }
    });
}
