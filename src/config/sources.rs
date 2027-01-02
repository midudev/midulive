//! Escenas, fuentes y geometría de cada lienzo.

use super::*;
use crate::i18n::tr;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SourceKind {
    Display {
        display_id: u32,
        show_cursor: bool,
        /// UUID de la pantalla. El id cambia si se apaga y vuelve (un monitor que
        /// se suspende, otro cable): con el UUID se vuelve a encontrar.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uuid: Option<String>,
    },
    Window { window_id: u32, title: String },
    Camera { device_id: String },
    Image { path: String },
    /// Archivo de vídeo; su audio entra en la mezcla salvo que esté silenciado.
    Video {
        path: String,
        #[serde(default = "yes")]
        looping: bool,
        #[serde(default)]
        muted: bool,
    },
    Color { rgb: u32 },
    Text { text: String, size: f32, rgb: u32 },
    /// «Texto en movimiento», de un lado a otro de su caja.
    Ticker(Ticker),
    Countdown(Countdown),
    /// «Chat individual»: el mensaje elegido en el panel de chat para mostrarlo en el directo.
    Chat(ChatOverlayStyle),
    /// «Chat»: los últimos mensajes de las plataformas elegidas.
    ChatFeed(ChatFeed),
    /// Página web (overlays, alertas). Sólo se carga mientras se ve.
    Browser(BrowserSource),
    /// Suscripciones y regalos de Twitch: sólo salen en la emisión de Twitch.
    TwitchAlerts(TwitchAlertStyle),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSource {
    /// URL http(s) o ruta de un archivo HTML local.
    pub url: String,
    /// Tamaño de la página en píxeles CSS.
    pub width: u32,
    pub height: u32,
    /// Fotogramas por segundo a los que se captura la página.
    pub fps: u32,
    /// Espacia las instantáneas de páginas estáticas (opcional por la latencia).
    pub adaptive_fps: bool,
    /// CSS que se inyecta en la página (fondo transparente por defecto).
    pub css: String,
}

pub const BROWSER_DEFAULT_CSS: &str = "body { background-color: rgba(0, 0, 0, 0); margin: 0 auto; overflow: hidden; }";
pub const BROWSER_FPS: [u32; 5] = [10, 15, 24, 30, 60];

impl Default for BrowserSource {
    fn default() -> Self {
        Self { url: String::new(), width: 1920, height: 1080, fps: 30, adaptive_fps: false, css: BROWSER_DEFAULT_CSS.into() }
    }
}

impl BrowserSource {
    /// URL lista para cargar: añade `https://` si falta y acepta rutas locales.
    pub fn resolved_url(&self) -> Option<String> {
        let url = self.url.trim();
        if url.is_empty() {
            return None;
        }
        if url.starts_with('/') || url.starts_with('~') {
            let path = if let Some(rest) = url.strip_prefix("~/") {
                dirs::home_dir()?.join(rest).to_string_lossy().to_string()
            } else {
                url.to_string()
            };
            return Some(format!("file://{path}"));
        }
        if url.contains("://") || url.starts_with("about:") || url.starts_with("data:") {
            return Some(url.to_string());
        }
        Some(format!("https://{url}"))
    }
}

/// Forma de la máscara de una fuente.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mask {
    #[default]
    None,
    Rounded,
    Circle,
}

impl Mask {
    pub const ALL: [Mask; 3] = [Mask::None, Mask::Rounded, Mask::Circle];

    pub fn label(self) -> &'static str {
        match self {
            Mask::None => tr("Rectangular", "Rectangle"),
            Mask::Rounded => tr("Esquinas redondeadas", "Rounded corners"),
            Mask::Circle => tr("Círculo", "Circle"),
        }
    }
}

/// Efectos de las fuentes con imagen: quitar el fondo (cámara), máscara,
/// borde y sombra. Se aplican en la GPU al componer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// Recorta a la persona con Vision (sin croma).
    pub remove_background: bool,
    /// Recorte más ligero: la mitad de CPU a cambio de bordes algo peores.
    pub fast_cutout: bool,
    pub mask: Mask,
    /// Radio de las esquinas redondeadas, en píxeles de lienzo.
    pub radius: f32,
    /// Grosor del borde en píxeles de lienzo (0 = sin borde).
    pub border_width: f32,
    pub border_rgb: u32,
    pub shadow: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            remove_background: false,
            // Sin Neural Engine (Mac Intel) el recorte normal lo hace la GPU y pesa mucho más.
            fast_cutout: cfg!(target_arch = "x86_64"),
            mask: Mask::None,
            radius: 32.0,
            border_width: 0.0,
            border_rgb: 0xFFFFFF,
            shadow: false,
        }
    }
}

