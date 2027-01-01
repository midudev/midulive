//! Rasterización de textos, mensajes individuales y cuentas atrás.

use super::*;

// ---------- Textos con CoreGraphics ----------
//
// Textos, cuentas atrás y mensajes del chat cambian a menudo (una cuenta atrás,
// cada segundo). Rasterizarlos con CoreImage obliga a crear un `CIContext`:
// ~20 ms de CPU en el hilo de composición, escrituras en disco (caché de
// librerías Metal) y un pico de ~150 MB. Con CoreGraphics cuesta ~1 ms y da los
// mismos píxeles: el texto se dibuja como `CIAttributedTextImageGenerator`
// (AppKit sin suavizado de fuentes) y, si hay fondo, se compone en luz lineal
// como haría CoreImage. Las cajas siguen saliendo del generador de CoreImage
// (medir no necesita contexto), así que los tamaños no cambian.

/// Texto listo para dibujar con su caja.
pub(super) struct TextBlock {
    pub(super) content: TextContent,
    pub(super) extent: CGRect,
}

pub(super) enum TextContent {
    /// Con AppKit y la caja que le da CoreImage. No vale en segundo plano.
    AppKit(Retained<NSAttributedString>),
    /// Una línea de Core Text.
    Line(Line),
}

/// Rectángulo redondeado relleno de un color.
pub(super) struct Fill {
    pub(super) rect: CGRect,
    pub(super) rgb: u32,
    pub(super) alpha: f64,
    pub(super) radius: f64,
}

impl Fill {
    /// Ocupa toda la tarjeta (el fondo).
    pub(super) fn whole(size: (f64, f64), rgb: u32, alpha: f64, radius: f64) -> Self {
        Self { rect: CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(size.0, size.1)), rgb, alpha, radius }
    }
}

/// Imagen hecha de rectángulos redondeados (el primero, el fondo) y textos
/// encima, en coordenadas con el origen abajo a la izquierda (como CoreImage).
pub(super) struct Card {
    pub(super) size: (f64, f64),
    /// Se pintan en orden, antes que las imágenes y los textos.
    pub(super) fills: Vec<Fill>,
    pub(super) images: Vec<CardImage>,
    /// Cada texto con la esquina inferior izquierda de su caja.
    pub(super) texts: Vec<(TextBlock, CGPoint)>,
    /// Desenfoque de la sombra de imágenes y textos (0 = sin sombra).
    pub(super) shadow: f64,
}

pub(super) struct CardImage {
    pub(super) image: CFRetained<CGImage>,
    pub(super) rect: CGRect,
    pub(super) radius: f64,
}

impl CardImage {
    /// `image` entera y centrada en `area`, sin deformarla.
    pub(super) fn contained(image: CFRetained<CGImage>, area: CGRect) -> Self {
        let (iw, ih) = (CGImage::width(Some(&image)).max(1) as f64, CGImage::height(Some(&image)).max(1) as f64);
        let scale = (area.size.width / iw).min(area.size.height / ih);
        let (w, h) = (iw * scale, ih * scale);
        let origin =
            CGPoint::new(area.origin.x + (area.size.width - w) / 2.0, area.origin.y + (area.size.height - h) / 2.0);
        Self { image, rect: CGRect::new(origin, CGSize::new(w, h)), radius: 0.0 }
    }
}

impl Card {
    /// Un texto suelto, del tamaño de su caja.
    pub(super) fn text(block: TextBlock) -> Self {
        let size = (block.extent.size.width.ceil(), block.extent.size.height.ceil());
        Self { size, fills: Vec::new(), images: Vec::new(), texts: vec![(block, CGPoint::new(0.0, 0.0))], shadow: 0.0 }
    }

    pub(super) fn pixel_size(&self) -> (f32, f32) {
        (self.size.0.ceil() as f32, self.size.1.ceil() as f32)
    }
}

/// Crea, mide o dibuja textos de AppKit, de uno en uno: si dos hilos sueltan una
/// `NSFont` a la vez (la interfaz también mide cuentas atrás), el proceso puede caer.
pub(super) fn appkit_text<T>(work: impl FnOnce() -> T) -> T {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    objc2::rc::autoreleasepool(|_| work())
}

