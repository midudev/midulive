//! Composición de la escena en GPU con Metal, directamente sobre IOSurfaces.
//!
//! Cada capa es un quad; el mismo shader escribe en los planos Y y CbCr del
//! buffer de destino, así que no hay texturas intermedias ni copias por CPU:
//! - salida de programa: NV12 rango vídeo BT.709 a resolución de lienzo → codificador
//! - preview: NV12 rango completo BT.601 a resolución de pantalla → `gpui::surface`
//!
//! CoreImage sólo se usa para rasterizar texto e imágenes una vez (al cambiar).

mod cards;
mod metal;
mod chat_feed;
mod ticker;
mod twitch_alerts;
mod upcoming;

use cards::*;
pub use cards::countdown_size;
use metal::{PreparedLayer, Reduction};
pub(super) use metal::direct_preview;
pub use upcoming::Relay;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

// Sólo para --selftest --measure-metal. Tiempo de ejecución de los comandos
// del compositor (sumado entre lienzos), sin la espera del hilo de CPU.
pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
use crate::config::{
    ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, CountdownFont, CountdownStyle, CountdownWeight, Mask, Scene, Source,
    SourceKind, TwitchAlert, contain,
};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSAttributedStringNSExtendedStringDrawing, NSFont, NSGraphicsContext, NSStringDrawingOptions,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGColor, CGContext, CGImage, CGInterpolationQuality};
use objc2_core_image::CIImage;
use objc2_core_video::{
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidthOfPlane, kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSAttributedString, NSString, ns_string};
use platform::ci::ImageExt;
use platform::consts::{
    NSFontDescriptorSystemDesignRounded, NSFontDescriptorSystemDesignSerif, NSFontWeightBlack, NSFontWeightBold,
    NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
};
use platform::metal::RenderEncoderExt;
use platform::text::{Line, LineFont};
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCommandBufferStatus, MTLCompileOptions, MTLDevice, MTLLibrary, MTLLoadAction, MTLPixelFormat,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineColorAttachmentDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResource, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerState, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
    MTLViewport,
};
use dispatch2::{DispatchQueue, DispatchRetained};
use std::collections::HashMap;

#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    rect: [f32; 4],
    color: [f32; 4],
    decode: [f32; 4],
    region: [f32; 4],
    modes: [i32; 4],
    shape: [f32; 4],
    quad: [f32; 4],
    border: [f32; 4],
    fx: [i32; 4],
}

impl Uniforms {
    fn set_nv12(&mut self, bt601: bool, video_range: bool, p3: bool) {
        self.modes[0] = 2;
        self.modes[1] = i32::from(!bt601) | (i32::from(p3) << 1);
        if video_range {
            self.decode[0] = 16.0 / 255.0;
            self.decode[1] = 255.0 / 219.0;
            self.decode[2] = 255.0 / 224.0;
        }
    }

    /// ¿Es un vídeo opaco que cubre todo el destino? NV12 no lleva alfa: sin forma,
    /// máscara ni sombra, sustituye cada píxel. Un BGRA puede ser transparente.
    fn hides_what_is_below(&self) -> bool {
        let [x0, y0, x1, y1] = self.rect;
        self.modes[0] == 2 && self.decode[3] >= 1.0 && self.fx[..3] == [0; 3]
            && x0 <= -1.0 && y0 >= 1.0 && x1 >= 1.0 && y1 <= -1.0
    }
}

#[derive(Clone)]
enum LayerContent {
    Color(u32),
    Frame(LayerFrame),
    /// Planos recién renderizados en el mismo comando Metal.
    Rendered([Texture; 2], Format),
}

#[derive(Clone)]
enum LayerFrame {
    Live(PixelBuffer, Option<u64>),
    Raster(std::rc::Rc<Raster>),
}

impl LayerFrame {
    fn buffer(&self) -> &PixelBuffer {
        match self {
            Self::Live(frame, _) => frame,
            Self::Raster(image) => &image.buffer,
        }
    }
}

/// Una textura Metal por imagen visible, compartida entre los dos lienzos.
/// Vive exactamente lo que la imagen rasterizada, nunca retiene una captura.
struct Raster {
    buffer: PixelBuffer,
    texture: std::cell::OnceCell<Texture>,
}

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub stamp: u64,
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

/// Forma a la que se recorta una capa (px de lienzo).
#[derive(Clone, Copy)]
struct Shape {
    w: f32,
    h: f32,
    radius: f32,
    border: f32,
    border_rgb: u32,
}

#[derive(Clone, Default)]
struct LayerFx {
    /// Máscara de la persona (quitar el fondo).
    person: Option<PixelBuffer>,
    /// Recorta a esta forma (y dibuja su borde).
    shape: Option<Shape>,
    /// Capa de sombra: desenfoque (px de lienzo) y opacidad. Usa `shape` (o la
    /// silueta de `person`) como forma.
    shadow: Option<(f32, f32)>,
    /// Coordenadas verticales locales (0..1) del borde transparente y el opaco.
    fade: Option<(f32, f32)>,
}

