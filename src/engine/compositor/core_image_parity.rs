use super::*;

fn ci_text(text: &str, font: &NSFont, rgb: u32) -> Option<Retained<CIImage>> {
    platform::ci::text_image(&attributed(text, font, rgb))
}

fn ci_rounded(w: f64, h: f64, rgb: u32, alpha: f64, radius: f64) -> Retained<CIImage> {
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
    let [r, g, b] = platform::cg::rgb_components(rgb);
    let fill = [r, g, b, alpha];
    platform::ci::rounded_rect(rect, radius.min(w.min(h) / 2.0), fill).unwrap()
}

fn moved(image: &CIImage, tx: f64, ty: f64) -> Retained<CIImage> {
    image.translated(tx, ty)
}

/// Referencia: la cuenta atrás compuesta con CoreImage.
fn ci_countdown(text: &str, style: &CountdownStyle) -> Option<Retained<CIImage>> {
    let text_image = ci_text(text, &countdown_font(style), style.rgb)?;
    if !style.background {
        return Some(text_image);
    }
    let extent = text_image.bounds();
    let pad = style.bg_padding.clamp(0.0, 1000.0).round() as f64;
    let (w, h) = (extent.size.width.ceil() + pad * 2.0, extent.size.height.ceil() + pad * 2.0);
    let radius = (style.bg_radius.max(0.0) as f64).min(w.min(h) / 2.0);
    let background = ci_rounded(w, h, style.bg_rgb, style.bg_opacity.clamp(0.0, 1.0) as f64, radius);
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
    let text = moved(&text_image, pad - extent.origin.x, pad - extent.origin.y);
    Some(text.over(&background).cropped(rect))
}

/// Referencia: la misma tarjeta (fondos y textos) compuesta con CoreImage.
fn ci_card(card: &Card) -> Option<Retained<CIImage>> {
    let (w, h) = card.size;
    let bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
    let mut image = platform::ci::rounded_rect(bounds, 0.0, [0.0; 4])?;
    for fill in &card.fills {
        let (fw, fh) = (fill.rect.size.width, fill.rect.size.height);
        let shape = ci_rounded(fw, fh, fill.rgb, fill.alpha, fill.radius);
        image = moved(&shape, fill.rect.origin.x, fill.rect.origin.y).over(&image);
    }
    for (block, origin) in &card.texts {
        let TextContent::AppKit(string) = &block.content else { return None };
        let text = platform::ci::text_image(string)?;
        let extent = text.bounds();
        image = moved(&text, origin.x - extent.origin.x, origin.y - extent.origin.y).over(&image);
    }
    Some(image.cropped(bounds))
}

fn pixels(buffer: &PixelBuffer) -> Vec<u8> {
    let lock = buffer.lock_read().expect("bloqueo");
    let plane = lock.plane(0).expect("plano");
    let mut out = Vec::with_capacity(buffer.width() * buffer.height() * 4);
    for row in 0..buffer.height() {
        out.extend_from_slice(plane.row(row, buffer.width() * 4));
    }
    out
}

/// Mismo tamaño y, por canal, diferencia máxima y media acotadas.
fn assert_same(label: &str, reference: Retained<CIImage>, card: Card, comp: &mut Compositor, max_allowed: u8) {
    let expected = rasterize_on(&comp.metal.device, reference).expect("referencia de CoreImage");
    let actual = rasterize_card(&card).expect("tarjeta");
    let size = (expected.width(), expected.height());
    assert_eq!(size, (actual.width(), actual.height()), "{label}: tamaño");
    assert_eq!(card.pixel_size(), (size.0 as f32, size.1 as f32), "{label}: tamaño medido");
    let (a, b) = (pixels(&expected), pixels(&actual));
    let max = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
    let mean = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len() as f64;
    assert!(max <= max_allowed && mean < 0.3, "{label}: diferencia máxima {max}, media {mean:.3}");
}

#[test]
fn text_countdown_and_chat_match_core_image() {
    objc2::rc::autoreleasepool(|_| {
        let mut comp = Compositor::new(MetalResources::prepare().expect("Metal"));
        comp.set_canvas(16, 16);
        for (text, size, rgb) in [
            ("Midulive en directo", 120.0, 0xFFFFFF),
            ("Hola", 13.0, 0xFF8800),
            ("Línea uno\nlínea dos más larga", 48.0, 0x22CC88),
            ("emoji 🚀 ñ", 40.0, 0xFFFFFF),
        ] {
            let font = NSFont::boldSystemFontOfSize(size as f64);
            assert_same(text, ci_text(text, &font, rgb).unwrap(), text_card(text, size, rgb).unwrap(), &mut comp, 8);
        }
        let styles = [
            CountdownStyle::default(),
            CountdownStyle { background: false, ..CountdownStyle::default() },
            CountdownStyle { bg_rgb: 0xCC2244, bg_opacity: 0.9, rgb: 0xFFEE00, bg_radius: 60.0, ..CountdownStyle::default() },
            CountdownStyle { font: CountdownFont::Serif, weight: CountdownWeight::Black, size: 64.0, ..CountdownStyle::default() },
        ];
        for style in &styles {
            for text in ["04:59", "Empezamos en 00:07", "¡Empezamos!"] {
                let label = format!("{text} {style:?}");
                assert_same(&label, ci_countdown(text, style).unwrap(), countdown_card(text, style).unwrap(), &mut comp, 16);
            }
        }
        let chat = ChatHighlight {
            name: "midudev".into(),
            color: 0x9146FF,
            text: "¿Alguien ha probado ya el nuevo modo para enseñar mensajes del chat en el directo? 🚀".into(),
            ..Default::default()
        };
        let style = ChatOverlayStyle::default();
        // Las esquinas y el círculo difieren en algún píxel del borde (antialias).
        let card = chat_card(&chat, &style, 640.0).unwrap();
        assert_same("chat", ci_card(&card).unwrap(), card, &mut comp, 24);
    });
}
