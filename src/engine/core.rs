//! Núcleo del motor: hilo de composición, sesiones de codificación y salidas.
//!
//! Hay hasta dos lienzos: el principal y, opcionalmente, uno vertical con sus
//! propias posiciones de fuentes. Cada lienzo que se emite (o se graba) tiene
//! su codificador y su reparto a destinos; el audio se codifica una sola vez y
//! va a todos (salvo a los que lo piden a otra frecuencia).

use super::audio::Mixer;
use super::capture::{CaptureKey, FrameSlot, MaskedSlot};
use super::compositor::SourceFrame;
use super::gpu::{GpuSampler, Renderer};
use super::media::VideoControl;
use super::segment::Segmenter;
use super::sys::PixelBuffer;
use crate::config::{AudioSettings, Canvas, Config, Scene, Source, SourceKind, TransitionKind, TransitionSettings, VideoSettings};
use parking_lot::{Condvar, Mutex};
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod outputs;
mod render;

pub use outputs::{DestStats, Stats};
use outputs::{CpuSampler, Outputs, RenderSession};
use render::{PREVIEW_STALE_NS, compositor_loop};
#[cfg(test)]
pub(crate) use outputs::fake_server;

fn ix(canvas: Canvas) -> usize {
    match canvas {
        Canvas::Main => 0,
        Canvas::Vertical => 1,
    }
}

#[derive(Clone)]
struct CaptureSlot {
    raw: Arc<FrameSlot>,
    mask: Option<Arc<MaskedSlot>>,
}

impl CaptureSlot {
    fn generation(&self) -> (u64, u64) {
        let masked = self.mask.as_ref().map_or(0, |m| m.generation());
        if masked == 0 { (self.raw.generation(), 0) } else { (0, masked) }
    }

    fn frame(&self) -> Option<SourceFrame> {
        if let Some((frame, person, stamp)) = self.mask.as_ref().and_then(|m| m.get()) {
            return Some(SourceFrame { frame, person: Some(person), stamp });
        }
        self.raw.stamped().map(|(frame, stamp)| SourceFrame { frame, person: None, stamp })
    }
}

type CaptureSlots = HashMap<CaptureKey, CaptureSlot>;

/// Sesión de una captura que se está reabriendo (ver `Inner::reopen_capture`).
struct Reopening;

struct CaptureEntry {
    slot: Arc<FrameSlot>,
    /// Sólo en vídeos: silencio y bucle, que se ajustan sin reiniciar.
    video: Option<Arc<VideoControl>>,
    /// Sólo mientras alguna fuente visible de esta captura quita el fondo.
    segmenter: Option<Segmenter>,
    _session: Arc<dyn Any + Send + Sync>,
}

/// Cambio de escena en curso.
struct Transition {
    from: Arc<Scene>,
    start: Instant,
    duration: Duration,
    kind: TransitionKind,
}

/// Estado de la imagen de una fuente antes de emitir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHealth {
    /// Todavía no ha llegado ningún frame (permiso denegado, dispositivo ocupado…).
    Missing,
    /// La imagen es negra.
    Black,
    Ok,
}