/// Una capa ya resuelta: contenido + rectángulo de destino en coordenadas de lienzo.
#[derive(Clone)]
pub struct Layer {
    content: LayerContent,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    opacity: f32,
    /// Parte del contenido que se dibuja (u0, v0, u1, v1).
    region: [f32; 4],
    fx: LayerFx,
}

const FULL_REGION: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

impl Layer {
    /// `content` entero en un rectángulo del lienzo, sin efectos.
    fn at(content: LayerContent, x: f32, y: f32, w: f32, h: f32, opacity: f32) -> Self {
        Self { content, x, y, w, h, opacity, region: FULL_REGION, fx: LayerFx::default() }
    }
}

/// Tarjeta (mensaje del chat, alerta) en `rect` con una sombra suave de su
/// forma debajo, para que se lea sobre lo que tape. `size`: tamaño del texto
/// en el lienzo, del que salen el radio de las esquinas y el desenfoque.
fn push_card(
    layers: &mut Vec<Layer>,
    card: std::rc::Rc<Raster>,
    (x, y, w, h): (f32, f32, f32, f32),
    size: f32,
    opacity: f32,
    shadow_opacity: f32,
) {
    let radius = (size as f64 * CHAT_RADIUS) as f32;
    let blur = (size * 0.6).clamp(6.0, 48.0);
    layers.push(Layer {
        fx: LayerFx {
            shape: Some(Shape { w, h, radius, border: 0.0, border_rgb: 0 }),
            shadow: Some((blur, 0.45)),
            ..LayerFx::default()
        },
        ..Layer::at(
            LayerContent::Color(0),
            x - blur * 1.5,
            y - blur * 1.5 + blur * 0.45,
            w + blur * 3.0,
            h + blur * 3.0,
            shadow_opacity,
        )
    });
    layers.push(Layer::at(LayerContent::Frame(LayerFrame::Raster(card)), x, y, w, h, opacity));
}

/// Formato de color del buffer de destino.
#[derive(Clone, Copy)]
struct Format {
    matrix: ColorMatrix,
    video_range: bool,
}

impl Format {
    /// El mismo color opaco que escribe to_target, para el clear de cada plano.
    fn background(self, rgb: u32) -> [f64; 3] {
        let [r, g, b] = platform::cg::rgb_components(rgb).map(|c| c as f32);
        let (y, cb, cr) = match self.matrix {
            ColorMatrix::Bt709 => {
                let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                (y, (b - y) / 1.8556, (r - y) / 1.5748)
            }
            ColorMatrix::Bt601 => {
                let y = 0.299 * r + 0.587 * g + 0.114 * b;
                (y, (b - y) / 1.772, (r - y) / 1.402)
            }
        };
        if self.video_range {
            [16.0 / 255.0 + y * (219.0 / 255.0), 128.0 / 255.0 + cb * (224.0 / 255.0), 128.0 / 255.0 + cr * (224.0 / 255.0)].map(f64::from)
        } else {
            [y, 0.5 + cb, 0.5 + cr].map(f64::from)
        }
    }
}

/// Dónde se renderiza: la salida de programa (lienzo completo, para el
/// codificador) o el preview (al tamaño exacto en pantalla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

impl Target {
    fn format(self) -> Format {
        match self {
            Target::Program => Format { matrix: ColorMatrix::Bt709, video_range: true },
            Target::Preview(..) => Format { matrix: ColorMatrix::Bt601, video_range: false },
        }
    }
}

struct CachedImage {
    kind: SourceKind,
    detail: ImageDetail,
    raster: Option<std::rc::Rc<Raster>>,
    /// Desde cuándo no se ve en ningún lienzo (ver `Compositor::retain_sources`).
    hidden_since: Option<std::time::Instant>,
    /// Imagen de archivo que se está preparando en otro hilo (ver `Compositor::file_image`).
    loading: Option<std::sync::mpsc::Receiver<Option<PixelBuffer>>>,
}

/// Memoria para imágenes y textos que ya no se ven. Volver a su escena no los
/// rasteriza otra vez en el hilo de composición (un archivo grande costaba
/// varios frames al cambiar de escena en directo). Se sueltan los que llevan
/// más tiempo ocultos.
const HIDDEN_IMAGES_BYTES: u64 = 256 * 1024 * 1024;