impl Effects {
    pub fn is_default(&self) -> bool {
        *self == Effects::default()
    }

}

/// Posición, tamaño, recorte y visibilidad de una fuente en un lienzo.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub crop: Crop,
    #[serde(default = "yes")]
    pub visible: bool,
}

impl Layout {
    /// Lleva una caja del lienzo `from` al lienzo `to` encajando el primero
    /// entero en el segundo (centrado, sin deformar).
    pub fn mapped(&self, from: (u32, u32), to: (u32, u32)) -> Layout {
        let (fw, fh) = (from.0.max(1) as f32, from.1.max(1) as f32);
        let ((ox, oy, _, _), scale) = contain((0.0, 0.0, to.0 as f32, to.1 as f32), (fw, fh));
        Layout {
            x: (ox + self.x * scale).round(),
            y: (oy + self.y * scale).round(),
            w: (self.w * scale).round().max(1.0),
            h: (self.h * scale).round().max(1.0),
            ..*self
        }
    }
}

/// Cambio de tamaño de un lienzo: lo que hay en él mantiene su sitio y su
/// proporción, sin deformarse. Las medidas de las fuentes van en píxeles de
/// lienzo, así que sin esto se saldrían de uno menor y no llenarían uno mayor.
#[derive(Clone, Copy, Debug)]
pub struct CanvasResize {
    canvas: Canvas,
    to: (f32, f32),
    offset: (f32, f32),
    scale: f32,
}

impl CanvasResize {
    /// Con otra forma, el lienzo anterior cabe entero en el nuevo. Si lo que hay
    /// en él (`layouts`) sólo ocupa la franja con la forma del nuevo, la llena:
    /// así, ir a vertical y volver deja cada fuente como estaba.
    pub fn new(canvas: Canvas, from: (u32, u32), to: (u32, u32), mut layouts: impl Iterator<Item = Layout>) -> Self {
        let size = |(w, h): (u32, u32)| (w.max(1) as f32, h.max(1) as f32);
        let (from, to) = (size(from), size(to));
        let whole = (0.0, 0.0, from.0, from.1);
        let (band, _) = contain(whole, to);
        let inside = |start: f32, side: f32, at: f32, room: f32| {
            at < 1.0 || (start >= at - 1.0 && start + side <= at + room + 1.0)
        };
        let fits = layouts.all(|l| inside(l.x, l.w, band.0, band.2) && inside(l.y, l.h, band.1, band.3));
        let used = if fits { band } else { whole };
        let ((x, y, _, _), scale) = contain((0.0, 0.0, to.0, to.1), (used.2, used.3));
        Self { canvas, to, offset: (x - used.0 * scale, y - used.1 * scale), scale }
    }

    fn layout(&self, layout: Layout) -> Layout {
        // Un borde que tocaba el del lienzo lo sigue tocando a pesar del redondeo.
        let near = self.scale.max(1.0) * 1.01;
        let side = |start: f32, side: f32, offset: f32, room: f32| {
            let edge = |at: f32| {
                let at = offset + at * self.scale;
                [0.0, room].into_iter().find(|edge| (at - edge).abs() <= near).unwrap_or(at.round())
            };
            let first = edge(start);
            (first, (edge(start + side) - first).max(1.0))
        };
        let (x, w) = side(layout.x, layout.w, self.offset.0, self.to.0);
        let (y, h) = side(layout.y, layout.h, self.offset.1, self.to.1);
        Layout { x, y, w, h, ..layout }
    }