/// ¿Se pinta esta fuente en su lienzo?
pub(super) fn composed(source: &Source) -> bool {
    source.visible && source.w >= 1.0 && source.h >= 1.0 && source.opacity > 0.001
}

/// Ancho en el que se parte el mensaje destacado.
pub(super) fn chat_wrap(source: &Source) -> f32 {
    source.w.max(120.0)
}

/// Dibuja la tarjeta de una fuente: un texto, una cuenta atrás, un mensaje o una
/// alerta. Sirve desde cualquier hilo.
pub(super) fn draw_card(kind: &SourceKind, detail: &ImageDetail, pool: &mut Option<BufferPool>) -> Option<PixelBuffer> {
    appkit_text(|| {
        let card = match (kind, detail) {
            (SourceKind::Text { text, size, rgb }, ImageDetail::Static) => text_card(text, *size, *rgb),
            (SourceKind::Countdown(countdown), ImageDetail::Countdown { seconds, finished }) => {
                countdown_card(&countdown.text_for(*seconds, *finished), &countdown.style)
            }
            (SourceKind::Chat(style), ImageDetail::Chat(chat, wrap)) => chat_card(chat, style, *wrap),
            (SourceKind::TwitchAlerts(style), ImageDetail::TwitchAlert(alert, wrap)) => twitch_alerts::alert_card(alert, style, *wrap),
            _ => None,
        };
        rasterize_card_with_pool(&card?, pool)
    })
}

pub(super) fn attributed(text: &str, font: &NSFont, rgb: u32) -> Retained<NSAttributedString> {
    platform::text::attributed(text, font, rgb)
}

pub(super) fn text_block(text: &str, font: &NSFont, rgb: u32) -> Option<TextBlock> {
    if text.is_empty() {
        return None;
    }
    let string = attributed(text, font, rgb);
    let extent = platform::ci::text_image(&string)?.bounds();
    Some(TextBlock { content: TextContent::AppKit(string), extent })
}

/// Como `text_block`, en una línea y desde cualquier hilo.
pub(super) fn line_block(text: &str, font: &LineFont, rgb: u32) -> Option<TextBlock> {
    if text.is_empty() {
        return None;
    }
    let line = Line::new(text, font, rgb)?;
    let extent = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(line.width, line.height));
    Some(TextBlock { content: TextContent::Line(line), extent })
}

pub(super) fn text_card(text: &str, size: f32, rgb: u32) -> Option<Card> {
    let font = NSFont::boldSystemFontOfSize(size.clamp(4.0, 2000.0) as f64);
    text_block(text, &font, rgb).map(Card::text)
}

/// Contexto de mapa de bits BGRA premultiplicado (el formato de las fuentes).
pub(super) fn bgra_context(w: usize, h: usize) -> Option<CFRetained<CGContext>> {
    let color_space = platform::cg::srgb()?;
    // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA premultiplicado.
    platform::cg::bitmap_context(w, h, 8, &color_space, 2 | (2 << 12))
}

/// Dibuja `block` con su caja empezando en `origin`, como CoreImage: sin
/// suavizado de fuentes (que engorda los trazos sobre fondo transparente).
fn draw_text(ctx: &CGContext, block: &TextBlock, origin: CGPoint) {
    CGContext::set_should_smooth_fonts(Some(ctx), false);
    CGContext::set_allows_font_smoothing(Some(ctx), false);
    let string = match &block.content {
        TextContent::AppKit(string) => string,
        TextContent::Line(line) => return line.draw(ctx, origin),
    };
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(ctx, false);
    let previous = NSGraphicsContext::currentContext();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    let size = CGSize::new(block.extent.size.width.ceil(), block.extent.size.height.ceil());
    string.drawWithRect_options_context(
        CGRect::new(origin, size),
        NSStringDrawingOptions::UsesLineFragmentOrigin,
        None,
    );
    NSGraphicsContext::setCurrentContext(previous.as_deref());
}

