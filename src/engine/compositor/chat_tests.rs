use super::*;

/// Capas de la tarjeta del chat: (sombra, tarjeta).
fn chat_layers(comp: &mut Compositor, scene: &Scene) -> (Layer, Layer) {
    let mut layers = comp.compose(scene, |_| None).into_iter();
    (layers.next().expect("sombra"), layers.next().expect("tarjeta"))
}

#[test]
fn chat_enters_animated_and_centers_on_vertical() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        comp.set_canvas(1920, 1080);
        let mut scene = Scene::new("Chat");
        scene.sources.push(Source::new("Chat", SourceKind::Chat(Default::default()), (1920, 1080)));
        let keep = HashMap::from([(scene.sources[0].id, true)]);
        let chat = ChatHighlight { name: "midu".into(), color: 0xFFD600, text: "Hola".into(), ..Default::default() };
        comp.retain_sources(&keep, Some(std::sync::Arc::new(chat.clone())));
        assert!(comp.animating());
        let (_, entering) = chat_layers(&mut comp, &scene);
        assert!(entering.opacity < 0.5, "empieza casi transparente: {}", entering.opacity);
        // Ya ha entrado: en su sitio, pegada abajo a la izquierda.
        comp.clock = comp.chat_since.unwrap() + CHAT_ENTRANCE;
        assert!(!comp.animating());
        let (shadow, card) = chat_layers(&mut comp, &scene);
        let source = &scene.sources[0];
        assert_eq!((card.opacity, shadow.opacity), (1.0, 1.0));
        assert_eq!((card.x, card.y + card.h), (source.x, source.y + source.h));
        assert!(entering.y > card.y && entering.w == card.w, "sólo sube al entrar");
        // El mismo mensaje no vuelve a animarse; otro sí.
        comp.retain_sources(&keep, Some(std::sync::Arc::new(chat.clone())));
        assert!(!comp.animating());
        // Ni cuando llega su avatar.
        let with_avatar = ChatHighlight { avatar: Some([0u8; 4].into()), ..chat.clone() };
        comp.retain_sources(&keep, Some(std::sync::Arc::new(with_avatar)));
        assert!(!comp.animating());
        let other = ChatHighlight { key: 1, text: "Otro".into(), ..chat };
        comp.retain_sources(&keep, Some(std::sync::Arc::new(other)));
        assert!(comp.animating());
        // Antes de que entre, el anterior se va desde donde estaba.
        let (_, replaced) = chat_layers(&mut comp, &scene);
        assert_eq!((replaced.y, replaced.opacity), (card.y, 1.0));
        comp.set_clock(comp.clock + CHAT_EXIT);
        let incoming = chat_layers(&mut comp, &scene).1;
        assert!(incoming.opacity > 0.5 && incoming.opacity < 1.);
        comp.clock = comp.chat_since.unwrap() + CHAT_ENTRANCE;
        let (_, card) = chat_layers(&mut comp, &scene);
        assert!(card.opacity == 1.0 && !comp.animating() && !comp.needs_chat_settle());
        // Al quitarlo, se va con la animación al revés y deja de pintarse.
        comp.retain_sources(&keep, None);
        chat_layers(&mut comp, &scene);
        assert!(comp.animating() && comp.needs_chat_settle());
        comp.clock += CHAT_EXIT / 2;
        let (_, leaving) = chat_layers(&mut comp, &scene);
        assert!(leaving.opacity > 0.3 && leaving.opacity < 0.8 && leaving.y > card.y, "a medio salir: {}", leaving.opacity);
        comp.set_clock(comp.clock + CHAT_EXIT);
        assert!(!comp.animating() && comp.needs_chat_settle(), "falta componer el fotograma sin él");
        assert!(comp.compose(&scene, |_| None).is_empty() && !comp.needs_chat_settle());
        comp.retain_sources(&keep, Some(std::sync::Arc::new(ChatHighlight { text: "Otro".into(), ..Default::default() })));
        // En vertical va centrada en su caja.
        comp.set_canvas(1080, 1920);
        comp.chat_since = None;
        scene.sources[0] = Source { id: scene.sources[0].id, ..Source::new("Chat", SourceKind::Chat(Default::default()), (1080, 1920)) };
        let (_, card) = chat_layers(&mut comp, &scene);
        let source = &scene.sources[0];
        assert!(((card.x + card.w / 2.0) - (source.x + source.w / 2.0)).abs() < 0.5);
        assert!(((card.y + card.h / 2.0) - (source.y + source.h / 2.0)).abs() < 0.5);
    });
}

/// A 30 fps ningún fotograma da un salto, ni al arrancar ni al frenar.
#[test]
fn chat_moves_in_small_steps() {
    let frame = std::time::Duration::from_secs(1) / 30;
    let poses: Vec<_> = (0..=22).map(|i| ChatPose::entering(frame * i)).collect();
    assert_eq!((poses[0], poses[22]), (ChatPose { drop: 1.0, opacity: 0.0 }, ChatPose::RESTED));
    let steps: Vec<_> = poses.windows(2).map(|p| p[0].drop - p[1].drop).collect();
    assert!(steps.iter().all(|step| (0.0..0.15).contains(step)), "{steps:?}");
    assert!(steps.windows(2).all(|s| (s[0] - s[1]).abs() < 0.07), "{steps:?}");
}