/// Reserva la caché grande para cambios de escena recientes. En presión
/// crítica sólo se conservan las imágenes visibles.
fn trim_images(cache: &mut SharedImages, now: std::time::Instant, pressure: u64) {
    let (budget, ttl) = match pressure {
        4.. => (0, 0),
        2.. => (32 << 20, 15),
        _ => (HIDDEN_IMAGES_BYTES, 180),
    };
    cache.retain(|_, entries| {
        entries.retain(|e| e.hidden_since.is_none_or(|t| now.saturating_duration_since(t).as_secs() < ttl));
        !entries.is_empty()
    });
    evict_hidden(cache, budget);
}

/// Suelta las imágenes ocultas más antiguas hasta que las ocultas ocupen como
/// mucho `budget` bytes.
fn evict_hidden(cache: &mut HashMap<u64, Vec<CachedImage>>, budget: u64) {
    let mut hidden: Vec<(std::time::Instant, u64, u64)> = cache.iter()
        .flat_map(|(id, entries)| entries.iter().filter_map(move |e| {
            let raster = e.raster.as_ref()?;
            Some((e.hidden_since?, *id, raster.buffer.width() as u64 * raster.buffer.height() as u64 * 4))
        }))
        .collect();
    let mut bytes: u64 = hidden.iter().map(|(.., size)| size).sum();
    hidden.sort_by_key(|(since, ..)| *since);
    for (_, id, size) in hidden {
        if bytes <= budget {
            break;
        }
        if let Some(entries) = cache.get_mut(&id) {
            entries.retain(|e| e.hidden_since.is_none());
            if entries.is_empty() {
                cache.remove(&id);
            }
        }
        bytes = bytes.saturating_sub(size);
    }
}

// Estado visible que no forma parte de la configuración de la fuente.
#[derive(Clone, PartialEq)]
enum ImageDetail {
    Static,
    Countdown { seconds: u64, finished: bool },
    Chat(std::sync::Arc<ChatHighlight>, f32),
    TwitchAlert(std::sync::Arc<TwitchAlert>, f32),
}

type Device = Retained<ProtocolObject<dyn MTLDevice>>;
type CommandBuffer = ProtocolObject<dyn MTLCommandBuffer>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

#[derive(Clone)]
pub struct MetalResources {
    device: Device,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline_y: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    pipeline_cbcr: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    /// `box_fragment` para BGRA, luma y croma.
    reduce: [(MTLPixelFormat, Retained<ProtocolObject<dyn MTLRenderPipelineState>>); 3],
    sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
}

/// Imágenes ya rasterizadas (archivos, textos, cuentas atrás, chat) por fuente.
/// La comparten los dos lienzos: una imagen no se rasteriza ni se guarda dos
/// veces. `loaded_seq` sube cuando termina una carga en segundo plano para que
/// ambos lienzos se enteren aunque el primero ya consumiera el receptor.
#[derive(Default)]
struct SharedImages {
    entries: HashMap<u64, Vec<CachedImage>>,
    loaded_seq: u64,
    ready: std::sync::Arc<AtomicBool>,
    last_trim: Option<std::time::Instant>,
    /// Tarjetas que se dibujan por adelantado en otro hilo.
    upcoming: Vec<upcoming::Upcoming>,
}