/// El texto rasterizado a su tamaño (como la imagen del generador de CoreImage).
fn text_bitmap(block: &TextBlock) -> Option<CFRetained<CGImage>> {
    let (w, h) = (block.extent.size.width.ceil() as usize, block.extent.size.height.ceil() as usize);
    let ctx = bgra_context(w.max(1), h.max(1))?;
    draw_text(&ctx, block, CGPoint::new(0.0, 0.0));
    CGBitmapContextCreateImage(Some(&ctx))
}

/// Rasteriza `card` en un buffer BGRA premultiplicado con IOSurface.
#[cfg(test)]
pub(super) fn rasterize_card(card: &Card) -> Option<PixelBuffer> {
    let mut pool = None;
    rasterize_card_with_pool(card, &mut pool)
}

/// Pinta los fondos, las imágenes y los textos de `card`.
pub(super) fn paint_card(ctx: &CGContext, card: &Card) {
    for &Fill { rect, rgb, alpha, radius } in &card.fills {
        let color = platform::cg::srgb_color(rgb, alpha);
        let radius = radius.clamp(0.0, rect.size.width.min(rect.size.height) / 2.0);
        let path = platform::cg::rounded_rect(rect, radius);
        CGContext::set_fill_color_with_color(Some(ctx), Some(&color));
        CGContext::add_path(Some(ctx), Some(&path));
        CGContext::fill_path(Some(ctx));
    }
    CGContext::set_interpolation_quality(Some(ctx), CGInterpolationQuality::High);
    if card.shadow > 0.0 {
        let color = CGColor::new_srgb(0.0, 0.0, 0.0, 0.9);
        CGContext::set_shadow_with_color(Some(ctx), CGSize::new(0.0, -card.shadow * 0.25), card.shadow, Some(&color));
    }
    for CardImage { image, rect, radius } in &card.images {
        CGContext::save_g_state(Some(ctx));
        if *radius > 0.0 {
            CGContext::add_path(Some(ctx), Some(&platform::cg::rounded_rect(*rect, *radius)));
            CGContext::clip(Some(ctx));
        }
        CGContext::draw_image(Some(ctx), *rect, Some(image));
        CGContext::restore_g_state(Some(ctx));
    }
    for (block, origin) in &card.texts {
        if matches!(block.content, TextContent::Line(_)) {
            draw_text(ctx, block, *origin);
            continue;
        }
        let Some(bitmap) = text_bitmap(block) else { continue };
        let size = CGSize::new(block.extent.size.width.ceil(), block.extent.size.height.ceil());
        CGContext::draw_image(Some(ctx), CGRect::new(*origin, size), Some(&bitmap));
    }
}

fn rasterize_card_with_pool(card: &Card, cached_pool: &mut Option<BufferPool>) -> Option<PixelBuffer> {
    let (w, h) = (card.size.0.ceil(), card.size.1.ceil());
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 || w > 16384.0 || h > 16384.0 {
        return None;
    }
    let (wu, hu) = (w as usize, h as usize);
    // Para la composición: el resultado en luz lineal (16 bits, como CoreImage).
    let composed = if card.fills.is_empty() && card.images.is_empty() && card.texts.len() == 1 && card.shadow <= 0.0 {
        None
    } else {
        let linear = platform::cg::extended_linear_srgb()?;
        // kCGImageAlphaPremultipliedLast | kCGBitmapFloatComponents | kCGBitmapByteOrder16Little.
        let ctx = platform::cg::bitmap_context(wu, hu, 16, &linear, 1 | (1 << 8) | (1 << 12))?;
        paint_card(&ctx, card);
        Some(CGBitmapContextCreateImage(Some(&ctx))?)
    };
    let image = match composed {
        Some(image) => image,
        None => {
            // Un texto suelto, dibujado a su tamaño (el de la tarjeta).
            let ctx = bgra_context(wu, hu)?;
            if let Some((block, origin)) = card.texts.first() {
                draw_text(&ctx, block, *origin);
            }
            CGBitmapContextCreateImage(Some(&ctx))?
        }
    };
    let (w32, h32) = (wu as u32, hu as u32);
    let reuse = cached_pool.as_ref().is_some_and(|p| (p.width, p.height) == (w32, h32));
    if !reuse {
        *cached_pool = Some(BufferPool::new(w32, h32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709)?);
    }
    let mut buffer = cached_pool.as_ref()?.next_mut()?;
    let color_space = platform::cg::srgb()?;
    buffer.draw_image(&image, &color_space).then(|| buffer.into_shared())
}