struct Inner {
    scene: Mutex<Arc<Scene>>,
    scene_version: AtomicU64,
    video: Mutex<VideoSettings>,
    /// Tamaño del lienzo vertical (`None`: desactivado).
    vertical: Mutex<Option<(u32, u32)>>,
    transition: Mutex<TransitionSettings>,
    active_transition: Mutex<Option<Transition>>,
    /// Lienzos que muestra el preview (por índice de lienzo).
    preview_canvases: Mutex<[bool; 2]>,
    /// Alguien usa los frames (preview visible, emisión o grabación).
    consuming: Arc<AtomicBool>,
    captures: Mutex<HashMap<CaptureKey, CaptureEntry>>,
    /// Pantallas, ventanas y cámaras visibles en las demás escenas. En directo
    /// (o grabando) siguen abiertas: al cambiar de escena ya tienen imagen.
    standby: Mutex<Vec<CaptureKey>>,
    capture_slots: Mutex<Arc<CaptureSlots>>,
    audio_sessions: Mutex<AudioSessions>,
    /// Último preview de cada lienzo.
    preview: Mutex<[Option<PixelBuffer>; 2]>,
    /// Tamaño en pantalla del preview de cada lienzo.
    preview_size: Mutex<[(u32, u32); 2]>,
    /// Mensaje del chat que muestran las fuentes «Chat individual».
    chat_highlight: Mutex<Option<Arc<crate::config::ChatHighlight>>>,
    /// Alerta que muestran las fuentes «Alertas de Twitch».
    twitch_alert: Mutex<Option<Arc<crate::config::TwitchAlert>>>,
    /// Últimos mensajes, para las fuentes «Chat».
    chat_messages: Mutex<Arc<Vec<crate::config::ChatMessage>>>,
    /// Última vez (ns) que la UI pintó el preview; si deja de pintarse (ventana
    /// oculta, pantalla bloqueada) el motor deja de renderizarlo.
    preview_seen_ns: AtomicU64,
    preview_tx: async_channel::Sender<()>,
    native_sizes: Mutex<HashMap<u64, (f32, f32)>>,
    /// Dónde está el mensaje del chat en cada lienzo (ver `Compositor::chat_rect`).
    chat_rects: Mutex<[Option<(f32, f32, f32, f32)>; 2]>,
    mixer: Arc<Mixer>,
    outputs: Outputs,
    render_session: Mutex<Option<Arc<RenderSession>>>,
    render_fps_x100: AtomicU32,
    running: AtomicBool,
    cpu: Mutex<CpuSampler>,
    gpu: Mutex<GpuSampler>,
    /// Con qué compone el compositor (lo actualiza su hilo).
    renderer: Mutex<Renderer>,
    /// Despierta al hilo de composición cuando cambia el estado (sesión, preview o cierre).
    wake: Arc<(Mutex<u64>, Condvar)>,
}

impl Inner {
    pub(super) fn wake_compositor(&self) {
        let (lock, cv) = &*self.wake;
        *lock.lock() += 1;
        cv.notify_all();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.wake_compositor();
    }
}

#[derive(Default)]
struct AudioSessions {
    mic: Option<(Option<String>, Arc<dyn Any + Send + Sync>)>,
    system: Option<Arc<dyn Any + Send + Sync>>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// ¿Se ve la fuente en algún lienzo activo?
fn shown(source: &Source, vertical: bool) -> bool {
    source.visible || (vertical && source.layout(Canvas::Vertical).visible)
}

fn drawable(source: &Source, canvas: Canvas) -> bool {
    let layout = source.layout(canvas);
    layout.visible && source.opacity > 0.001 && layout.w >= 1.0 && layout.h >= 1.0
}

/// Capturas que conviene tener abiertas en directo aunque no se vean: las que
/// tardan en dar su primera imagen (abrir una pantalla o una cámara lleva de
/// 0,2 a 1 s, más que una transición). Los vídeos y las páginas no: sonarían o
/// gastarían CPU sin verse.
fn standby_captures(scenes: &[Scene], vertical: bool) -> Vec<CaptureKey> {
    let mut keys = Vec::new();
    for source in scenes.iter().flat_map(|s| &s.sources).filter(|s| shown(s, vertical)) {
        let warm = matches!(source.kind, SourceKind::Display { .. } | SourceKind::Window { .. } | SourceKind::Camera { .. });
        if let Some(key) = CaptureKey::for_source(&source.kind).filter(|k| warm && !keys.contains(k)) {
            keys.push(key);
        }
    }
    keys
}

impl Inner {
    /// Cambia el tamaño del lienzo vertical (`None`: desactivado). `true` si
    /// cambió: quien llama decide cuándo resincronizar capturas y recomponer.
    fn set_vertical_size(&self, size: Option<(u32, u32)>) -> bool {
        let mut current = self.vertical.lock();
        if *current == size {
            return false;
        }
        *current = size;
        true
    }