    /// Devuelve si la fuente está en ese lienzo.
    pub fn apply(&self, source: &mut Source) -> bool {
        if self.canvas == Canvas::Vertical {
            // Los tamaños de letra y los bordes son comunes a los dos: manda el principal.
            return source.vertical.as_mut().map(|layout| *layout = self.layout(*layout)).is_some();
        }
        source.set_layout(Canvas::Main, self.layout(source.layout(Canvas::Main)));
        let scale = |values: &mut [&mut f32]| values.iter_mut().for_each(|value| **value *= self.scale);
        if !source.effects.is_default() {
            scale(&mut [&mut source.effects.radius, &mut source.effects.border_width]);
        }
        match &mut source.kind {
            SourceKind::Text { size, .. } => scale(&mut [size]),
            SourceKind::Ticker(ticker) => {
                scale(&mut [&mut ticker.size]);
                // La que avanza píxeles enteros lo sigue haciendo (ver `Ticker::default`).
                let step = if ticker.speed % 60.0 == 0.0 { 60.0 } else { 1.0 };
                let (slowest, fastest) = (Ticker::SPEEDS.start(), Ticker::SPEEDS.end());
                let speed = (ticker.speed * self.scale / step).round().max(1.0) * step;
                ticker.speed = speed.clamp(*slowest, *fastest);
            }
            SourceKind::Countdown(countdown) => {
                let style = &mut countdown.style;
                scale(&mut [&mut style.size, &mut style.bg_radius, &mut style.bg_padding]);
            }
            SourceKind::Chat(style) => scale(&mut [&mut style.size]),
            SourceKind::ChatFeed(feed) => scale(&mut [&mut feed.size, &mut feed.bg_radius, &mut feed.gap]),
            SourceKind::TwitchAlerts(style) => scale(&mut [&mut style.size]),
            _ => {}
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatOverlayStyle {
    /// Tamaño de letra del mensaje en píxeles de lienzo (el nombre va algo menor).
    pub size: f32,
}

impl ChatOverlayStyle {
    pub(super) const SIZE: f32 = 40.0;
}

impl Default for ChatOverlayStyle {
    fn default() -> Self {
        Self { size: ChatOverlayStyle::SIZE }
    }
}

/// Qué chats muestra una fuente «Chat».
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatPlatforms {
    #[default]
    Both,
    Twitch,
    YouTube,
}

impl ChatPlatforms {
    pub const ALL: [ChatPlatforms; 3] = [ChatPlatforms::Both, ChatPlatforms::Twitch, ChatPlatforms::YouTube];

    pub fn label(self) -> &'static str {
        match self {
            ChatPlatforms::Both => tr("Ambos", "Both"),
            ChatPlatforms::Twitch => "Twitch",
            ChatPlatforms::YouTube => "YouTube",
        }
    }

    pub fn includes(self, platform: Platform) -> bool {
        match self {
            ChatPlatforms::Both => true,
            ChatPlatforms::Twitch => platform == Platform::Twitch,
            ChatPlatforms::YouTube => platform == Platform::YouTube,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatBackground {
    None,
    /// Una caja por mensaje.
    #[default]
    Bubbles,
    /// Una sola caja del tamaño de la fuente.
    Panel,
}

impl ChatBackground {
    pub const ALL: [ChatBackground; 3] = [ChatBackground::Bubbles, ChatBackground::Panel, ChatBackground::None];

    pub fn label(self) -> &'static str {
        match self {
            ChatBackground::None => tr("Sin fondo", "No background"),
            ChatBackground::Bubbles => tr("Burbujas", "Bubbles"),
            ChatBackground::Panel => "Panel",
        }
    }
}

/// Fuente «Chat». Las medidas van en píxeles de lienzo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatFeed {
    pub platforms: ChatPlatforms,
    /// Tamaño de letra.
    pub size: f32,
    pub font: CountdownFont,
    pub rgb: u32,
    /// Color de los nombres; sin él, el de cada autor.
    pub name_rgb: Option<u32>,
    /// Logo de la plataforma delante de cada mensaje.
    pub logos: bool,
    /// Sombra del texto, para que se lea sin fondo.
    pub shadow: bool,
    pub background: ChatBackground,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    pub bg_radius: f32,
    /// Separación entre mensajes.
    pub gap: f32,
}

impl Default for ChatFeed {
    fn default() -> Self {
        Self {
            platforms: ChatPlatforms::default(),
            size: 28.0,
            font: CountdownFont::default(),
            rgb: 0xFFFFFF,
            name_rgb: None,
            logos: true,
            shadow: false,
            background: ChatBackground::default(),
            bg_rgb: 0x101116,
            bg_opacity: 0.8,
            bg_radius: 14.0,
            gap: 8.0,
        }
    }
}

/// Lo que cambia un estilo respecto al de por defecto.
pub type ChatPreset = fn(ChatFeed) -> ChatFeed;

impl ChatFeed {
    /// Estilos listos para usar, con su nombre.
    pub const PRESETS: [(&'static str, ChatPreset); 4] = [
        ("Burbujas", |base| base),
        ("Panel", |base| ChatFeed { background: ChatBackground::Panel, bg_opacity: 0.65, bg_radius: 20.0, gap: 10.0, ..base }),
        ("Transparente", |base| ChatFeed { background: ChatBackground::None, shadow: true, gap: 4.0, ..base }),
        ("Claro", |base| ChatFeed {
            rgb: 0x1B1C22,
            name_rgb: Some(0x6D28D9),
            bg_rgb: 0xFFFFFF,
            bg_opacity: 0.94,
            bg_radius: 18.0,
            ..base
        }),
    ];

    /// La fuente con un estilo de `PRESETS`. Conserva las plataformas, el tamaño
    /// de letra y los logos.
    pub fn with_preset(&self, preset: ChatPreset) -> ChatFeed {
        preset(ChatFeed { platforms: self.platforms, size: self.size, logos: self.logos, ..ChatFeed::default() })
    }
}

/// Fuente «Texto en movimiento»: una línea que recorre su caja sin parar. Las
/// medidas van en píxeles de lienzo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ticker {
    pub text: String,
    /// Tamaño de letra.
    pub size: f32,
    pub rgb: u32,
    /// Píxeles por segundo.
    pub speed: f32,
    /// Hacia la derecha (los idiomas que se leen en ese sentido); si no, hacia la izquierda.
    pub rightward: bool,
}

impl Default for Ticker {
    fn default() -> Self {
        // A 120 px/s avanza píxeles enteros a 30 y a 60 fps: el texto se ve nítido.
        Self { text: String::new(), size: 48.0, rgb: 0xFFFFFF, speed: 120.0, rightward: false }
    }
}

impl Ticker {
    pub const SPEEDS: std::ops::RangeInclusive<f32> = 5.0..=4000.0;

    /// Sin texto no hay nada que mover.
    pub fn is_moving(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

/// Mensaje para las fuentes «Chat». Es estado de la sesión: no se guarda.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub platform: Platform,
    pub content: std::sync::Arc<ChatHighlight>,
}

/// Mensaje del chat que se está mostrando en el directo. Es estado de la
/// sesión: no se guarda ni entra en deshacer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatHighlight {
    /// Identifica el mensaje: si sólo cambia lo demás (llega el avatar), no
    /// vuelve a animarse.
    pub key: u64,
    pub name: String,
    pub color: u32,
    /// Super Chat: su color de fondo; todo el texto va entonces en `color`.
    pub background: Option<u32>,
    pub text: String,
    /// Foto del autor (los bytes del archivo).
    pub avatar: Option<std::sync::Arc<[u8]>>,
    /// Emojis con imagen: qué parte de `text` sustituyen (en bytes) y su archivo.
    pub emotes: Vec<(std::ops::Range<usize>, std::sync::Arc<Vec<u8>>)>,
}

/// De qué avisa una alerta de Twitch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TwitchAlertEvent {
    #[default]
    Subscription,
    /// Renueva su suscripción.
    Resubscription,
    /// Regala una o varias suscripciones.
    Gift,
}

/// Fuente «Alertas de Twitch»: las suscripciones y los regalos, sólo en la
/// emisión de Twitch. Las medidas van en píxeles de lienzo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwitchAlertStyle {
    /// Tamaño de letra del nombre (el resto va en proporción).
    pub size: f32,
    pub font: CountdownFont,
    pub rgb: u32,
    pub bg_rgb: u32,
    pub bg_opacity: f32,
    /// Lo que se queda cada alerta a la vista.
    pub duration_secs: u32,
    /// El mensaje que escribe quien se suscribe.
    pub message: bool,
    pub subscriptions: bool,
    pub resubscriptions: bool,
    pub gifts: bool,
}

impl Default for TwitchAlertStyle {
    fn default() -> Self {
        Self {
            size: 40.0,
            font: CountdownFont::default(),
            rgb: 0xFFFFFF,
            bg_rgb: 0x9146FF,
            bg_opacity: 1.0,
            duration_secs: 8,
            message: true,
            subscriptions: true,
            resubscriptions: true,
            gifts: true,
        }
    }
}

impl TwitchAlertStyle {
    pub const DURATION_SECS: std::ops::RangeInclusive<u32> = 2..=60;