// ---------- Mensaje del chat ----------

/// Reparte `text` en líneas que no superan `max` según `measure`. Las palabras
/// más largas que una línea se parten por caracteres. Busca cada corte por
/// bisección: medir texto es lo que más cuesta, y un enlace o un mensaje de spam
/// de cientos de caracteres no puede costar una medida por carácter.
pub(super) fn wrap_lines(text: &str, max: f64, mut measure: impl FnMut(&str) -> f64) -> Vec<String> {
    // El mayor `n` de `1..=len` con el que cabe `text(n)`; 0 si no cabe ninguno.
    let mut longest = |len: usize, text: &dyn Fn(usize) -> String| {
        let (mut lo, mut hi, mut mid) = (0, len, len);
        while lo < hi {
            if measure(&text(mid)) <= max { lo = mid } else { hi = mid - 1 }
            mid = (lo + hi).div_ceil(2);
        }
        lo
    };
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut words: std::collections::VecDeque<String> = paragraph.split_whitespace().map(String::from).collect();
        while !words.is_empty() {
            let line = |n: usize| words.range(..n).map(String::as_str).collect::<Vec<_>>().join(" ");
            let fit = longest(words.len(), &line);
            if fit > 0 {
                lines.push(line(fit));
                words.drain(..fit);
                continue;
            }
            // No cabe ni una palabra: lo que quepa de ella, y el resto sigue en la siguiente línea.
            let chars: Vec<char> = words.pop_front().unwrap_or_default().chars().collect();
            let fit = longest(chars.len(), &|n| chars[..n].iter().collect()).max(1);
            lines.push(chars.iter().take(fit).collect());
            if fit < chars.len() {
                words.push_front(chars[fit..].iter().collect());
            }
        }
    }
    lines
}

/// Interpolación de quinto grado con velocidad y aceleración nulas en
/// ambos extremos. La simetría evita sobrepasar el destino por redondeo.
pub(super) fn glide(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let x = t.min(1. - t);
    let value = x * x * x * (10. + x * (6. * x - 15.));
    if t < 0.5 { value } else { 1. - value }
}

/// Lo que tarda en entrar el mensaje del chat.
pub(super) const CHAT_ENTRANCE: std::time::Duration = std::time::Duration::from_millis(520);
/// Lo que tarda en irse.
pub(super) const CHAT_EXIT: std::time::Duration = std::time::Duration::from_millis(280);
pub(super) const CHAT_RELAY: std::time::Duration = std::time::Duration::from_millis(140);

pub(super) struct DepartingChat {
    pub(super) chat: std::sync::Arc<ChatHighlight>,
    pub(super) since: std::time::Instant,
    pub(super) age: std::time::Duration,
    pub(super) replaced: bool,
}

impl DepartingChat {
    pub(super) fn pose(&self, clock: std::time::Instant) -> ChatPose {
        let elapsed = clock.saturating_duration_since(self.since);
        let t = elapsed.as_secs_f32() / CHAT_EXIT.as_secs_f32();
        // Si se interrumpe la subida, conserva su velocidad y cambia de
        // dirección gradualmente. No recupera opacidad al empezar a salir.
        let rising = ChatPose::entering(self.age + elapsed);
        let from = ChatPose::entering(self.age);
        // En el relevo ambas tarjetas avanzan hacia arriba, sin cruzarse.
        let target = if self.replaced { -0.62 } else { 0.72 };
        let fade = if self.replaced { t * 1.18 } else { t };
        ChatPose {
            drop: rising.drop + (target - rising.drop) * glide(t),
            opacity: from.opacity * (1. - glide(fade)),
        }
    }
}

/// Dónde está el mensaje del chat mientras entra o sale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChatPose {
    /// Desplazamiento vertical relativo. Cero es reposo, negativo sube al dar paso al siguiente.
    pub(super) drop: f32,
    pub(super) opacity: f32,
}