    /// Vuelve a abrir la captura `key` conservando su hueco de frames: la fuente
    /// sigue mostrando la última imagen hasta que llegue la primera nueva. La
    /// anterior se cierra antes (en otro hilo: cerrarla bloquea un rato), por si
    /// el dispositivo no admite dos sesiones a la vez.
    fn reopen_capture(self: &Arc<Self>, key: &CaptureKey) {
        let old = {
            let mut captures = self.captures.lock();
            let Some(entry) = captures.get_mut(key) else { return };
            std::mem::replace(&mut entry._session, Arc::new(Reopening))
        };
        let inner = Arc::downgrade(self);
        let key = key.clone();
        platform::process::spawn_detached("midulive-reopen", move || {
            drop(old);
            let Some(inner) = inner.upgrade() else { return };
            let video = inner.video.lock().clone();
            let mut captures = inner.captures.lock();
            // Si entretanto la escena dejó de necesitarla (o se volvió a crear), nada que hacer.
            let Some(entry) = captures.get_mut(&key) else { return };
            if entry._session.downcast_ref::<Reopening>().is_none() {
                return;
            }
            entry._session = super::start_capture(&key, entry.slot.clone(), &video, entry.video.clone(), &inner.consuming);
        });
    }

    /// Arranca las capturas que necesitan la escena (y la saliente, durante una
    /// transición) y suelta las demás. Lo mismo con la segmentación de personas.
    fn sync_captures(&self) {
        let scene = self.scene.lock().clone();
        let from = self.active_transition.lock().as_ref().map(|t| t.from.clone());
        let video = self.video.lock().clone();
        let vertical = self.vertical.lock().is_some();
        let sources: Vec<&Source> = scene
            .sources
            .iter()
            .chain(from.iter().flat_map(|s| s.sources.iter()))
            .filter(|s| shown(s, vertical))
            .collect();
        let mut needed: Vec<CaptureKey> = sources.iter().filter_map(|s| CaptureKey::for_source(&s.kind)).collect();
        let foreground = needed.len();
        if self.outputs.active() {
            for key in self.standby.lock().iter() {
                if !needed.contains(key) {
                    needed.push(key.clone());
                }
            }
        }
        // Captura → calidad del recorte (rápida sólo si todas sus fuentes la piden).
        let mut segmented: HashMap<CaptureKey, bool> = HashMap::new();
        for source in sources.iter().filter(|s| s.effects.remove_background && s.kind.supports_background_removal()) {
            if let Some(key) = CaptureKey::for_source(&source.kind) {
                let fast = segmented.entry(key).or_insert(true);
                *fast &= source.effects.fast_cutout;
            }
        }
        let mut captures = self.captures.lock();
        let unused: Vec<CaptureKey> = captures.keys().filter(|key| !needed.contains(key)).cloned().collect();
        let removed: Vec<CaptureEntry> = unused.iter().filter_map(|key| captures.remove(key)).collect();
        if !removed.is_empty() {
            // Cerrar una cámara o una captura puede tardar: nunca en el hilo de
            // composición (al acabar una transición) ni en el de la interfaz.
            platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
        }
        for (index, key) in needed.into_iter().enumerate() {
            let standby = index >= foreground;
            if let Some(entry) = captures.get(&key) {
                entry.slot.standby.store(standby, Ordering::Relaxed);
                continue;
            }
            let slot = Arc::new(FrameSlot::default());
            slot.standby.store(standby, Ordering::Relaxed);
            let control = matches!(key, CaptureKey::Video(_)).then(|| {
                let control = Arc::new(VideoControl::default());
                self.mixer.add_input(&control.audio);
                control
            });
            let session = super::start_capture(&key, slot.clone(), &video, control.clone(), &self.consuming);
            captures.insert(key, CaptureEntry { slot, video: control, segmenter: None, _session: session });
        }
        for (key, entry) in captures.iter_mut() {
            let wanted = segmented.get(key).copied();
            if entry.segmenter.as_ref().map(|s| s.fast) != wanted {
                entry.segmenter = wanted.map(|fast| Segmenter::start(entry.slot.clone(), fast, self.consuming.clone()));
            }
        }
        // Varias fuentes pueden compartir un vídeo: suena si alguna no está
        // silenciada y se repite si alguna lo pide.
        for (key, entry) in captures.iter() {
            let (CaptureKey::Video(path), Some(control)) = (key, &entry.video) else { continue };
            let (mut muted, mut looping) = (true, false);
            for source in &sources {
                if let SourceKind::Video { path: p, looping: l, muted: m } = &source.kind
                    && p == path
                {
                    muted &= *m;
                    looping |= *l;
                }
            }
            control.audio.set_muted(muted);
            control.looping.store(looping, Ordering::Relaxed);
        }
        // El render lee una instantánea inmutable, incluso mientras se abre una captura nueva.
        *self.capture_slots.lock() = Arc::new(captures.iter().map(|(key, entry)| {
            (key.clone(), CaptureSlot { raw: entry.slot.clone(), mask: entry.segmenter.as_ref().map(|s| s.output.clone()) })
        }).collect());
    }