    pub fn shows(&self, event: TwitchAlertEvent) -> bool {
        match event {
            TwitchAlertEvent::Subscription => self.subscriptions,
            TwitchAlertEvent::Resubscription => self.resubscriptions,
            TwitchAlertEvent::Gift => self.gifts,
        }
    }
}

/// Alerta de Twitch que se está mostrando. Es estado de la sesión: no se guarda.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TwitchAlert {
    /// Identifica la alerta: si sólo cambia lo demás (llega el avatar), no
    /// vuelve a animarse.
    pub key: u64,
    pub event: TwitchAlertEvent,
    pub name: String,
    /// El del autor en el chat: su círculo, si no hay foto.
    pub color: u32,
    /// «Suscripción de nivel 1 · 5 meses», «Regala 5 suscripciones»…
    pub title: String,
    /// Lo que ha escrito (puede estar vacío).
    pub text: String,
    pub avatar: Option<std::sync::Arc<[u8]>>,
    /// Emojis con imagen: qué parte de `text` sustituyen (en bytes) y su archivo.
    pub emotes: Vec<(std::ops::Range<usize>, std::sync::Arc<Vec<u8>>)>,
    /// Prueba desde el editor de la fuente: se ve en el preview, pero no se emite.
    pub test: bool,
}

impl SourceKind {
    /// Sólo sale en la emisión de Twitch (y en el preview, marcada).
    pub fn twitch_only(&self) -> bool {
        matches!(self, SourceKind::TwitchAlerts(_))
    }