impl ChatPose {
    pub(super) const RESTED: Self = Self { drop: 0.0, opacity: 1.0 };

    /// La tarjeta se vuelve legible antes de asentarse. La trayectoria
    /// tiene un frenado largo, sin rebote ni cambios de escala del texto.
    pub(super) fn entering(elapsed: std::time::Duration) -> Self {
        let t = elapsed.as_secs_f32() / CHAT_ENTRANCE.as_secs_f32();
        if t >= 1. {
            return Self::RESTED;
        }
        Self {
            drop: (1. - t).powi(4) * (1. + 4. * t + 10. * t * t),
            opacity: glide(t * 2.6),
        }
    }
}

/// Fondo de la tarjeta del chat (y color de la inicial del autor).
pub(super) const CHAT_BACKGROUND: u32 = 0x101116;
/// Radio de la tarjeta del chat, en proporción al tamaño de letra.
pub(super) const CHAT_RADIUS: f64 = 0.55;

/// Inicial del autor para su círculo: la primera letra o cifra del nombre (sin
/// la @ de YouTube), en mayúscula.
pub(super) fn chat_initial(name: &str) -> Option<String> {
    let name = name.trim();
    let first = name.chars().find(|c| c.is_alphanumeric()).or_else(|| name.chars().next())?;
    Some(first.to_uppercase().collect())
}

/// Ocupa en el texto el sitio de un emoji con imagen.
const EMOTE: char = '\u{FFFC}';
/// Al principio del texto, deja un hueco para lo que vaya delante.
pub(super) const LEAD: char = '\u{FFFB}';

/// El texto del mensaje con `EMOTE` en lugar de cada emoji con imagen, y esas
/// imágenes en orden. Las que no se pueden leer se quedan como texto; las que aún
/// no han llegado (sin bytes), como un hueco.
pub(super) fn chat_text(chat: &ChatHighlight) -> (String, Vec<Option<CFRetained<CGImage>>>) {
    rich_text(&chat.text, &chat.emotes)
}

/// Ver `chat_text`.
pub(super) fn rich_text(
    message: &str,
    emotes: &[(std::ops::Range<usize>, std::sync::Arc<Vec<u8>>)],
) -> (String, Vec<Option<CFRetained<CGImage>>>) {
    let (mut text, mut images, mut at) = (String::new(), Vec::new(), 0);
    let plain = |part: &str| part.replace([EMOTE, LEAD], "");
    for (range, bytes) in emotes {
        let (Some(before), true) = (message.get(at..range.start), message.is_char_boundary(range.end)) else { continue };
        let image = platform::cg::decode_image(bytes);
        if image.is_none() && !bytes.is_empty() {
            continue;
        }
        text.push_str(&plain(before));
        text.push(EMOTE);
        images.push(image);
        at = range.end;
    }
    text.push_str(&plain(message.get(at..).unwrap_or_default()));
    (text, images)
}