    /// Progreso de la transición en curso. Si acaba de terminar, la quita y
    /// devuelve `ended = true`.
    fn transition_progress(&self) -> (Option<(Arc<Scene>, f32, TransitionKind)>, bool) {
        let mut active = self.active_transition.lock();
        let Some(transition) = active.as_ref() else { return (None, false) };
        let t = transition.start.elapsed().as_secs_f32() / transition.duration.as_secs_f32().max(0.001);
        if t >= 1.0 {
            *active = None;
            return (None, true);
        }
        (Some((transition.from.clone(), t, transition.kind)), false)
    }
}

impl Engine {
    /// Crea el motor y arranca el hilo de composición. Devuelve también el canal
    /// que avisa a la UI de que hay un frame de preview nuevo.
    pub fn new(config: &Config) -> (Self, async_channel::Receiver<()>) {
        // Antes de abrir ninguna captura: la primera ya sale sin los avisos.
        super::devices::set_hide_notifications(config.hide_notifications);
        let (preview_tx, preview_rx) = async_channel::bounded(1);
        let vertical = config.vertical.enabled.then_some((config.vertical.width, config.vertical.height));
        let inner = Arc::new(Inner {
            scene: Mutex::new(Arc::new(config.active_scene().clone())),
            scene_version: AtomicU64::new(1),
            video: Mutex::new(config.video.clone()),
            vertical: Mutex::new(vertical),
            transition: Mutex::new(config.transition),
            active_transition: Mutex::new(None),
            preview_canvases: Mutex::new([true, false]),
            consuming: Arc::new(AtomicBool::new(true)),
            captures: Mutex::new(HashMap::new()),
            standby: Mutex::new(standby_captures(&config.scenes, vertical.is_some())),
            capture_slots: Mutex::default(),
            audio_sessions: Mutex::new(AudioSessions::default()),
            preview: Mutex::new([None, None]),
            preview_size: Mutex::new([(960, 540), (540, 960)]),
            chat_highlight: Mutex::new(None),
            twitch_alert: Mutex::new(None),
            chat_messages: Mutex::default(),
            preview_seen_ns: AtomicU64::new(super::sys::now_ns()),
            preview_tx,
            native_sizes: Mutex::new(HashMap::new()),
            chat_rects: Mutex::default(),
            mixer: Mixer::start(),
            outputs: Outputs::default(),
            render_session: Mutex::new(None),
            render_fps_x100: AtomicU32::new(0),
            running: AtomicBool::new(true),
            cpu: Mutex::new(CpuSampler::default()),
            gpu: Mutex::new(GpuSampler::default()),
            renderer: Mutex::new(Renderer::Pending),
            wake: Arc::new((Mutex::new(0), Condvar::new())),
        });
        let adapt_tx = outputs::start_controller(&inner);
        let weak = Arc::downgrade(&inner);
        let wake = inner.wake.clone();
        std::thread::Builder::new()
            .name("midulive-compositor".into())
            .spawn(move || compositor_loop(weak, wake, adapt_tx))
            .expect("spawn compositor thread");
        let engine = Self { inner };
        engine.inner.sync_captures();
        engine.apply_audio(&config.audio);
        (engine, preview_rx)
    }