impl std::ops::Deref for SharedImages {
    type Target = HashMap<u64, Vec<CachedImage>>;
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl std::ops::DerefMut for SharedImages {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

type ImageCache = std::rc::Rc<std::cell::RefCell<SharedImages>>;

// Sólo guarda descriptores. Las superficies de captura y de los pools conservan
// su ciclo de vida aunque cambien las resoluciones o desaparezca una fuente.
type TextureLayout = (MTLPixelFormat, usize, usize, MTLTextureUsage);
const MAX_TEXTURE_LAYOUTS: usize = 24;

/// Envío a Metal ya encolado (`commit`), pendiente de `waitUntilCompleted`.
pub struct PendingRender {
    command: Retained<CommandBuffer>,
    buffer: PixelBuffer,
    preview: Option<PixelBuffer>,
}

pub struct Compositor {
    metal: MetalResources,
    canvas: (u32, u32),
    out_pool: Option<BufferPool>,
    preview_pool: Option<BufferPool>,
    card_pool: Option<BufferPool>,
    tex_cache: Option<platform::metal::MetalTextureCache>,
    in_flight_textures: Vec<platform::metal::CachedTexture>,
    frames_since_flush: u32,
    cache: ImageCache,
    seen_loaded_seq: u64,
    descriptors: std::collections::VecDeque<(TextureLayout, Retained<MTLTextureDescriptor>)>,
    /// Copias reducidas de las texturas que se reducen mucho (ver `reduce_strong_downscales`).
    reduced_pool: std::rc::Rc<std::cell::RefCell<Vec<Reduction>>>,
    prepared: Vec<PreparedLayer>,
    spare_layers: Vec<Layer>,
    warned_format: bool,
    /// Tamaño nativo de cada fuente (según el último frame o recurso cargado).
    pub native_sizes: HashMap<u64, (f32, f32)>,
    sizes_changed: bool,
    /// Mensaje del chat que pintan las fuentes «Chat individual»; sin él no se ven.
    chat: Option<std::sync::Arc<ChatHighlight>>,
    /// Inicio de la entrada, solapada con el final de la salida anterior.
    chat_since: Option<std::time::Instant>,
    chat_leaving: Vec<DepartingChat>,
    /// Instante del fotograma que se compone: con él avanzan las animaciones del
    /// mensaje, a pasos iguales aunque la composición empiece antes o después.
    clock: std::time::Instant,
    /// Queda por renderizar al menos el fotograma final reposado (ya dentro o ya fuera).
    chat_settling: bool,
    /// Dónde queda la tarjeta de ese mensaje en el lienzo (x, y, ancho, alto), ya reposada.
    pub chat_rect: Option<(f32, f32, f32, f32)>,
    /// Fuentes «Chat» que se ven en este lienzo y los mensajes que muestran.
    feeds: HashMap<u64, chat_feed::Feed>,
    feed_messages: std::sync::Arc<Vec<ChatMessage>>,
    /// En directo no se enseñan los mensajes de ejemplo.
    feed_live: bool,
    /// Fuentes «Texto en movimiento» que se ven en este lienzo.
    tickers: HashMap<u64, ticker::Marquee>,
    /// Alerta que pintan las fuentes «Alertas de Twitch».
    alert: twitch_alerts::Shown,
    /// Capas de esas fuentes del último `compose`: no entran en la salida común
    /// (ver `take_twitch_layers`).
    twitch_layers: Vec<Layer>,
    twitch_preview_only: bool,
}

impl Compositor {
    pub fn new(metal: MetalResources) -> Self {
        let tex_cache = platform::metal::MetalTextureCache::new(&metal.device);
        Self {
            metal,
            canvas: (0, 0),
            out_pool: None,
            preview_pool: None,
            card_pool: None,
            tex_cache,
            in_flight_textures: Vec::with_capacity(16),
            frames_since_flush: 0,
            cache: ImageCache::default(),
            seen_loaded_seq: 0,
            descriptors: Default::default(),
            reduced_pool: Default::default(),
            prepared: Vec::new(),
            spare_layers: Vec::new(),
            warned_format: false,
            native_sizes: HashMap::new(),
            sizes_changed: false,
            chat: None,
            chat_since: None,
            chat_leaving: Vec::new(),
            clock: std::time::Instant::now(),
            chat_settling: false,
            chat_rect: None,
            feeds: HashMap::new(),
            feed_messages: Default::default(),
            feed_live: false,
            tickers: HashMap::new(),
            alert: Default::default(),
            twitch_layers: Vec::new(),
            twitch_preview_only: false,
        }
    }

    /// Dispositivo Metal con el que compone.
    pub fn renderer(&self) -> super::gpu::Renderer {
        super::gpu::Renderer::Metal { name: self.metal.device.name().to_string(), registry_id: self.metal.device.registryID() }
    }

    pub fn set_canvas(&mut self, width: u32, height: u32) {
        if self.canvas != (width, height) {
            self.canvas = (width, height);
            self.out_pool = None;
        }
    }

    pub fn release_unused_pools(&mut self, program: bool, preview: bool) {
        if !program {
            self.out_pool = None;
        }
        if !preview {
            self.preview_pool = None;
        }
        if !program && !preview {
            self.card_pool = None;
            self.feeds.clear();
            self.tickers.clear();
            self.reduced_pool.borrow_mut().clear();
            self.in_flight_textures.clear();
            if let Some(cache) = &self.tex_cache {
                cache.flush();
            }
        }
    }

    /// Al acabar el fundido sólo sobran los buffers intermedios. CoreVideo
    /// conserva las superficies que sigue usando el preview o VideoToolbox.
    pub fn finish_transition(&self) {
        for pool in self.out_pool.iter().chain(&self.preview_pool) {
            pool.release_unused();
        }
    }

    /// Usa la caché de imágenes de `other` (deben componer en el mismo hilo).
    pub fn share_images(&mut self, other: &Compositor) {
        self.cache = other.cache.clone();
        if std::ptr::eq(&*self.metal.queue, &*other.metal.queue) {
            self.reduced_pool = other.reduced_pool.clone();
        }
    }

    /// Una vez por segundo para ambos lienzos, aunque no cambie la escena.
    pub fn trim_hidden(&self, now: std::time::Instant) {
        let mut cache = self.cache.borrow_mut();
        let nothing = cache.is_empty() && cache.upcoming.is_empty();
        if nothing || cache.last_trim.is_some_and(|t| now.saturating_duration_since(t).as_secs() < 1) {
            return;
        }
        cache.last_trim = Some(now);
        cache.upcoming.retain(|card| !card.expired(now));
        let pressure = platform::process::sysctl_u64("kern.memorystatus_vm_pressure_level").unwrap_or(1);
        trim_images(&mut cache, now, pressure);
    }

    /// Ambos lienzos están inactivos. Al despertar se resolverá la escena actual.
    pub fn clear_images(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.clear();
        cache.upcoming.clear();
    }

    /// Conserva el tamaño de las fuentes de ambas escenas para el editor.
    /// Sólo los ids con valor true siguen mostrando una imagen en algún lienzo.
    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, chat: Option<std::sync::Arc<ChatHighlight>>) {
        self.feeds.retain(|id, _| keep.get(id) == Some(&true));
        self.tickers.retain(|id, _| keep.get(id) == Some(&true));
        let chat_changed = self.chat != chat;
        let now = std::time::Instant::now();
        let same_message = matches!((&self.chat, &chat), (Some(old), Some(new)) if old.key == new.key);
        if chat_changed && !same_message {
            let age = self.chat_since.map_or(CHAT_ENTRANCE, |since| self.clock.saturating_duration_since(since));
            if let Some(old) = self.chat.take().filter(|_| age > std::time::Duration::ZERO) {
                self.chat_leaving.push(DepartingChat { chat: old, since: self.clock, age, replaced: chat.is_some() });
            }
            // Si aún no se veía el pendiente, se sustituye sin reiniciar la espera.
            let start = self.chat_leaving.last().map_or(self.clock, |old| self.clock.max(old.since + CHAT_RELAY));
            self.chat_since = chat.is_some().then_some(start);
            self.chat_settling = true;
        }
        self.chat = chat;
        let mut cache = self.cache.borrow_mut();
        cache.retain(|id, entries| {
            if keep.get(id) == Some(&true) {
                entries.iter_mut().for_each(|e| e.hidden_since = None);
                return true;
            }
            // Las cuentas atrás y el chat cambian solos: no merece la pena guardarlos.
            entries.retain(|e| e.detail == ImageDetail::Static && e.raster.is_some());
            entries.iter_mut().for_each(|e| _ = e.hidden_since.get_or_insert(now));
            !entries.is_empty()
        });
        evict_hidden(&mut cache, HIDDEN_IMAGES_BYTES);
        drop(cache);
        let previous = self.native_sizes.len();
        self.native_sizes.retain(|id, _| keep.contains_key(id));
        self.sizes_changed |= self.native_sizes.len() != previous;
    }

    fn note_size(&mut self, id: u64, size: (f32, f32)) {
        self.sizes_changed |= self.native_sizes.insert(id, size) != Some(size);
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        std::mem::take(&mut self.sizes_changed)
    }

    /// Resuelve la escena en una lista de capas (no renderiza aún).
    #[cfg(test)]
    pub fn compose(&mut self, scene: &Scene, frame_for: impl FnMut(usize) -> Option<SourceFrame>) -> Vec<Layer> {
        self.poll_images();
        self.compose_at(scene, crate::config::now_ms(), frame_for)
    }

    pub fn recycle_layers(&mut self, mut layers: Vec<Layer>) {
        layers.clear(); // Nunca retener los frames de captura.
        self.spare_layers = layers;
    }

    pub fn compose_at(
        &mut self,
        scene: &Scene,
        now_ms: u64,
        mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        self.seen_loaded_seq = self.cache.borrow().loaded_seq;
        self.chat_rect = None;
        let mut layers = std::mem::take(&mut self.spare_layers);
        layers.reserve(scene.sources.len());
        for (index, source) in scene.sources.iter().enumerate() {
            if !composed(source) {
                // Puede seguir viéndose en el otro lienzo: aquí ya no hay que prepararla.
                self.feeds.remove(&source.id);
                self.tickers.remove(&source.id);
                continue;
            }
            let frame = match &source.kind {
                SourceKind::TwitchAlerts(style) => {
                    self.compose_twitch_alerts(source, style);
                    continue;
                }
                SourceKind::ChatFeed(style) => {
                    self.note_size(source.id, (source.w, source.h));
                    let feed = self.feeds.entry(source.id).or_insert_with(|| chat_feed::Feed::new(style));
                    feed.draw(source, style, self.feed_live, &mut layers);
                    continue;
                }
                SourceKind::Ticker(style) => {
                    self.note_size(source.id, (source.w, source.h));
                    self.tickers.entry(source.id).or_default().draw(source, style, self.clock, &mut layers);
                    continue;
                }
                SourceKind::Color { rgb } => {
                    self.note_size(source.id, (source.w, source.h));
                    layers.push(Layer::at(LayerContent::Color(*rgb), source.x, source.y, source.w, source.h, source.opacity));
                    continue;
                }
                SourceKind::Image { path } => {
                    self.file_image(source, path).map(|image| (LayerFrame::Raster(image), None))
                }
                SourceKind::Text { .. } => {
                    self.cached(source, ImageDetail::Static).0.map(|image| (LayerFrame::Raster(image), None))
                }
                SourceKind::Countdown(countdown) => {
                    let detail = ImageDetail::Countdown {
                        seconds: countdown.remaining_secs(now_ms),
                        finished: countdown.is_finished(now_ms),
                    };
                    let image = self.cached(source, detail).0;
                    self.prepare_next_second(source, countdown, now_ms);
                    image.map(|image| (LayerFrame::Raster(image), None))
                }
                SourceKind::Chat(style) => {
                    self.compose_chat(source, style, &mut layers);
                    continue;
                }
                SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_) => frame_for(index).map(|s| (LayerFrame::Live(s.frame, Some(s.stamp)), s.person)),
            };
            let Some((frame, person)) = frame else { continue };
            let (iw, ih) = (frame.buffer().width() as f32, frame.buffer().height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            // Se guarda el tamaño sin recortar: es la referencia del recorte.
            self.note_size(source.id, (iw, ih));
            // "Contain": la parte visible nunca se deforma dentro de su rectángulo.
            let ((x, y, w, h), _) = contain(source.rect(), source.crop.visible((iw, ih)));
            let region = source.crop.uv((iw, ih));
            let effects = &source.effects;
            let person = person.filter(|_| effects.remove_background);
            let radius = match effects.mask {
                Mask::None => 0.0,
                Mask::Rounded => effects.radius.max(0.0),
                Mask::Circle => 1.0e6,
            };
            let border = effects.border_width.clamp(0.0, w.min(h) / 2.0);
            // El círculo es de verdad un círculo, centrado en la imagen (no una cápsula).
            let (shape_w, shape_h) = if effects.mask == Mask::Circle { (w.min(h), w.min(h)) } else { (w, h) };
            let shape = Shape { w: shape_w, h: shape_h, radius, border, border_rgb: effects.border_rgb };
            if effects.shadow {
                let blur = (w.min(h) * 0.05).clamp(6.0, 48.0);
                let dy = blur * 0.45;
                // La silueta de la persona proyecta su sombra en el mismo rectángulo;
                // la forma, en uno ampliado para que quepa el desenfoque.
                let (sx, sy, sw, sh) = if person.is_some() {
                    (x, y + dy, w, h)
                } else {
                    (x - blur * 1.5, y - blur * 1.5 + dy, w + blur * 3.0, h + blur * 3.0)
                };
                layers.push(Layer {
                    content: LayerContent::Color(0),
                    x: sx,
                    y: sy,
                    w: sw,
                    h: sh,
                    opacity: source.opacity,
                    region,
                    fx: LayerFx { person: person.clone(), shape: Some(shape), shadow: Some((blur, 0.5)), fade: None },
                });
            }
            let shaped = effects.mask != Mask::None || border > 0.0;
            layers.push(Layer {
                content: LayerContent::Frame(frame),
                x,
                y,
                w,
                h,
                opacity: source.opacity,
                region,
                fx: LayerFx { person, shape: shaped.then_some(shape), shadow: None, fade: None },
            });
        }
        // Con la animación acabada, esto ya es su estado final.
        self.chat_settling &= self.chat_animating();
        self.alert.settling &= self.alert.animating(self.clock);
        layers
    }

    /// La tarjeta de una fuente: la que ya se ve, la dibujada por adelantado o, si
    /// no hay ninguna, la que se dibuja ahora mismo (entonces devuelve también `true`).
    fn cached(&mut self, source: &Source, detail: ImageDetail) -> (Option<std::rc::Rc<Raster>>, bool) {
        if let Some(entries) = self.cache.borrow_mut().get_mut(&source.id) {
            if let Some(hit) = entries.iter().find(|e| e.kind == source.kind && e.detail == detail) {
                return (hit.raster.clone(), false);
            }
            // Sólo el chat y las alertas tienen dos variantes simultáneas (ancho por lienzo).
            // Suelta el mensaje o el segundo de la cuenta atrás anterior antes de rasterizar el nuevo.
            entries.retain(|e| match (&e.detail, &detail) {
                (ImageDetail::Chat(old, _), ImageDetail::Chat(_, _)) => e.kind == source.kind
                    && (self.chat.as_ref() == Some(old) || self.chat_leaving.iter().any(|exit| exit.chat == *old)),
                (ImageDetail::TwitchAlert(old, _), ImageDetail::TwitchAlert(new, _)) => {
                    old == new && e.kind == source.kind
                }
                _ => false,
            });
            // Hasta dos anchos por mensaje, también durante el relevo.
            let variant = |e: &CachedImage| match (&e.detail, &detail) {
                (ImageDetail::Chat(old, _), ImageDetail::Chat(new, _)) => old == new,
                _ => true,
            };
            if entries.iter().filter(|e| variant(e)).count() >= 2
                && let Some(i) = entries.iter().position(variant)
            {
                entries.remove(i);
            }
        }
        let upcoming = self.take_upcoming(source, &detail);
        let drawing = upcoming.is_none();
        let buffer = upcoming.or_else(|| draw_card(&source.kind, &detail, &mut self.card_pool));
        let raster = buffer.map(|buffer| std::rc::Rc::new(Raster { buffer, texture: Default::default() }));
        self.cache.borrow_mut().entry(source.id).or_default().push(CachedImage {
            kind: source.kind.clone(), detail, raster: raster.clone(), hidden_since: None, loading: None,
        });
        (raster, drawing)
    }

    /// Imagen de archivo. Decodificarla y rasterizarla tarda decenas de ms (una
    /// 4K, unos 70): se hace en otro hilo para que su primera aparición no se
    /// coma frames del directo. Mientras tanto no se dibuja (aparece unos
    /// frames después) y se invalida la escena una vez al recibirla.
    fn file_image(&mut self, source: &Source, path: &str) -> Option<std::rc::Rc<Raster>> {
        static IMAGE_QUEUE: std::sync::LazyLock<DispatchRetained<DispatchQueue>> =
            std::sync::LazyLock::new(|| DispatchQueue::new("dev.midu.midulive.images", None));
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.get(&source.id).and_then(|entries| {
            entries.iter().find(|e| e.kind == source.kind && e.detail == ImageDetail::Static)
        }) {
            return entry.raster.clone();
        }
        let ready = cache.ready.clone();
        let entries = cache.entry(source.id).or_default();
        // Otra imagen en esta fuente: la anterior ya no sirve.
        entries.clear();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let path = path.to_string();
        let device = self.metal.device.clone();
        IMAGE_QUEUE.exec_async(move || {
            let buffer = objc2::rc::autoreleasepool(|_| rasterize_on(&device, load_image(&path)?));
            if tx.send(buffer).is_ok() {
                ready.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        entries.push(CachedImage {
            kind: source.kind.clone(),
            detail: ImageDetail::Static,
            raster: None,
            hidden_since: None,
            loading: Some(rx),
        });
        None
    }

    /// La cola de imágenes sólo despierta la caché. Procesar la respuesta
    /// aquí también resuelve imágenes con opacidad cero o sin rectángulo.
    pub fn poll_images(&self) {
        let mut cache = self.cache.borrow_mut();
        if !cache.ready.swap(false, std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let mut changed = false;
        for entry in cache.values_mut().flatten() {
            let Some(rx) = &entry.loading else { continue };
            let buffer = match rx.try_recv() {
                Ok(buffer) => buffer,
                Err(std::sync::mpsc::TryRecvError::Empty) => continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
            };
            entry.loading = None;
            entry.raster = buffer.map(|buffer| std::rc::Rc::new(Raster { buffer, texture: Default::default() }));
            changed |= entry.raster.is_some();
        }
        if changed {
            cache.loaded_seq = cache.loaded_seq.wrapping_add(1);
        }
    }

    #[cfg(test)]
    pub fn waiting_for_images(&self) -> bool {
        self.cache.borrow().values().flatten().any(|e| e.loading.is_some())
    }

    /// ¿Llegó alguna imagen en segundo plano que este lienzo aún no ha compuesto?
    pub fn has_fresh_images(&self) -> bool {
        self.cache.borrow().loaded_seq != self.seen_loaded_seq
    }

    /// Pone en hora las animaciones del mensaje del chat: `tick` es el instante del fotograma.
    pub fn set_clock(&mut self, tick: std::time::Instant) {
        self.clock = tick;
        // También se llama en el lienzo sin preview ni encoder.
        if self.chat_leaving.first().is_some_and(|old| self.clock >= old.since + CHAT_EXIT) {
            self.chat_leaving.retain(|old| self.clock < old.since + CHAT_EXIT);
            self.cache.borrow_mut().retain(|_, entries| {
                entries.retain(|e| match &e.detail {
                    ImageDetail::Chat(msg, _) => self.chat.as_ref() == Some(msg) || self.chat_leaving.iter().any(|old| old.chat == *msg),
                    _ => true,
                });
                !entries.is_empty()
            });
        }
    }

    fn compose_chat(&mut self, source: &Source, style: &ChatOverlayStyle, layers: &mut Vec<Layer>) {
        if self.chat.is_none() && self.chat_leaving.is_empty() {
            self.cache.borrow_mut().remove(&source.id);
            return;
        }
        // Las salientes quedan detrás. Se prepara la nueva incluso durante
        // la espera, sin descontar tiempo de la animación al llegar el avatar.
        for index in 0..=self.chat_leaving.len() {
            let current = index == self.chat_leaving.len();
            let (chat, pose) = if let Some(old) = self.chat_leaving.get(index) {
                (old.chat.clone(), old.pose(self.clock))
            } else {
                let Some(chat) = &self.chat else { break };
                let age = self.chat_since.map_or(CHAT_ENTRANCE, |since| self.clock.saturating_duration_since(since));
                (chat.clone(), ChatPose::entering(age))
            };
            let Some(frame) = self.cached(source, ImageDetail::Chat(chat, chat_wrap(source))).0 else { continue };
            let (iw, ih) = (frame.buffer.width() as f32, frame.buffer.height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            if current {
                self.note_size(source.id, (iw, ih));
            }
            // Si no cabe en su rectángulo, se reduce.
            let fit = (source.w / iw).min(source.h / ih).min(1.0);
            // Sólo se desplaza: cambiar el tamaño del texto en cada fotograma lo hace temblar.
            let opacity = source.opacity * pose.opacity;
            if opacity == 0. && !self.chat_leaving.is_empty() {
                continue;
            }
            // En horizontal va pegado al borde inferior izquierdo del rectángulo (crece
            // hacia arriba); en vertical, centrado en él.
            let vertical = self.canvas.1 > self.canvas.0;
            let place = |w: f32, h: f32| {
                if vertical {
                    (source.x + (source.w - w) / 2.0, source.y + (source.h - h) / 2.0)
                } else {
                    (source.x, source.y + source.h - h)
                }
            };
            let (w, h) = (iw * fit, ih * fit);
            let (x, y) = place(w, h);
            if current {
                self.chat_rect = Some((x, y, w, h));
            }
            let y = y + pose.drop * (h * 0.24).clamp(14.0, 36.0);
            let size = style.size.clamp(8.0, 400.0) * fit;
            push_card(layers, frame, (x, y, w, h), size, opacity, opacity);
        }
    }

    /// El mensaje del chat o la alerta de Twitch siguen entrando o saliendo: hay
    /// que componer cada frame aunque no cambie nada más.
    pub fn animating(&self) -> bool {
        self.chat_animating() || self.alert.animating(self.clock)
    }

    fn chat_animating(&self) -> bool {
        match &self.chat {
            Some(_) => self.chat_since.is_some_and(|since| self.clock < since + CHAT_ENTRANCE),
            None => self.chat_leaving.last().is_some_and(|old| self.clock < old.since + CHAT_EXIT),
        }
    }

    /// Pone al día las fuentes «Chat» con los últimos mensajes. Devuelve si hay
    /// que volver a componer. Se llama en cada tick: sin novedades no hace nada.
    pub fn update_feeds(&mut self, messages: &std::sync::Arc<Vec<ChatMessage>>, live: bool) -> bool {
        let changed = live != self.feed_live || !std::sync::Arc::ptr_eq(messages, &self.feed_messages);
        if changed {
            self.feed_messages = messages.clone();
            self.feed_live = live;
        }
        let mut render = false;
        for feed in self.feeds.values_mut() {
            render |= feed.update(messages, live, changed, self.clock);
        }
        render
    }

    /// Sigue pendiente de componer el estado final reposado (dentro o fuera del todo).
    pub fn needs_chat_settle(&self) -> bool {
        self.chat_settling || self.alert.settling
    }
}

/// Dibuja una imagen de CoreImage en un buffer BGRA premultiplicado con `device`.
fn rasterize_on(device: &ProtocolObject<dyn MTLDevice>, image: Retained<CIImage>) -> Option<PixelBuffer> {
    let extent = image.bounds();
    let (w, h) = (extent.size.width.ceil(), extent.size.height.ceil());
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 || w > 16384.0 || h > 16384.0 {
        return None;
    }
    // `ci::render` vacía las cachés de CoreImage al acabar (retiene cientos de MB).
    let pool = BufferPool::new(w as u32, h as u32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709)?;
    let mut buffer = pool.next_mut()?;
    let color_space = platform::cg::srgb()?;
    platform::ci::render(device, &image, &mut buffer, extent, &color_space);
    Some(buffer.into_shared())
}

fn load_image(path: &str) -> Option<Retained<CIImage>> {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return None;
    }
    platform::ci::load(path)
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    objc2::rc::autoreleasepool(|_| {
        let extent = load_image(path)?.bounds();
        Some((extent.size.width as f32, extent.size.height as f32))
    })
}

#[cfg(test)]
mod chat_tests;
#[cfg(test)]
mod countdown_tests;

/// Los textos se rasterizan con CoreGraphics: deben dar los mismos tamaños y
/// (salvo redondeos) los mismos píxeles que la composición con CoreImage.
#[cfg(test)]
mod core_image_parity;
#[cfg(test)]
mod preview_tests;
#[cfg(test)]
mod image_cache_tests;