/// Tarjeta del mensaje destacado: cabecera con la foto del autor (o un círculo
/// de su color con su inicial) y su nombre (en ese color, que la interfaz ya aclara), y
/// debajo el texto partido en líneas de como mucho `max_width` píxeles, todo
/// sobre una caja redondeada oscura.
pub(super) fn chat_card(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<Card> {
    let size = style.size.clamp(8.0, 400.0) as f64;
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.2).round();
    // Entre el círculo y el nombre, y entre la cabecera y el mensaje.
    let (beside, below) = ((size * 0.35).round(), (size * 0.35).round());
    let name_font = NSFont::boldSystemFontOfSize(size * 0.8);
    let initial_font = NSFont::boldSystemFontOfSize(size * 0.62);
    let text_font = NSFont::systemFontOfSize_weight(size, NSFontWeightMedium());
    let inner = (max_width as f64 - pad_x * 2.0).max(size * 4.0);
    let (background, text_color) = chat.background.map_or((CHAT_BACKGROUND, 0xFFFFFF), |rgb| (rgb, chat.color));
    let name = text_block(chat.name.trim(), &name_font, chat.color);
    let (text, emotes) = chat_text(chat);
    let lines = chat_lines(&text, size, inner, 0.0, |text| text_block(text, &text_font, text_color));
    if name.is_none() && lines.is_empty() {
        return None;
    }
    let dims = |block: &TextBlock| (block.extent.size.width.ceil(), block.extent.size.height.ceil());
    let (header_w, header_h) = name.as_ref().map_or((0.0, 0.0), |name| {
        let (w, h) = dims(name);
        (avatar + beside + w, avatar.max(h))
    });
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f64::max);
    let lines_h: f64 = lines.iter().map(|line| line.height).sum();
    let spacing = if name.is_some() && !lines.is_empty() { below } else { 0.0 };
    let (w, h) = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    // Se coloca de arriba abajo; el origen de la tarjeta está abajo.
    let at = |x: f64, top: f64, height: f64| CGPoint::new(x, h - top - height);
    // El color de un Super Chat, sin transparencia para que sea el suyo.
    let mut fills = vec![Fill::whole((w, h), background, if chat.background.is_some() { 1.0 } else { 0.92 }, size * CHAT_RADIUS)];
    let (mut texts, mut images) = (Vec::new(), Vec::new());
    if let Some(name) = name {
        let circle_top = pad_y + ((header_h - avatar) / 2.0).round();
        let circle = CGRect::new(at(pad_x, circle_top, avatar), CGSize::new(avatar, avatar));
        fills.push(Fill { rect: circle, rgb: chat.color, alpha: 1.0, radius: avatar / 2.0 });
        if let Some(image) = chat.avatar.as_deref().and_then(platform::cg::decode_image) {
            images.push(CardImage { image, rect: circle, radius: avatar / 2.0 });
        } else if let Some(letter) = chat_initial(&chat.name).and_then(|c| text_block(&c, &initial_font, background)) {
            let (lw, lh) = dims(&letter);
            let origin = at(pad_x + ((avatar - lw) / 2.0).round(), circle_top + ((avatar - lh) / 2.0).round(), lh);
            texts.push((letter, origin));
        }
        let nh = dims(&name).1;
        texts.push((name, at(pad_x + avatar + beside, pad_y + ((header_h - nh) / 2.0).round(), nh)));
    }
    let mut card = Card { size: (w, h), fills, images, texts, shadow: 0.0 };
    card.add_lines(lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

fn emote_size(size: f64) -> f64 {
    (size * 1.35).round()
}

/// Reparte el texto de un mensaje (ver `chat_text`) en líneas de como mucho
/// `max` píxeles, con sus textos (los crea `block`, a tamaño `size`) y emojis
/// colocados. Si empieza por `LEAD`, deja ahí un hueco de ancho `lead`.
pub(super) fn chat_lines(text: &str, size: f64, max: f64, lead: f64, block: impl Fn(&str) -> Option<TextBlock>) -> Vec<ChatCardLine> {
    let (emote, space) = (emote_size(size), (size * 0.28).round());
    // Reparte una línea en textos y emojis (`None`), cada uno con su x; y su ancho.
    let place = |line: &str| {
        let (line, mut x) = line.strip_prefix(LEAD).map_or((line, 0.0), |rest| (rest, lead));
        let mut parts = Vec::new();
        for (i, part) in line.split(EMOTE).enumerate() {
            if i > 0 {
                parts.push((x, None));
                x += emote;
            }
            let word = part.trim();
            if part.starts_with(' ') {
                x += space;
            }
            if let Some(block) = block(word) {
                let width = block.extent.size.width;
                parts.push((x, Some(block)));
                x += width;
                if part.ends_with(' ') {
                    x += space;
                }
            }
        }
        (parts, x)
    };
    wrap_lines(text, max, |line| place(line).1)
        .iter()
        .map(|line| {
            let (parts, width) = place(line);
            let height = parts.iter().map(|(_, part): &(f64, Option<TextBlock>)| part.as_ref().map_or(emote, |b| b.extent.size.height.ceil()));
            ChatCardLine { width: width.ceil(), height: height.fold(0.0, f64::max), parts, emote }
        })
        .filter(|line| line.width > 0.0)
        .collect()
}

impl Card {
    /// Pone las líneas de un mensaje, con sus emojis en orden, desde `top` hacia abajo.
    pub(super) fn add_lines(&mut self, lines: Vec<ChatCardLine>, emotes: Vec<Option<CFRetained<CGImage>>>, left: f64, mut top: f64) {
        let mut emotes = emotes.into_iter();
        for line in lines {
            for (x, part) in line.parts {
                let height = part.as_ref().map_or(line.emote, |block| block.extent.size.height.ceil());
                let top = top + ((line.height - height) / 2.0).round();
                let origin = CGPoint::new(left + x, self.size.1 - top - height);
                match part {
                    Some(block) => self.texts.push((block, origin)),
                    None => self.images.extend(emotes.next().flatten().map(|image| {
                        CardImage::contained(image, CGRect::new(origin, CGSize::new(line.emote, line.emote)))
                    })),
                }
            }
            top += line.height;
        }
    }
}

/// Línea del mensaje: textos y emojis (`None`), cada uno con su x.
pub(super) struct ChatCardLine {
    parts: Vec<(f64, Option<TextBlock>)>,
    pub(super) width: f64,
    pub(super) height: f64,
    /// Lado de sus emojis.
    emote: f64,
}

/// Tamaño de la tarjeta de un mensaje (para pruebas).
#[cfg(test)]
pub fn chat_size(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<(f32, f32)> {
    appkit_text(|| chat_card(chat, style, max_width).map(|card| card.pixel_size()))
}

// ---------- Cuenta atrás ----------

/// Fuente de la cuenta atrás, siempre con cifras de ancho fijo.
pub(super) fn countdown_font(style: &CountdownStyle) -> Retained<NSFont> {
    let size = style.size.clamp(4.0, 2000.0) as f64;
    let weight = match style.weight {
        CountdownWeight::Regular => NSFontWeightRegular(),
        CountdownWeight::Semibold => NSFontWeightSemibold(),
        CountdownWeight::Bold => NSFontWeightBold(),
        CountdownWeight::Black => NSFontWeightBlack(),
    };
    let design = match style.font {
        CountdownFont::System => return NSFont::monospacedDigitSystemFontOfSize_weight(size, weight),
        CountdownFont::Mono => return NSFont::monospacedSystemFontOfSize_weight(size, weight),
        CountdownFont::Rounded => NSFontDescriptorSystemDesignRounded(),
        CountdownFont::Serif => NSFontDescriptorSystemDesignSerif(),
    };
    let base = NSFont::monospacedDigitSystemFontOfSize_weight(size, weight);
    let Some(descriptor) = base.fontDescriptor().fontDescriptorWithDesign(design) else { return base };
    // Cifras tabulares.
    let descriptor = platform::text::tabular_digits(&descriptor);
    NSFont::fontWithDescriptor_size(&descriptor, size).unwrap_or(base)
}

/// Texto de la cuenta atrás con su caja de fondo opcional (esquinas redondeadas).
pub(super) fn countdown_card(text: &str, style: &CountdownStyle) -> Option<Card> {
    let block = text_block(text, &countdown_font(style), style.rgb)?;
    if !style.background {
        return Some(Card::text(block));
    }
    let pad = style.bg_padding.clamp(0.0, 1000.0).round() as f64;
    let extent = block.extent;
    let (w, h) = (extent.size.width.ceil() + pad * 2.0, extent.size.height.ceil() + pad * 2.0);
    let radius = (style.bg_radius.max(0.0) as f64).min(w.min(h) / 2.0);
    let background = Fill::whole((w, h), style.bg_rgb, style.bg_opacity.clamp(0.0, 1.0) as f64, radius);
    let origin = CGPoint::new(pad - extent.origin.x, pad - extent.origin.y);
    Some(Card { size: (w, h), fills: vec![background], images: Vec::new(), texts: vec![(block, origin)], shadow: 0.0 })
}

/// Tamaño de la caja de una cuenta atrás: el de su texto más ancho (duración
/// completa o texto final), en píxeles de lienzo.
pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    appkit_text(|| {
        countdown
            .layout_texts()
            .iter()
            .filter_map(|text| countdown_card(text, &countdown.style))
            .map(|card| card.pixel_size())
            .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
    })
}