    /// Las fuentes con contenido propio admiten recorte. El color sólido no tiene
    /// imagen, la cuenta atrás cambia de tamaño según el texto que muestra y el
    /// texto en movimiento ya se recorta a su caja.
    pub fn supports_crop(&self) -> bool {
        !matches!(
            self,
            SourceKind::Color { .. }
                | SourceKind::Ticker(_)
                | SourceKind::Countdown(_)
                | SourceKind::Chat(_)
                | SourceKind::ChatFeed(_)
                | SourceKind::TwitchAlerts(_)
        )
    }

    /// Fuentes con imagen propia: admiten máscara, borde y sombra.
    pub fn supports_effects(&self) -> bool {
        matches!(
            self,
            SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Image { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_)
        )
    }

    /// Quitar el fondo sólo tiene sentido con una persona delante de la cámara.
    pub fn supports_background_removal(&self) -> bool {
        matches!(self, SourceKind::Camera { .. } | SourceKind::Video { .. })
    }

    pub fn type_label(&self) -> &'static str {
        match self {
            SourceKind::Display { .. } => tr("Pantalla", "Screen"),
            SourceKind::Window { .. } => tr("Ventana", "Window"),
            SourceKind::Camera { .. } => tr("Cámara", "Camera"),
            SourceKind::Image { .. } => tr("Imagen", "Image"),
            SourceKind::Video { .. } => tr("Vídeo", "Video"),
            SourceKind::Color { .. } => "Color",
            SourceKind::Text { .. } => tr("Texto", "Text"),
            SourceKind::Ticker(_) => tr("Texto en movimiento", "Scrolling text"),
            SourceKind::Countdown(_) => tr("Cuenta atrás", "Countdown"),
            SourceKind::Chat(_) => tr("Chat individual", "Chat message"),
            SourceKind::ChatFeed(_) => "Chat",
            SourceKind::Browser(_) => tr("Navegador", "Browser"),
            SourceKind::TwitchAlerts(_) => tr("Alertas de Twitch", "Twitch alerts"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub id: u64,
    pub name: String,
    pub kind: SourceKind,
    pub visible: bool,
    pub locked: bool,
    /// Rectángulo en coordenadas del lienzo principal (origen arriba-izquierda).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default = "one")]
    pub opacity: f32,
    #[serde(default)]
    pub crop: Crop,
    /// Disposición en el lienzo vertical (`None` hasta que se activa).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertical: Option<Layout>,
    #[serde(default, skip_serializing_if = "Effects::is_default")]
    pub effects: Effects,
}

fn one() -> f32 {
    1.0
}

/// Caja por defecto del mensaje del chat en un lienzo de `cw`×`ch`. En
/// horizontal, la mitad del ancho abajo a la izquierda (el mensaje crece hacia
/// arriba desde el borde inferior); en vertical, centrada (y el compositor
/// centra en ella la tarjeta).
pub(super) fn chat_rect(cw: f32, ch: f32) -> Rect {
    if ch > cw {
        let (w, h) = ((cw * 0.9).round(), (ch * 0.4).round());
        (((cw - w) / 2.0).round(), ((ch - h) / 2.0).round(), w, h)
    } else {
        let (w, h) = ((cw * 0.5).round(), (ch * 0.42).round());
        ((cw * 0.03).round(), (ch - h - ch * 0.06).round(), w, h)
    }
}

/// Caja por defecto de la fuente «Chat»: en horizontal, una columna arriba a la
/// derecha (encima de donde se pone la cámara); en vertical, sobre la zona que
/// tapan los botones de cada plataforma.
fn chat_feed_rect(cw: f32, ch: f32) -> Rect {
    if ch > cw {
        ((cw * 0.05).round(), (ch * 0.5).round(), (cw * 0.72).round(), (ch * 0.28).round())
    } else {
        let w = (cw * 0.28).round();
        (cw - w - 32.0, 32.0, w, (ch * 0.6).round())
    }
}

/// Caja por defecto del texto en movimiento: una banda de lado a lado, abajo.
fn ticker_rect(size: f32, cw: f32, ch: f32) -> Rect {
    let h = (size * 1.5).round();
    (0.0, (ch - h - ch * 0.04).round(), cw, h)
}

/// Caja por defecto de la fuente «Alertas de Twitch»: arriba, centrada.
fn twitch_alerts_rect(cw: f32, ch: f32) -> Rect {
    let (w, h) = if ch > cw { ((cw * 0.9).round(), (ch * 0.2).round()) } else { ((cw * 0.42).round(), (ch * 0.3).round()) };
    (((cw - w) / 2.0).round(), (ch * 0.06).round(), w, h)
}

fn yes() -> bool {
    true
}

/// Rectángulo (x, y, ancho, alto) en coordenadas de lienzo.
pub type Rect = (f32, f32, f32, f32);

/// Píxeles que siempre quedan visibles por eje, por mucho que se recorte.
pub const MIN_VISIBLE: f32 = 8.0;

/// Recorte en píxeles de la imagen original de la fuente (antes de escalarla).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// "Contain": rectángulo y escala (lienzo / original) con que `content` cabe
/// centrado dentro de `rect` sin deformarse.
pub fn contain(rect: Rect, content: (f32, f32)) -> (Rect, f32) {
    let (x, y, w, h) = rect;
    let scale = (w / content.0.max(1.0)).min(h / content.1.max(1.0));
    let (cw, ch) = (content.0 * scale, content.1 * scale);
    ((x + (w - cw) / 2.0, y + (h - ch) / 2.0, cw, ch), scale)
}

/// Color 0xRRGGBB de "#RRGGBB", "RRGGBB" o "#RGB" (el `#` es opcional).
pub fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    // `from_str_radix` admite un signo delante: sólo dígitos hexadecimales.
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(value),
        3 => {
            let (r, g, b) = ((value >> 8) & 0xF, (value >> 4) & 0xF, value & 0xF);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

impl Crop {
    pub fn is_empty(&self) -> bool {
        *self == Crop::default()
    }

    /// Recorte válido para una imagen de tamaño `native`: valores enteros, no
    /// negativos y dejando al menos `MIN_VISIBLE` píxeles por eje.
    pub fn clamped(self, native: (f32, f32)) -> Self {
        let axis = |a: f32, b: f32, size: f32| {
            let room = (size - MIN_VISIBLE.min(size)).max(0.0);
            let a = a.round().clamp(0.0, room);
            (a, b.round().clamp(0.0, room - a))
        };
        let (left, right) = axis(self.left, self.right, native.0);
        let (top, bottom) = axis(self.top, self.bottom, native.1);
        Self { left, top, right, bottom }
    }

    /// Tamaño de la parte visible de una imagen de tamaño `native`.
    pub fn visible(&self, native: (f32, f32)) -> (f32, f32) {
        let c = self.clamped(native);
        (native.0 - c.left - c.right, native.1 - c.top - c.bottom)
    }

    /// Región visible normalizada (u0, v0, u1, v1) para muestrear la textura.
    pub fn uv(&self, native: (f32, f32)) -> [f32; 4] {
        let c = self.clamped(native);
        let (w, h) = (native.0.max(1.0), native.1.max(1.0));
        [c.left / w, c.top / h, 1.0 - c.right / w, 1.0 - c.bottom / h]
    }

    /// Caja que corresponde a pasar de este recorte a `to` sin cambiar la escala
    /// ni la posición en el lienzo de lo que ya se veía.
    pub fn recrop_rect(&self, to: Crop, rect: Rect, native: (f32, f32)) -> Rect {
        let from = self.clamped(native);
        let to = to.clamped(native);
        let ((x, y, _, _), scale) = contain(rect, from.visible(native));
        let (vw, vh) = to.visible(native);
        (
            (x + (to.left - from.left) * scale).round(),
            (y + (to.top - from.top) * scale).round(),
            (vw * scale).round().max(1.0),
            (vh * scale).round().max(1.0),
        )
    }
}

impl Source {
    /// Disposición en `canvas`. Sin disposición vertical propia se usa la principal.
    pub fn layout(&self, canvas: Canvas) -> Layout {
        let main = Layout { x: self.x, y: self.y, w: self.w, h: self.h, crop: self.crop, visible: self.visible };
        match canvas {
            Canvas::Main => main,
            Canvas::Vertical => self.vertical.unwrap_or(main),
        }
    }

    pub fn set_layout(&mut self, canvas: Canvas, layout: Layout) {
        match canvas {
            Canvas::Main => {
                (self.x, self.y, self.w, self.h) = (layout.x, layout.y, layout.w, layout.h);
                self.crop = layout.crop;
                self.visible = layout.visible;
            }
            Canvas::Vertical => self.vertical = Some(layout),
        }
    }

    pub fn set_geometry(&mut self, canvas: Canvas, rect: Rect, crop: Crop) -> bool {
        let mut layout = self.layout(canvas);
        if (layout.x, layout.y, layout.w, layout.h) == rect && layout.crop == crop {
            return false;
        }
        (layout.x, layout.y, layout.w, layout.h) = rect;
        layout.crop = crop;
        self.set_layout(canvas, layout);
        true
    }

    /// Copia de la fuente tal como está en `canvas`: los campos de posición,
    /// recorte y visibilidad pasan a ser los de ese lienzo.
    pub fn view(&self, canvas: Canvas) -> Source {
        let mut view = self.clone();
        if canvas != Canvas::Main {
            view.set_layout(Canvas::Main, self.layout(canvas));
        }
        view
    }

    /// Guarda una vista editada (ver [`Source::view`]) en la fuente.
    pub fn apply_view(&mut self, canvas: Canvas, view: Source) {
        match canvas {
            Canvas::Main => *self = view,
            Canvas::Vertical => {
                let main = self.layout(Canvas::Main);
                let layout = view.layout(Canvas::Main);
                *self = view;
                self.set_layout(Canvas::Main, main);
                self.vertical = Some(layout);
            }
        }
    }

    pub fn rect(&self) -> Rect {
        (self.x, self.y, self.w, self.h)
    }

    pub fn set_rect(&mut self, rect: Rect) {
        (self.x, self.y, self.w, self.h) = rect;
    }

    /// Aplica un recorte manteniendo en su sitio y a su escala lo que ya se veía.
    /// Pone al día la pantalla de una captura con las conectadas (`(id, uuid)`):
    /// con UUID, el id que tiene ahora; sin él, el UUID de la que tiene su id.
    /// Devuelve si ha cambiado algo.
    pub fn sync_display(&mut self, displays: &[(u32, String)]) -> bool {
        let SourceKind::Display { display_id, uuid, .. } = &mut self.kind else { return false };
        match uuid {
            Some(known) => match displays.iter().find(|(_, u)| u.eq_ignore_ascii_case(known)) {
                Some((id, _)) if id != display_id => {
                    *display_id = *id;
                    true
                }
                _ => false,
            },
            None => match displays.iter().find(|(id, u)| id == display_id && !u.is_empty()) {
                Some((_, u)) => {
                    *uuid = Some(u.clone());
                    true
                }
                None => false,
            },
        }
    }

    /// Sin tamaño original conocido sólo se guarda el recorte.
    pub fn set_crop(&mut self, crop: Crop, native: Option<(f32, f32)>) {
        match native {
            Some(native) => {
                let rect = self.crop.recrop_rect(crop, self.rect(), native);
                self.set_rect(rect);
                self.crop = crop.clamped(native);
            }
            None => {
                self.crop = Crop {
                    left: crop.left.round().max(0.0),
                    top: crop.top.round().max(0.0),
                    right: crop.right.round().max(0.0),
                    bottom: crop.bottom.round().max(0.0),
                };
            }
        }
    }

    pub fn new(name: impl Into<String>, kind: SourceKind, canvas: (u32, u32)) -> Self {
        let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
        let (x, y, w, h) = match &kind {
            SourceKind::Camera { .. } => {
                let w = (cw * 0.28).round();
                let h = (w * 9.0 / 16.0).round();
                (cw - w - 32.0, ch - h - 32.0, w, h)
            }
            SourceKind::Text { size, text, .. } => {
                (48.0, 48.0, (text.chars().count() as f32 * size * 0.6).max(64.0), size * 1.3)
            }
            SourceKind::Countdown(countdown) => {
                // Estimación; la UI la sustituye por la medida real del texto.
                let style = &countdown.style;
                let pad = if style.background { style.bg_padding.max(0.0) * 2.0 } else { 0.0 };
                let chars = countdown.layout_texts().iter().map(|t| t.chars().count()).max().unwrap_or(5);
                let (w, h) = ((chars as f32 * style.size * 0.62).max(64.0) + pad, style.size * 1.25 + pad);
                (((cw - w) / 2.0).round(), ((ch - h) / 2.0).round(), w.round(), h.round())
            }
            SourceKind::Ticker(ticker) => ticker_rect(ticker.size, cw, ch),
            SourceKind::Chat(_) => chat_rect(cw, ch),
            SourceKind::ChatFeed(_) => chat_feed_rect(cw, ch),
            SourceKind::TwitchAlerts(_) => twitch_alerts_rect(cw, ch),
            _ => (0.0, 0.0, cw, ch),
        };
        Self {
            id: new_id(),
            name: name.into(),
            kind,
            visible: true,
            locked: false,
            x,
            y,
            w,
            h,
            opacity: 1.0,
            crop: Crop::default(),
            vertical: None,
            effects: Effects::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    /// Orden de pintado: el primero queda al fondo.
    pub sources: Vec<Source>,
}

impl Scene {
    pub fn new(name: impl Into<String>) -> Self {
        Self { id: new_id(), name: name.into(), sources: Vec::new() }
    }

    /// Pone la fuente `id` en el sitio de `onto`: delante de ella si venía de
    /// detrás y detrás si venía de delante. Devuelve si se ha movido.
    pub fn move_source(&mut self, id: u64, onto: u64) -> bool {
        let find = |id| self.sources.iter().position(|s| s.id == id);
        let (Some(from), Some(to)) = (find(id), find(onto)) else { return false };
        if from == to {
            return false;
        }
        let source = self.sources.remove(from);
        self.sources.insert(to, source);
        true
    }

    /// La escena tal como se ve en `canvas` (ver [`Source::view`]).
    pub fn for_canvas(&self, canvas: Canvas) -> Scene {
        match canvas {
            Canvas::Main => self.clone(),
            Canvas::Vertical => Scene {
                id: self.id,
                name: self.name.clone(),
                sources: self.sources.iter().map(|s| s.view(canvas)).collect(),
            },
        }
    }
}