#[test]
fn interrupted_highlight_preserves_position_and_velocity() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let delta = Duration::from_millis(1);
    for age in [40, 100, 160, 280, 520] {
        let age = Duration::from_millis(age);
        let before = ChatPose::entering(age - delta);
        let start = ChatPose::entering(age);
        for replaced in [true, false] {
            let old = DepartingChat { chat: Default::default(), since: now, age, replaced };
            assert_eq!(old.pose(now), start);
            let next = old.pose(now + delta);
            assert!(((start.drop - before.drop) - (next.drop - start.drop)).abs() < 0.0001);
            let mut opacity = start.opacity;
            for ms in 1..=280 {
                let pose = old.pose(now + Duration::from_millis(ms));
                assert!(pose.opacity <= opacity);
                opacity = pose.opacity;
            }
            assert_eq!(opacity, 0.);
        }
    }
}

#[test]
fn rapid_highlights_settle_without_a_blank_frame_or_stale_images() {
    use std::time::Duration;
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        let mut scene = Scene::new("Chat");
        let source = Source::new("Chat", SourceKind::Chat(Default::default()), (1920, 1080));
        let id = source.id;
        let keep = HashMap::from([(id, true)]);
        scene.sources.push(source);
        let start = comp.clock;
        for i in 0..120 {
            comp.set_clock(start + Duration::from_secs_f64(i as f64 / 60.));
            if matches!(i, 0 | 40 | 45 | 53 | 57) {
                let chat = ChatHighlight { key: i, text: format!("Prueba {i}"), ..Default::default() };
                comp.retain_sources(&keep, Some(chat.into()));
            }
            let layers = comp.compose(&scene, |_| None);
            if i > 0 {
                assert!(layers.iter().any(|l| l.opacity > 0.), "fotograma {i}");
            }
            assert!(comp.chat_leaving.len() <= 2);
        }
        assert_eq!(comp.chat.as_ref().unwrap().key, 57);
        assert_eq!(comp.cache.borrow()[&id].len(), 1);
        assert!(comp.chat_leaving.is_empty() && !comp.animating() && !comp.needs_chat_settle());
    });
}

#[test]
fn wraps_words_and_long_words() {
    let measure = |t: &str| t.chars().count() as f64 * 10.0;
    assert_eq!(wrap_lines("hola que tal estas", 90.0, measure), ["hola que", "tal estas"]);
    assert_eq!(wrap_lines("abcdefghijkl", 50.0, measure), ["abcde", "fghij", "kl"]);
    assert_eq!(wrap_lines("uno\ndos", 500.0, measure), ["uno", "dos"]);
    assert!(wrap_lines("   ", 50.0, measure).is_empty());
}

#[test]
fn chat_card_wraps_to_width() {
    let style = ChatOverlayStyle::default();
    let short = ChatHighlight { name: "midudev".into(), color: 0xFF4500, text: "Hola".into(), ..Default::default() };
    let long = ChatHighlight { text: "Este es un mensaje bastante largo que tiene que ocupar varias líneas en la tarjeta".into(), ..short.clone() };
    let (sw, sh) = chat_size(&short, &style, 600.0).unwrap();
    let (lw, lh) = chat_size(&long, &style, 600.0).unwrap();
    assert!(sw < 600.0 && lw <= 600.0, "{sw} {lw}");
    assert!(lh > sh * 1.5, "el mensaje largo ocupa varias líneas: {sh} → {lh}");
}

/// `MIDULIVE_CHAT_PNG=/ruta.png cargo test -- --ignored chat_card_png`: guarda la tarjeta para verla.
#[test]
#[ignore]
fn chat_card_png() {
    let path = std::env::var("MIDULIVE_CHAT_PNG").expect("MIDULIVE_CHAT_PNG");
    // Con `MIDULIVE_CHAT_IMAGE=/ruta.png`, esa imagen hace de avatar y de emoji.
    let image: Option<std::sync::Arc<Vec<u8>>> =
        std::env::var("MIDULIVE_CHAT_IMAGE").ok().map(|path| std::fs::read(path).unwrap().into());
    let text = "¿Alguien ha probado :a: ya el nuevo modo de Midulive para enseñar mensajes del chat en el directo? 🚀 :a::a:";
    let chat = ChatHighlight {
        name: "midudev".into(),
        color: 0x9146FF,
        text: text.into(),
        avatar: image.as_ref().map(|i| i.as_slice().into()),
        emotes: image.iter().flat_map(|i| text.match_indices(":a:").map(|(at, _)| (at..at + 3, i.clone()))).collect(),
        ..Default::default()
    };
    objc2::rc::autoreleasepool(|_| {
        let card = chat_card(&chat, &ChatOverlayStyle::default(), 640.0).unwrap();
        let buffer = rasterize_card(&card).unwrap();
        platform::ci::write_png(&buffer, &path).unwrap();
    });
}