    pub fn mixer(&self) -> &Arc<Mixer> {
        &self.inner.mixer
    }

    // ----- escena y captura -----

    /// Últimos mensajes del chat, en orden, para las fuentes «Chat».
    pub fn set_chat_messages(&self, messages: Vec<crate::config::ChatMessage>) {
        *self.inner.chat_messages.lock() = Arc::new(messages);
    }

    pub fn wants_chat_feed(&self) -> bool {
        let vertical = self.inner.vertical.lock().is_some();
        let wanted = |scene: &Scene| scene.sources.iter().any(|s| {
            matches!(s.kind, SourceKind::ChatFeed(_)) && (drawable(s, Canvas::Main) || (vertical && drawable(s, Canvas::Vertical)))
        });
        wanted(&self.inner.scene.lock()) || self.inner.active_transition.lock().as_ref().is_some_and(|t| wanted(&t.from))
    }

    pub fn chat_messages(&self) -> Arc<Vec<crate::config::ChatMessage>> {
        self.inner.chat_messages.lock().clone()
    }

    /// Muestra (o quita) un mensaje del chat en las fuentes «Chat individual».
    pub fn set_chat_highlight(&self, chat: Option<crate::config::ChatHighlight>) {
        *self.inner.chat_highlight.lock() = chat.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Muestra (o quita) una alerta en las fuentes «Alertas de Twitch»: sólo la
    /// reciben los codificadores de Twitch (y el preview).
    pub fn set_twitch_alert(&self, alert: Option<crate::config::TwitchAlert>) {
        *self.inner.twitch_alert.lock() = alert.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Cambia la escena. Si es otra escena (no una edición de la misma), el
    /// cambio se hace con la transición configurada.
    pub fn set_scene(&self, scene: &Scene) {
        let next = Arc::new(scene.clone());
        {
            let mut current = self.inner.scene.lock();
            if current.id != next.id {
                let settings = *self.inner.transition.lock();
                let duration = settings.duration();
                *self.inner.active_transition.lock() = (!duration.is_zero()).then(|| Transition {
                    from: current.clone(),
                    start: Instant::now(),
                    duration,
                    kind: settings.kind,
                });
            }
            *current = next;
        }
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        self.inner.sync_captures();
    }

    /// Todas las escenas. En directo, sus pantallas, ventanas y cámaras siguen
    /// abiertas (ver `standby_captures`); se aplica en el siguiente `set_scene`.
    pub fn set_scenes(&self, scenes: &[Scene]) {
        let vertical = self.inner.vertical.lock().is_some();
        *self.inner.standby.lock() = standby_captures(scenes, vertical);
    }

    /// Editar una fuente de texto no cambia las capturas, ni las visibles ni
    /// las que siguen abiertas en espera. Si cambió el tipo, hace falta sincronizar.
    pub fn update_text_source(&self, scene_id: u64, source: &Source) -> bool {
        let text = |s: &Source| matches!(s.kind, SourceKind::Text { .. } | SourceKind::Ticker(_));
        if !text(source) { return false; }
        let mut scene = self.inner.scene.lock();
        if scene.id != scene_id { return false; }
        let Some(index) = scene.sources.iter().position(|s| s.id == source.id && text(s)) else { return false };
        Arc::make_mut(&mut scene).sources[index].clone_from(source);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        true
    }

    /// Un arrastre sólo cambia la geometría. Los lectores conservan su escena
    /// y varios movimientos entre dos fotogramas pueden editar la misma copia.
    pub fn set_source_geometry(&self, id: u64, canvas: Canvas, rect: crate::config::Rect, crop: crate::config::Crop) {
        let mut scene = self.inner.scene.lock();
        if let Some(source) = Arc::make_mut(&mut scene).sources.iter_mut().find(|s| s.id == id) {
            source.set_geometry(canvas, rect, crop);
        }
    }

    /// Oculta (o deja de ocultar) los avisos de macOS en las capturas de pantalla
    /// y del audio del sistema. Las que están en marcha se reabren al momento.
    pub fn set_hide_notifications(&self, on: bool) {
        super::devices::set_hide_notifications(on);
    }

    pub fn set_transition(&self, transition: TransitionSettings) {
        *self.inner.transition.lock() = transition;
    }

    /// ¿Hay una transición en curso? (Para pruebas e interfaz.)
    pub fn in_transition(&self) -> bool {
        self.inner.active_transition.lock().is_some()
    }

    /// Cambia resolución/fps. Se ignora el tamaño mientras hay una sesión activa.
    pub fn set_video(&self, video: &VideoSettings) {
        let live = self.inner.outputs.has_session() || self.is_streaming() || self.is_recording();
        let mut current = self.inner.video.lock();
        let mut next = video.clone();
        if live {
            next.width = current.width;
            next.height = current.height;
            next.fps = current.fps;
        }
        let restart_captures = (current.width, current.height, current.fps) != (next.width, next.height, next.fps);
        *current = next;
        drop(current);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        if restart_captures {
            let old: Vec<_> = self.inner.captures.lock().drain().map(|(_, v)| v).collect();
            if !old.is_empty() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            self.inner.sync_captures();
        }
    }

    /// Activa (con su tamaño) o desactiva el lienzo vertical. Mientras se emite
    /// en vertical, el tamaño no cambia.
    pub fn set_vertical(&self, size: Option<(u32, u32)>) {
        if self.inner.outputs.uses_vertical() {
            return;
        }
        if self.inner.set_vertical_size(size) {
            self.inner.scene_version.fetch_add(1, Ordering::Release);
            self.inner.sync_captures();
        }
    }

    /// Lienzos que se ven en el preview (al menos uno; sin ninguno, el principal).
    pub fn set_preview_canvases(&self, canvases: &[Canvas]) {
        let mut wanted = [false; 2];
        for canvas in canvases {
            wanted[ix(*canvas)] = true;
        }
        if wanted == [false; 2] {
            wanted[ix(Canvas::Main)] = true;
        }
        let mut current = self.inner.preview_canvases.lock();
        *current = wanted;
    }

    /// Cierra y vuelve a abrir la captura de una fuente (recargar una página).
    pub fn restart_capture(&self, kind: &SourceKind) {
        if let Some(key) = CaptureKey::for_source(kind) {
            if let Some(removed) = self.inner.captures.lock().remove(&key) {
                platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
            }
            self.inner.sync_captures();
        }
    }

    pub fn apply_audio(&self, audio: &AudioSettings) {
        let mixer = &self.inner.mixer;
        mixer.mic.set_volume(audio.mic_volume);
        mixer.mic.set_muted(audio.mic_muted);
        mixer.mic.set_voice_processing(audio.voice_processing);
        mixer.system.set_volume(audio.system_volume);
        mixer.system.set_muted(audio.system_muted);
        let mut sessions = self.inner.audio_sessions.lock();
        // Micrófono
        let want_mic = audio.mic_enabled.then(|| audio.mic_device.clone());
        let have_mic = sessions.mic.as_ref().map(|(device, _)| device.clone());
        if want_mic != have_mic {
            if let Some((_, old)) = sessions.mic.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.mic.clear();
            if let Some(device) = want_mic {
                let session = super::start_mic(device.as_deref(), mixer.mic.clone(), &self.inner.consuming);
                sessions.mic = Some((device, session));
            }
        }
        // Audio del sistema
        if audio.system_enabled != sessions.system.is_some() {
            if let Some(old) = sessions.system.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.system.clear();
            if audio.system_enabled {
                sessions.system = Some(super::start_system_audio(mixer.system.clone(), &self.inner.consuming));
            }
        }
    }

    /// Reabre el micrófono y las cámaras cuando su dispositivo deja de ser el
    /// adecuado o deja de funcionar (ver `AvCapture::needs_restart`): sigue al
    /// micro elegido cuando se enchufa, vuelve al predeterminado si se
    /// desenchufa y recupera una cámara que se desconecta, se para o se cuelga.
    /// En directo no cambia al nuevo predeterminado del sistema mientras el
    /// abierto funcione. Las consultas a CoreAudio/AVFoundation se hacen fuera
    /// de los cerrojos del motor para no frenar el compositor ni la interfaz.
    pub fn check_audio_devices(&self, refresh: bool) {
        use super::devices::AvCapture;
        let follow_default = !(self.is_streaming() || self.is_recording());
        let mixer = &self.inner.mixer;
        let mic_snapshot = self.inner.audio_sessions.lock().mic.clone();
        if let Some((device, session)) = mic_snapshot
            && session.downcast_ref::<AvCapture>().is_some_and(|c| c.needs_restart(follow_default, refresh))
        {
            let mut sessions = self.inner.audio_sessions.lock();
            if sessions.mic.as_ref().is_some_and(|(_, cur)| Arc::ptr_eq(cur, &session)) {
                log::info!("Reabriendo el micrófono ({})", device.as_deref().unwrap_or("predeterminado del sistema"));
                let old = sessions.mic.take();
                mixer.mic.clear();
                let fresh = super::start_mic(device.as_deref(), mixer.mic.clone(), &self.inner.consuming);
                sessions.mic = Some((device, fresh));
                drop(sessions);
                if let Some((_, old)) = old {
                    platform::process::spawn_detached("midulive-close-capture", move || drop(old));
                }
            }
        }
        let cameras: Vec<(CaptureKey, Arc<dyn Any + Send + Sync>)> = self
            .inner
            .captures
            .lock()
            .iter()
            .filter(|(key, _)| matches!(key, CaptureKey::Camera(_)))
            .map(|(key, entry)| (key.clone(), entry._session.clone()))
            .collect();
        for (key, session) in cameras {
            if session.downcast_ref::<AvCapture>().is_some_and(|c| c.is_camera() && c.needs_restart(follow_default, refresh)) {
                log::info!("Reabriendo la cámara ({key:?})");
                self.inner.reopen_capture(&key);
            }
        }
    }

    /// Cómo está la imagen de cada fuente con captura de `scene` que se ve
    /// (para avisar antes de emitir).
    pub fn frame_health(&self, scene: &Scene) -> Vec<(u64, FrameHealth)> {
        let vertical = self.inner.vertical.lock().is_some();
        let captures = self.inner.captures.lock();
        scene
            .sources
            .iter()
            .filter(|s| shown(s, vertical))
            .filter_map(|source| {
                let key = CaptureKey::for_source(&source.kind)?;
                let health = match captures.get(&key).and_then(|entry| entry.slot.get()) {
                    None => FrameHealth::Missing,
                    // Una página puede ser transparente a propósito.
                    Some(_) if matches!(source.kind, SourceKind::Browser(_)) => FrameHealth::Ok,
                    Some(frame) if super::sys::is_black(&frame) => FrameHealth::Black,
                    Some(_) => FrameHealth::Ok,
                };
                Some((source.id, health))
            })
            .collect()
    }

    // ----- preview -----

    pub fn preview_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        self.inner.preview.lock()[ix(canvas)].clone()
    }

    pub fn set_preview_size(&self, canvas: Canvas, width: u32, height: u32) {
        let size = (width.clamp(64, 3840), height.clamp(64, 3840));
        let mut current = self.inner.preview_size.lock();
        current[ix(canvas)] = size;
    }

    /// La UI lo llama cada vez que dibuja el preview.
    pub fn preview_seen(&self) {
        let now = super::sys::now_ns();
        let prev = self.inner.preview_seen_ns.swap(now, Ordering::Relaxed);
        if now.saturating_sub(prev) >= PREVIEW_STALE_NS {
            self.inner.wake_compositor();
        }
    }

    /// ¿Se está pintando el preview (ventana visible)?
    pub fn preview_visible(&self) -> bool {
        super::sys::now_ns().saturating_sub(self.inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS
    }

    /// Dónde está el mensaje del chat en un lienzo (x, y, ancho, alto), si se ve.
    pub fn chat_rect(&self, canvas: Canvas) -> Option<(f32, f32, f32, f32)> {
        self.inner.chat_rects.lock()[ix(canvas)]
    }

    pub fn native_size(&self, source_id: u64) -> Option<(f32, f32)> {
        self.inner.native_sizes.lock().get(&source_id).copied()
    }

    pub fn shutdown(&self) {
        // Impide que un arranque en cola se instale tras el cierre. stop_stream
        // espera al que ya tenga el cerrojo de instalación, también al grabador.
        self.inner.running.store(false, Ordering::Relaxed);
        self.inner.wake_compositor();
        self.stop_stream();
        self.stop_record();
        self.inner.mixer.shutdown();
        self.inner.captures.lock().clear();
        *self.inner.capture_slots.lock() = Arc::default();
        *self.inner.audio_sessions.lock() = AudioSessions::default();
    }
}

/// Suavizado de las transiciones (entra y sale despacio).
pub(super) fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
#[test]
fn text_edits_preserve_capture_slots_and_update_the_compositor() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let kind = SourceKind::Text { text: "Uno".into(), size: 48., rgb: 0xffffff };
    let mut source = Source::new("Texto", kind, (1920, 1080));
    cfg.scenes[0].sources.push(source.clone());
    let (engine, _preview) = Engine::new(&cfg);
    let slots = engine.inner.capture_slots.lock().clone();
    let version = engine.inner.scene_version.load(Ordering::Acquire);
    let id = cfg.scenes[0].id;
    if let SourceKind::Text { text, .. } = &mut source.kind { *text = "Dos".into(); }
    assert!(engine.update_text_source(id, &source));
    assert_eq!(engine.inner.scene.lock().sources.last(), Some(&source));
    assert!(engine.inner.scene_version.load(Ordering::Acquire) > version);
    assert!(Arc::ptr_eq(&slots, &engine.inner.capture_slots.lock()));
    source.kind = SourceKind::Window { window_id: 1, title: String::new() };
    assert!(!engine.update_text_source(id, &source));
    engine.shutdown();
}

#[cfg(test)]
#[test]
fn live_keeps_captures_of_other_scenes_open() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.transition.duration_ms = 50;
    // Los id bajos pueden pertenecer a ventanas reales del sistema.
    const W1: u32 = u32::MAX - 2;
    const W2: u32 = u32::MAX - 1;
    const W3: u32 = u32::MAX;
    let window = |id| Source::new("Ventana", SourceKind::Window { window_id: id, title: String::new() }, (1920, 1080));
    let mut hidden = window(W3);
    hidden.visible = false;
    let mut other = Scene::new("Otra");
    other.sources = vec![window(W2), hidden, Source::new("Fondo", SourceKind::Color { rgb: 0 }, (1920, 1080))];
    cfg.scenes[0].sources.push(window(W1));
    cfg.scenes.push(other);
    let (engine, _preview) = Engine::new(&cfg);
    let open = || {
        let mut keys: Vec<_> = engine.inner.captures.lock().keys().cloned().collect();
        keys.sort_by_key(|k| format!("{k:?}"));
        keys
    };
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(W1)]);
    // En directo también la de la otra escena (no la oculta); al terminar se cierra.
    engine.inner.outputs.simulate_stream();
    engine.set_scenes(&cfg.scenes);
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(W1), CaptureKey::Window(W2)]);
    let standby = |id| engine.inner.captures.lock()[&CaptureKey::Window(id)].slot.standby.load(Ordering::Relaxed);
    assert!(!standby(W1) && standby(W2));
    engine.set_scene(&cfg.scenes[1]);
    assert_eq!(open(), [CaptureKey::Window(W1), CaptureKey::Window(W2)]);
    assert!(!standby(W2), "la nueva escena se acelera al entrar");
    engine.stop_stream();
    while engine.in_transition() {
        std::thread::sleep(Duration::from_millis(2));
    }
    engine.inner.sync_captures();
    assert_eq!(open(), [CaptureKey::Window(W2)]);
    engine.shutdown();
}
