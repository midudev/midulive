//! Reloj, visibilidad, composición de los lienzos y entrega de fotogramas.

use super::{CaptureSlot, CaptureSlots, Inner, drawable, ease, ix, outputs};
use crate::config::{Canvas, CountdownState, Mask, Rect, Scene, Source, SourceKind, TransitionKind, contain};
use crate::engine::capture::{CaptureKey, FrameSlot};
#[cfg(test)]
use crate::engine::capture::MaskedSlot;
use crate::engine::compositor::{Compositor, MetalResources, Target};
use crate::engine::gpu::Renderer;
use crate::engine::sys::PixelBuffer;
use crate::engine::video_encoder::FrameTick;
use objc2_core_video::{kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange};
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub(super) const PREVIEW_STALE_NS: u64 = 1_500_000_000;
const PREVIEW_POKE_NS: u64 = 700_000_000;

struct RenderInput {
    slot: CaptureSlot,
    generation: (u64, u64),
    size_only: bool,
    last_size: Option<(usize, usize)>,
}

impl Drop for RenderInput {
    fn drop(&mut self) {
        if !self.size_only {
            self.slot.raw.video_users.fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(mask) = &self.slot.mask {
            mask.release();
        }
    }
}

impl RenderInput {
    fn changed(&mut self) -> bool {
        let generation = self.slot.generation();
        if std::mem::replace(&mut self.generation, generation) == generation {
            return false;
        }
        if !self.size_only {
            return true;
        }
        // Aunque no aporte píxeles, el editor necesita el tamaño nativo para el recorte.
        let size = self.slot.frame().map(|s| (s.frame.width(), s.frame.height()));
        std::mem::replace(&mut self.last_size, size) != size
    }
}

/// Cámara o vídeo por encima de una pantalla o una ventana capturada: si la tapa
/// del todo, no hace falta capturarla al ritmo del lienzo.
struct Cover {
    index: usize,
    slot: Arc<FrameSlot>,
    /// Tamaño de su imagen, si ya tiene y es opaca.
    size: Option<(usize, usize)>,
    /// Lo que ocupa esa imagen en el lienzo.
    rect: Option<Rect>,
}

impl Cover {
    /// `None` si por `source` se ve siempre algo de lo que hay debajo.
    fn new(index: usize, source: &Source, slots: &CaptureSlots) -> Option<Self> {
        let effects = &source.effects;
        let solid = source.visible && source.w >= 1.0 && source.h >= 1.0 && source.opacity >= 1.0
            && !effects.remove_background && effects.mask == Mask::None && effects.border_width <= 0.0;
        if !solid || !matches!(source.kind, SourceKind::Camera { .. } | SourceKind::Video { .. }) {
            return None;
        }
        let slot = slots.get(&CaptureKey::for_source(&source.kind)?)?.raw.clone();
        let size = Self::opaque_size(&slot);
        let rect = size.map(|(w, h)| contain(source.rect(), source.crop.visible((w as f32, h as f32))).0);
        Some(Self { index, slot, size, rect })
    }

    fn opaque_size(slot: &FrameSlot) -> Option<(usize, usize)> {
        let frame = slot.get()?;
        // Sin alfa: lo que sale de una cámara y de casi cualquier vídeo.
        let nv12 = [kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange];
        nv12.contains(&frame.pixel_format()).then(|| (frame.width(), frame.height()))
    }

    /// ¿Tapa todo lo que se vería de `source` en un lienzo de `w` × `h`?
    fn hides(&self, source: &Source, (w, h): (f32, f32)) -> bool {
        // Menos de lo que separa el centro de un píxel de su borde.
        const ROUNDING: f32 = 0.01;
        let Some((x, y, cw, ch)) = self.rect else { return false };
        // La sombra sobresale de la fuente: hay que tapar el lienzo entero.
        let (left, top, right, bottom) = if source.effects.shadow {
            (0.0, 0.0, w, h)
        } else {
            (source.x.max(0.0), source.y.max(0.0), (source.x + source.w).min(w), (source.y + source.h).min(h))
        };
        x <= left + ROUNDING && y <= top + ROUNDING && x + cw >= right - ROUNDING && y + ch >= bottom - ROUNDING
    }
}

/// Entradas resueltas para una escena y un lienzo. Sólo las fuentes que se ven
/// invalidan el frame. Una fuente con máscara sigue la generación del par
/// (imagen, máscara) en cuanto Vision entrega su primer resultado.
struct RenderScene {
    original: Arc<Scene>,
    layout: Arc<Scene>,
    size: (u32, u32),
    frames: HashMap<usize, RenderInput>,
    covers: Vec<Cover>,
    /// Final (ms UNIX) y segundos visibles en la última comprobación.
    clocks: Vec<(u64, u64)>,
    /// Se ve un texto en movimiento: cambia en cada frame.
    moving: bool,
}

impl RenderScene {
    fn resolve(original: &Arc<Scene>, canvas: Canvas, size: (u32, u32), slots: &CaptureSlots) -> Self {
        let layout = match canvas {
            Canvas::Main => original.clone(),
            Canvas::Vertical => Arc::new(original.for_canvas(canvas)),
        };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let background = layout.sources.iter().rposition(|s| {
            s.visible && matches!(s.kind, SourceKind::Color { .. }) && s.opacity >= 1.0
                && s.x <= 0.0 && s.y <= 0.0 && s.x + s.w >= w && s.y + s.h >= h
        });
        let is_screen = |s: &Source| matches!(s.kind, SourceKind::Display { .. } | SourceKind::Window { .. });
        let covers: Vec<Cover> = match layout.sources.iter().position(|s| s.visible && is_screen(s)) {
            Some(lowest) => layout.sources.iter().enumerate().skip(lowest + 1)
                .filter_map(|(i, s)| Cover::new(i, s, slots))
                .collect(),
            None => Vec::new(),
        };
        let mut frames = HashMap::new();
        let mut clocks = Vec::new();
        let mut moving = false;
        for (i, source) in layout.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                continue;
            }
            let covered = background.is_some_and(|bg| i < bg)
                || (is_screen(source) && covers.iter().any(|cover| cover.index > i && cover.hides(source, (w, h))));
            let outside = source.x >= w || source.y >= h || source.x + source.w <= 0.0 || source.y + source.h <= 0.0;
            if let Some(key) = CaptureKey::for_source(&source.kind)
                && let Some(mut slot) = slots.get(&key).cloned()
            {
                let size_only = covered || (outside && !source.effects.shadow);
                if !size_only {
                    slot.raw.video_users.fetch_add(1, Ordering::Relaxed);
                }
                if size_only || !source.effects.remove_background {
                    slot.mask = None;
                } else if let Some(mask) = &slot.mask {
                    mask.acquire();
                }
                frames.insert(i, RenderInput { slot, generation: (0, 0), size_only, last_size: None });
            }
            if let SourceKind::Countdown(c) = &source.kind
                && let CountdownState::Running { ends_at_ms } = c.state
            {
                clocks.push((ends_at_ms, u64::MAX));
            }
            moving |= !covered && !outside && matches!(&source.kind, SourceKind::Ticker(ticker) if ticker.is_moving());
        }
        Self { original: original.clone(), layout, size, frames, covers, clocks, moving }
    }

    /// Ha llegado la primera imagen de lo que puede tapar una captura, o ha
    /// cambiado de tamaño: hay que volver a resolver la escena.
    fn stale(&self) -> bool {
        self.covers.iter().any(|cover| Cover::opaque_size(&cover.slot) != cover.size)
    }

    fn changed(&mut self, now_ms: u64) -> bool {
        let mut changed = self.moving;
        for input in self.frames.values_mut() {
            changed |= input.changed();
        }
        if !self.clocks.is_empty() {
            for (end, previous) in &mut self.clocks {
                let seconds = end.saturating_sub(now_ms).div_ceil(1000);
                changed |= std::mem::replace(previous, seconds) != seconds;
            }
        }
        changed
    }

    fn layers(&self, comp: &mut Compositor, now_ms: u64) -> Vec<crate::engine::compositor::Layer> {
        comp.compose_at(&self.layout, now_ms, |i| self.frames.get(&i)?.slot.frame())
    }
}

/// Encola todos los pases del lienzo en Metal (`commit`) sin bloquear la CPU aún.
fn submit_scene(
    comp: &mut Compositor,
    scene: &RenderScene,
    from: Option<(&RenderScene, f32, TransitionKind)>,
    now_ms: u64,
    target: Target,
    preview_size: Option<(u32, u32)>,
    twitch_only: bool,
) -> Option<(crate::engine::compositor::PendingRender, Option<Vec<crate::engine::compositor::Layer>>)> {
    // Las de un `compose` anterior ya no valen.
    comp.take_twitch_layers();
    let Some((from, t, kind)) = from else {
        let mut layers = scene.layers(comp, now_ms);
        on_top_in_preview(comp, target, &mut layers);
        if twitch_only {
            comp.append_live_alert(&mut layers);
        }
        let pending = comp
            .submit_frame(&layers, target, preview_size)
            .or_else(|| preview_size.and_then(|_| comp.submit_frame(&layers, target, None)))?;
        return Some((pending, Some(layers)));
    };
    let (mut first, mut second, opacity) = match kind {
        TransitionKind::FadeToBlack => {
            let (shown, opacity) = if t < 0.5 { (from, 1.0 - ease(t * 2.0)) } else { (scene, ease(t * 2.0 - 1.0)) };
            (shown.layers(comp, now_ms), None, opacity)
        }
        TransitionKind::Fade | TransitionKind::Cut => {
            (from.layers(comp, now_ms), Some(scene.layers(comp, now_ms)), ease(t))
        }
    };
    on_top_in_preview(comp, target, second.as_mut().unwrap_or(&mut first));
    let mut submit = |preview| comp.submit_transition(&first, second.as_deref(), opacity, target, preview);
    let pending = submit(preview_size).or_else(|| preview_size.and_then(|_| submit(None)))?;
    Some((pending, None))
}

/// En el preview sin emisión, lo que sólo va a Twitch se pinta encima de todo,
/// como en la copia para Twitch. En la salida de programa se queda en `comp`.
fn on_top_in_preview(comp: &mut Compositor, target: Target, layers: &mut Vec<crate::engine::compositor::Layer>) {
    if matches!(target, Target::Preview(..))
        && let Some(twitch) = comp.take_twitch_layers()
    {
        layers.extend(twitch.layers);
    }
}

/// La salida que se ve en el preview: la que lleva lo de Twitch, si la hay.
fn shown_output<'a>(twitch: &'a Option<(PixelBuffer, bool)>, out: &'a Option<PixelBuffer>) -> Option<&'a PixelBuffer> {
    twitch.as_ref().map(|(frame, _)| frame).or(out.as_ref())
}

/// Reparte 30 actualizaciones en la rejilla del programa, también a 50 Hz.
fn preview_tick(index: u64, fps: u32) -> bool {
    fps <= 30 || (index % u64::from(fps)) * 30 % u64::from(fps) < 30
}

fn lcm(a: u64, b: u64) -> u64 {
    fn gcd(a: u64, b: u64) -> u64 { if b == 0 { a } else { gcd(b, a % b) } }
    (a / gcd(a, b).max(1)).saturating_mul(b)
}

fn time_stage<T>(enabled: bool, elapsed: &mut Duration, work: impl FnOnce() -> T) -> T {
    let Some(start) = enabled.then(Instant::now) else { return work() };
    let result = work();
    *elapsed += start.elapsed();
    result
}

/// Indica a macOS que la sesión tiene plazos de audio/vídeo también cuando
/// la ventana pasa al fondo. Impide el reposo por inactividad mientras haya
/// codificación; la pantalla puede apagarse y el token se libera al parar.
/// Con una pantalla o ventana capturada en directo, impide también que se
/// apague la pantalla: apagada, la captura se queda en negro o congelada (y
/// muchos monitores externos se desconectan y paran la captura).
struct LiveActivity {
    _activity: platform::process::Activity,
    keeps_display: bool,
}

impl LiveActivity {
    fn start(keep_display: bool) -> Self {
        use objc2_foundation::{NSActivityOptions, ns_string};
        let mut options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
        if keep_display {
            options |= NSActivityOptions::IdleDisplaySleepDisabled;
        }
        let activity = platform::process::Activity::begin(options, ns_string!("Grabación o transmisión en curso"));
        Self { _activity: activity, keeps_display: keep_display }
    }
}

fn wait_wake(wake: &(Mutex<u64>, Condvar), seen: &mut u64, timeout: Duration) {
    let mut seq = wake.0.lock();
    if *seq == *seen {
        wake.1.wait_for(&mut seq, timeout);
    }
    *seen = *seq;
}

pub(super) fn compositor_loop(
    weak: Weak<Inner>,
    wake: Arc<(Mutex<u64>, Condvar)>,
    adapt_tx: crossbeam_channel::Sender<()>,
) {
    // Cada frame tiene plazo: sin QoS interactiva el `sleep` hasta el siguiente
    // tick despierta ~2 ms tarde por la holgura de temporizadores de macOS.
    platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
    let mut wake_seen;
    // Prepara los pipelines una vez, antes de poner en marcha el reloj.
    // El vertical comparte Metal y sólo reserva sus buffers cuando se usa.
    let metal = loop {
        wake_seen = *wake.0.lock();
        let Some(inner) = weak.upgrade() else { return };
        if !inner.running.load(Ordering::Relaxed) {
            return;
        }
        if let Some(metal) = objc2::rc::autoreleasepool(|_| MetalResources::prepare()) {
            break metal;
        }
        *inner.renderer.lock() = Renderer::Failed;
        drop(inner);
        wait_wake(&wake, &mut wake_seen, Duration::from_millis(500));
    };
    let mut comps = [Compositor::new(metal.clone()), Compositor::new(metal)];
    let [main_comp, vertical_comp] = &mut comps;
    vertical_comp.share_images(main_comp);
    if let Some(inner) = weak.upgrade() {
        *inner.renderer.lock() = comps[0].renderer();
    }
    let mut outputs: [Option<PixelBuffer>; 2] = [None, None];
    // La salida con las capas que sólo van a Twitch encima, y si es sólo para el
    // preview (una prueba). Sin alerta a la vista, `None`.
    let mut twitch_outputs: [Option<(PixelBuffer, bool)>; 2] = [None, None];
    let mut next = Instant::now();
    let mut last_started = None;
    let mut live_activity = None;
    let mut previous_tick = None;
    let mut frame_index = 0u64;
    let mut last_version = 0u64;
    let mut last_slots = Arc::<CaptureSlots>::default();
    let mut scenes: [Option<RenderScene>; 2] = [None, None];
    let mut outgoing: [Option<RenderScene>; 2] = [None, None];
    let mut was_live = [false; 2];
    let mut last_twitch = [(false, false); 2];
    let mut preview_dirty = [false; 2];
    let mut was_preview = [false; 2];
    let mut last_preview_size = [(0, 0); 2];
    let mut last_poke_ns = 0u64;
    let mut fps_window = Instant::now();
    let mut fps_frames = 0u32;
    let mut next_adapt = Instant::now();
    let mut relay = crate::engine::compositor::Relay::default();
    let profile = crate::engine::frame_timings_enabled();

    loop {
        wake_seen = *wake.0.lock();
        let Some(inner) = weak.upgrade() else { break };
        if !inner.running.load(Ordering::Relaxed) {
            break;
        }
        let begin = profile.then(Instant::now);
        let video = inner.video.lock().clone();
        let vertical = *inner.vertical.lock();
        let session = inner.render_session.lock().clone();
        let live = session.as_ref().map_or(&[None, None], |s| &s.encoders);
        let started = session.as_ref().map(|s| s.started);
        let any_live = live.iter().any(Option::is_some);
        let keep_display = any_live
            && last_slots.iter().any(|(key, _)| matches!(key, CaptureKey::Display { .. } | CaptureKey::Window(_)));
        if any_live != live_activity.is_some()
            || live_activity.as_ref().is_some_and(|a: &LiveActivity| a.keeps_display != keep_display)
        {
            // La nueva antes de soltar la anterior: el sistema no ve un hueco.
            let next = objc2::rc::autoreleasepool(|_| any_live.then(|| LiveActivity::start(keep_display)));
            live_activity = next;
        }
        let now_ns = crate::engine::sys::now_ns();
        let preview_enabled =
            now_ns.saturating_sub(inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS;
        if !preview_enabled && now_ns.saturating_sub(last_poke_ns) >= PREVIEW_POKE_NS {
            // Nadie está pintando el preview. Se avisa de vez en cuando: si la ventana
            // vuelve a ser visible, pintará, marcará `preview_seen` y se reanuda.
            last_poke_ns = now_ns;
            let _ = inner.preview_tx.try_send(());
        }
        inner.consuming.store(any_live || preview_enabled, Ordering::Relaxed);

        if !any_live && !preview_enabled {
            // Nada que renderizar: ventana oculta y sin emisión.
            if was_live.contains(&true) || was_preview.contains(&true) {
                outputs = [None, None];
                twitch_outputs = [None, None];
                *inner.preview.lock() = [None, None];
                comps[0].clear_images();
                scenes = [None, None];
                outgoing = [None, None];
                last_slots = Arc::default();
                for comp in &mut comps {
                    comp.release_unused_pools(false, false);
                }
            }
            was_preview = [false; 2];
            was_live = [false; 2];
            drop(inner);
            wait_wake(&wake, &mut wake_seen, Duration::from_millis(100));
            next = Instant::now();
            previous_tick = None;
            continue;
        }

        let fps = if any_live || !video.eco_preview { video.fps } else { video.fps.min(30) }.max(1);
        let interval = Duration::from_nanos(1_000_000_000 / fps as u64);
        let now = Instant::now();
        if started.is_some() && started != last_started {
            next = now;
            previous_tick = None;
            frame_index = 0;
            fps_window = now;
            fps_frames = 0;
        }
        last_started = started;
        if next > now {
            drop((inner, session));
            wait_wake(&wake, &mut wake_seen, next - now);
            continue;
        }
        let (index, tick, following) = crate::engine::sys::video_ticks(now, fps);
        next = following;
        if started.is_some_and(|start| tick < start) {
            continue;
        }
        let skipped = match previous_tick.replace((fps, index)) {
            Some((old_fps, last)) if old_fps == fps => index.saturating_sub(last + 1),
            _ => 0,
        };
        if skipped > 0 && let Some(session) = &session {
            session.composition.skipped.fetch_add(skipped, Ordering::Relaxed);
        }
        frame_index += skipped;

        let (transition, transition_ended) = inner.transition_progress();
        if transition_ended {
            // Ya no hacen falta las capturas de la escena saliente.
            inner.sync_captures();
        }
        let version = inner.scene_version.load(Ordering::Acquire);
        let scene = inner.scene.lock().clone();
        let slots = inner.capture_slots.lock().clone();
        let slots_changed = !Arc::ptr_eq(&last_slots, &slots);
        last_slots = slots;
        for (key, slot) in last_slots.iter() {
            if !matches!(key, CaptureKey::Browser(_)) {
                slot.raw.present_through(tick + interval / 2);
            }
        }
        // El vertical sólo se puede ver si existe; si no queda ninguno, el principal.
        let mut preview_target = *inner.preview_canvases.lock();
        preview_target[ix(Canvas::Vertical)] &= vertical.is_some() || live[1].is_some();
        if preview_target == [false; 2] {
            preview_target[ix(Canvas::Main)] = true;
        }
        let preview_target = preview_target.map(|wanted| wanted && preview_enabled);
        let is_live = live.each_ref().map(Option::is_some);
        // Un mensaje destacado o una alerta nuevos salen cuando otro hilo ha dibujado sus tarjetas.
        let settings_changed = version != last_version || relay.due(&comps[0], tick);
        last_version = version;
        comps.iter_mut().for_each(|comp| comp.set_clock(tick));
        if settings_changed || transition_ended || was_live != is_live || was_preview != preview_target {
            let mut keep = HashMap::new();
            let sources = scene.sources.iter().chain(transition.iter().flat_map(|(from, _, _)| from.sources.iter()));
            for source in sources {
                let rasterized = matches!(source.kind, SourceKind::Image { .. } | SourceKind::Text { .. }
                    | SourceKind::Chat(_) | SourceKind::ChatFeed(_) | SourceKind::Countdown(_) | SourceKind::Ticker(_)
                    | SourceKind::TwitchAlerts(_));
                let visible = ((is_live[0] || preview_target[0]) && drawable(source, Canvas::Main))
                    || ((is_live[1] || preview_target[1]) && drawable(source, Canvas::Vertical));
                *keep.entry(source.id).or_default() |= rasterized && visible;
            }
            let wanted = (inner.chat_highlight.lock().clone(), inner.twitch_alert.lock().clone());
            let (chat, alert) = relay.next(&comps[0], wanted, tick, || {
                let used = Canvas::ALL.into_iter().filter(|canvas| is_live[ix(*canvas)] || preview_target[ix(*canvas)]);
                let shown = [Some(&scene), transition.as_ref().map(|(from, _, _)| from)];
                used.flat_map(|canvas| shown.into_iter().flatten().map(move |scene| scene.for_canvas(canvas))).collect()
            });
            for comp in &mut comps {
                comp.retain_sources(&keep, chat.clone());
                comp.set_twitch_alert(alert.clone());
            }
        }
        comps[0].poll_images();
        comps[0].trim_hidden(tick);
        let chat_messages = inner.chat_messages.lock().clone();
        let feeds_changed = comps.each_mut().map(|comp| comp.update_feeds(&chat_messages, any_live));
        let preview_size = *inner.preview_size.lock();
        let mut new_preview: [Option<PixelBuffer>; 2] = [None, None];

        let mut program = Duration::ZERO;
        let mut preview = Duration::ZERO;
        let mut submit = Duration::ZERO;

        // Sin este pool, los objetos autoliberados de CoreImage (y con ellos los
        // frames que referencian) se acumularían para siempre en este hilo.
        objc2::rc::autoreleasepool(|_| {
            let wall_ms = crate::config::now_ms();
            enum Submitted {
                None,
                Program {
                    /// `None`: no se pudo enviar (cuenta como composición fallida).
                    pending: Option<crate::engine::compositor::PendingRender>,
                    fallback_layers: Option<Vec<crate::engine::compositor::Layer>>,
                    wants_preview: bool,
                },
                PreviewOnly(crate::engine::compositor::PendingRender),
            }
            let mut submitted: [Submitted; 2] = [Submitted::None, Submitted::None];

            // Fase 1: preparar y enviar (`commit`) ambos lienzos a Metal sin esperar,
            // de modo que la GPU encadene el vertical detrás del principal sin huecos.
            for canvas in Canvas::ALL {
                let i = ix(canvas);
                let encoder = &live[i];
                let wants_preview = preview_target[i];
                if was_live[i] != is_live[i] || was_preview[i] != wants_preview {
                    comps[i].release_unused_pools(is_live[i], wants_preview);
                }
                if encoder.is_none() && !wants_preview {
                    outputs[i] = None;
                    twitch_outputs[i] = None;
                    scenes[i] = None;
                    outgoing[i] = None;
                    continue;
                }
                let size = match (encoder, canvas) {
                    (Some((_, size)), _) => *size,
                    (None, Canvas::Main) => (video.width, video.height),
                    (None, Canvas::Vertical) => match vertical {
                        Some(size) => size,
                        None => continue,
                    },
                };
                let comp = &mut comps[i];
                comp.set_canvas(size.0, size.1);
                let refresh = slots_changed
                    || scenes[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, &scene) || s.stale());
                if refresh {
                    scenes[i] = Some(RenderScene::resolve(&scene, canvas, size, &last_slots));
                }
                let shown = scenes[i].as_mut().unwrap();
                let inputs_changed = shown.changed(wall_ms);
                let from = transition.as_ref().map(|(from, t, kind)| {
                    if slots_changed
                        || outgoing[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, from) || s.stale())
                    {
                        outgoing[i] = Some(RenderScene::resolve(from, canvas, size, &last_slots));
                    }
                    (outgoing[i].as_ref().unwrap(), *t, *kind)
                });
                // Una grabación o un destino nuevo puede requerir una copia
                // limpia aunque la escena y sus píxeles sigan iguales.
                let routing = encoder.as_ref().map_or((false, false), |(encoders, _)| {
                    (encoders.iter().any(|e| e.2), !encoders.is_empty() && encoders.iter().all(|e| e.2))
                });
                let twitch_only = routing.1 && from.is_none();
                let routing_changed = std::mem::replace(&mut last_twitch[i], routing) != routing;
                let rerender = routing_changed || inputs_changed || refresh || settings_changed || transition_ended || from.is_some()
                    || was_live[i] != is_live[i] || (encoder.is_some() && outputs[i].is_none())
                    || comp.has_fresh_images()
                    || comp.animating() || comp.needs_chat_settle() || feeds_changed[i];
                let preview_changed = wants_preview && (!was_preview[i] || preview_size[i] != last_preview_size[i]);
                // No perder el último cambio si llegó entre dos ticks del
                // preview y la escena se queda quieta (también en vertical).
                preview_dirty[i] = wants_preview && (preview_dirty[i] || rerender || preview_changed);
                let wants_preview = preview_dirty[i] && (preview_changed || !video.eco_preview || preview_tick(frame_index, fps));
                let variant = wants_preview && comp.needs_alert_variant(twitch_only);
                let rerender = rerender || variant;
                if (rerender && encoder.is_some()) || wants_preview {
                    if encoder.is_some() {
                        if rerender {
                            // VT retiene los frames en vuelo. Suelta nuestra referencia antes de
                            // pedir otro IOSurface para que el pool pueda volver a usarlo.
                            outputs[i] = None;
                            twitch_outputs[i] = None;
                            // Con una alerta de Twitch, el preview sale de la copia que la lleva.
                            let scaled = (wants_preview && !variant).then_some(preview_size[i]);
                            let enqueued = time_stage(profile, &mut program, || {
                                submit_scene(comp, shown, from, wall_ms, Target::Program, scaled, twitch_only)
                            });
                            let (pending, fallback_layers) = match enqueued {
                                Some((pending, layers)) => (Some(pending), layers),
                                None => (None, None),
                            };
                            submitted[i] = Submitted::Program { pending, fallback_layers, wants_preview };
                        } else if wants_preview && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            if crate::engine::compositor::direct_preview(out, w, h) {
                                new_preview[i] = Some(out.clone());
                                continue;
                            }
                            let layer = comp.full_layer(out.clone(), 1.0);
                            if let Some(pending) = time_stage(profile, &mut preview, || {
                                comp.submit_frame(&[layer], Target::Preview(w, h), None)
                            }) {
                                submitted[i] = Submitted::PreviewOnly(pending);
                            }
                        }
                    } else {
                        outputs[i] = None;
                        twitch_outputs[i] = None;
                        let target = Target::Preview(preview_size[i].0, preview_size[i].1);
                        if let Some((pending, layers)) = time_stage(profile, &mut preview, || {
                            submit_scene(comp, shown, from, wall_ms, target, None, false)
                        }) {
                            if let Some(layers) = layers {
                                comp.recycle_layers(layers);
                            }
                            submitted[i] = Submitted::PreviewOnly(pending);
                        }
                    }
                }
            }

            // Los GOP empiezan en ticks que reciben todos los codificadores de
            // ambos lienzos (mcm de sus divisores): las calidades de Twitch
            // pueden repartirse entre los dos.
            let align = live.iter().flatten().flat_map(|(encoders, _)| encoders)
                .fold(1u64, |acc, (_, d, _)| lcm(acc, u64::from((*d).max(1))));
            // Fase 2: esperar la finalización en GPU y enviar las salidas a VideoToolbox.
            for (canvas, sub) in Canvas::ALL.into_iter().zip(submitted) {
                let i = ix(canvas);
                let encoder = &live[i];
                let comp = &mut comps[i];
                match sub {
                    Submitted::None => {}
                    Submitted::Program { pending, fallback_layers, wants_preview } => {
                        let completed = pending
                            .and_then(|pending| time_stage(profile, &mut program, || comp.complete_render(pending)))
                            .or_else(|| {
                                fallback_layers.as_deref().and_then(|layers| {
                                    time_stage(profile, &mut program, || {
                                        comp.render(layers, Target::Program).map(|f| (f, None))
                                    })
                                })
                            });
                        if let Some(layers) = fallback_layers {
                            comp.recycle_layers(layers);
                        }
                        if let Some((output, scaled)) = completed {
                            outputs[i] = Some(output);
                            new_preview[i] = scaled;
                        } else if let Some(session) = &session {
                            let render_failures = session.composition.failed.fetch_add(1, Ordering::Relaxed) + 1;
                            if render_failures.is_power_of_two() {
                                log::warn!("La composición del lienzo {canvas:?} falló ({render_failures} veces)");
                            }
                        }
                        // Lo que sólo va a Twitch, encima de la salida común y en otro
                        // buffer: los demás destinos y la grabación no lo reciben.
                        let twitch = comp.take_twitch_layers();
                        let for_twitch = encoder.as_ref().is_some_and(|(encoders, _)| encoders.iter().any(|e| e.2));
                        if let (Some(twitch), Some(out)) = (twitch, &outputs[i])
                            && (wants_preview || (for_twitch && !twitch.preview_only))
                        {
                            let mut layers = twitch.layers;
                            layers.insert(0, comp.full_layer(out.clone(), 1.0));
                            let scaled = wants_preview.then_some(preview_size[i]);
                            let variant = time_stage(profile, &mut program, || {
                                comp.render_frame(&layers, Target::Program, scaled)
                            });
                            comp.recycle_alert_layers(layers);
                            if let Some((variant, scaled)) = variant {
                                twitch_outputs[i] = Some((variant, twitch.preview_only));
                                new_preview[i] = scaled.or(new_preview[i].take());
                            }
                        }
                        if wants_preview && new_preview[i].is_none() && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            new_preview[i] = time_stage(profile, &mut preview, || comp.render_preview_from_output(out, w, h));
                        }
                    }
                    Submitted::PreviewOnly(pending) => {
                        new_preview[i] = time_stage(profile, &mut preview, || {
                            comp.complete_render(pending).map(|(frame, _)| frame)
                        });
                    }
                }
                if let (Some((encoders, _)), Some(out), Some(started)) = (encoder, &outputs[i], started) {
                    let pts = tick.saturating_duration_since(started).as_millis() as u64;
                    let tick = FrameTick { index: frame_index, fps, align };
                    let twitch = match &twitch_outputs[i] {
                        Some((variant, false)) => variant,
                        _ => out,
                    };
                    time_stage(profile, &mut submit, || {
                        for (encoder, divisor, for_twitch) in encoders {
                            let divisor = (*divisor).max(1) as u64;
                            if frame_index % divisor == 0 {
                                let frame = if *for_twitch { twitch } else { out };
                                encoder.encode_at(frame, pts, 1000 * divisor / fps as u64, tick);
                            }
                        }
                    });
                }
            }
        });

        if transition_ended {
            for comp in &comps {
                comp.finish_transition();
            }
        }
        for (dirty, updated) in preview_dirty.iter_mut().zip(&new_preview) {
            if updated.is_some() {
                *dirty = false;
            }
        }
        let preview_removed = [0, 1].map(|i| was_preview[i] && !preview_target[i]);
        last_preview_size = preview_size;
        was_preview = preview_target;
        was_live = is_live;
        if transition.is_none() {
            outgoing = [None, None];
        }
        *inner.chat_rects.lock() = comps.each_ref().map(|comp| comp.chat_rect);
        let sizes_changed = comps.each_mut().map(Compositor::take_sizes_changed);
        if sizes_changed.contains(&true) {
            let mut merged: HashMap<u64, (f32, f32)> = HashMap::new();
            for comp in comps.iter().rev() {
                merged.extend(comp.native_sizes.iter().map(|(k, v)| (*k, *v)));
            }
            let mut sizes = inner.native_sizes.lock();
            if *sizes != merged {
                *sizes = merged;
            }
        }
        if preview_removed.contains(&true) || new_preview.iter().any(Option::is_some) {
            let mut stored = inner.preview.lock();
            for ((slot, preview), removed) in stored.iter_mut().zip(new_preview).zip(preview_removed) {
                if removed || preview.is_some() {
                    *slot = preview;
                }
            }
            drop(stored);
            let _ = inner.preview_tx.try_send(());
        }

        frame_index += 1;
        fps_frames += 1;
        let elapsed = fps_window.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let fps_now = fps_frames as f32 / elapsed.as_secs_f32();
            inner.render_fps_x100.store((fps_now * 100.0) as u32, Ordering::Relaxed);
            fps_window = Instant::now();
            fps_frames = 0;
        }
        let now = Instant::now();
        if any_live && now >= next_adapt {
            next_adapt = now + outputs::ADAPT_INTERVAL;
            let _ = adapt_tx.try_send(());
        }
        if let Some(begin) = begin {
            let end = Instant::now();
            let total = end.saturating_duration_since(begin);
            let other = total.saturating_sub(program).saturating_sub(preview).saturating_sub(submit);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            log::info!(
                "frame live={is_live:?} saltados={skipped} programa={:.2} preview={:.2} envío_vt={:.2} otros={:.2} total={:.2} margen={:.2} ms",
                ms(program),
                ms(preview),
                ms(submit),
                ms(other),
                ms(total),
                ms(interval) - ms(end.saturating_duration_since(tick)),
            );
        }
    }
}

#[cfg(test)]
#[test]
fn eco_preview_follows_the_program_grid() {
    for fps in crate::config::FRAME_RATES {
        let ticks = (0..u64::from(fps)).filter(|&i| preview_tick(i, fps)).collect::<Vec<_>>();
        assert_eq!(ticks.len(), fps.min(30) as usize);
        assert!(ticks.windows(2).all(|pair| pair[1] - pair[0] <= 2));
    }
}

#[cfg(test)]
#[test]
fn masks_sleep_only_when_all_views_are_covered() {
    let size = (128, 72);
    let mut scene = Scene::new("Cámara");
    let mut camera = Source::new("Cámara", SourceKind::Camera { device_id: "1".into() }, size);
    camera.effects.remove_background = true;
    camera.set_layout(Canvas::Vertical, camera.layout(Canvas::Main));
    let mut cover = Source::new("Fondo", SourceKind::Color { rgb: 0 }, size);
    let mut hidden = cover.layout(Canvas::Main);
    hidden.visible = false;
    cover.set_layout(Canvas::Vertical, hidden);
    scene.sources.extend([camera, cover]);
    let mask = Arc::<MaskedSlot>::default();
    let slot = CaptureSlot { raw: Arc::default(), mask: Some(mask.clone()) };
    let slots = HashMap::from([(CaptureKey::Camera("1".into()), slot)]);
    let mut scene = Arc::new(scene);
    let covered = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    assert!(!mask.needed());
    let vertical = RenderScene::resolve(&scene, Canvas::Vertical, size, &slots);
    assert!(mask.needed());
    Arc::make_mut(&mut scene).sources.pop();
    let revealed = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    drop(vertical);
    assert!(mask.needed());
    drop(revealed);
    assert!(!mask.needed());
    drop(covered);
}

#[cfg(test)]
#[test]
fn a_visible_ticker_changes_every_frame() {
    let size = (128, 72);
    let ticker = |text: &str| SourceKind::Ticker(crate::config::Ticker { text: text.into(), ..Default::default() });
    let mut scene = Scene::new("Texto");
    scene.sources.push(Source::new("Texto", ticker("Hola"), size));
    let changes = |scene: &Scene| {
        let mut render = RenderScene::resolve(&Arc::new(scene.clone()), Canvas::Main, size, &CaptureSlots::default());
        render.changed(0) && render.changed(0)
    };
    assert!(changes(&scene));
    let mut covered = scene.clone();
    covered.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0 }, size));
    assert!(!changes(&covered), "tapado del todo");
    let mut hidden = scene.clone();
    hidden.sources[0].visible = false;
    assert!(!changes(&hidden));
    let mut outside = scene.clone();
    outside.sources[0].y = 500.0;
    assert!(!changes(&outside));
    scene.sources[0].kind = ticker(" ");
    assert!(!changes(&scene), "sin texto");
}

#[cfg(test)]
#[test]
fn only_visible_inputs_and_completed_masks_invalidate_each_canvas() {
    use crate::engine::sys::{BufferPool, ColorMatrix};
    use objc2_core_video::kCVPixelFormatType_32BGRA;

    let size = (1280, 720);
    let mut scene = Scene::new("Captura compartida");
    let mut raw = Source::new("Original", SourceKind::Window { window_id: 1, title: String::new() }, size);
    let mut masked = Source::new("Recortada", raw.kind.clone(), size);
    let mut hidden = raw.layout(Canvas::Main);
    hidden.visible = false;
    raw.set_layout(Canvas::Vertical, hidden);
    masked.effects.remove_background = true;
    masked.set_layout(Canvas::Vertical, masked.layout(Canvas::Main));
    masked.visible = false;
    scene.sources.extend([raw, masked]);
    let scene = Arc::new(scene);
    let raw = Arc::<FrameSlot>::default();
    let mask = Arc::<MaskedSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: Some(mask.clone()) })]);
    let mut main = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let mut vertical = RenderScene::resolve(&scene, Canvas::Vertical, size, &slots);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 2);
    let frame = BufferPool::new(16, 16, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    raw.publish(frame.clone());
    assert!(main.changed(0) && vertical.changed(0), "hasta la primera máscara ambos usan el original");
    assert!(!main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame.clone());
    assert!(!main.changed(0) && vertical.changed(0));
    raw.publish(frame.clone());
    assert!(main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame);
    assert!(!main.changed(0) && vertical.changed(0));
    drop(main);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 1);
    drop(vertical);
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 0);
}

#[cfg(test)]
#[test]
fn covered_capture_only_invalidates_on_resize_and_resumes_on_reveal() {
    use crate::engine::sys::{BufferPool, ColorMatrix};
    use objc2_core_video::kCVPixelFormatType_32BGRA;

    let size = (128, 72);
    let mut scene = Scene::new("Cartela sobre vídeo");
    scene.sources.push(Source::new("Vídeo", SourceKind::Window { window_id: 1, title: String::new() }, size));
    scene.sources.push(Source::new("Cartela", SourceKind::Color { rgb: 0 }, size));
    let raw = Arc::<FrameSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: None })]);
    let mut scene = Arc::new(scene);
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let frame = |w| BufferPool::new(w, 16, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 0);
    raw.publish(frame(16));
    assert!(render.changed(0));
    raw.publish(frame(16));
    assert!(!render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "el editor recibe los cambios de tamaño");
    Arc::make_mut(&mut scene).sources[1].opacity = 0.99;
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    assert!(render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "la transparencia vuelve a mostrar la captura");
    assert_eq!(raw.video_users.load(Ordering::Relaxed), 1);
}

#[cfg(test)]
#[test]
fn a_screen_behind_a_camera_is_captured_only_when_something_of_it_shows() {
    use crate::engine::sys::{BufferPool, ColorMatrix, PixelBuffer};
    use objc2_core_video::{kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange};

    let size = (1920, 1080);
    let frame = |w, h, format| -> PixelBuffer { BufferPool::new(w, h, format, ColorMatrix::Bt709).unwrap().next().unwrap() };
    let nv12 = |w, h| frame(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
    let mut scene = Scene::new("Cámara sobre pantalla");
    scene.sources.push(Source::new("Pantalla", SourceKind::Window { window_id: 1, title: String::new() }, size));
    scene.sources.push(Source::new("Cámara", SourceKind::Camera { device_id: "1".into() }, size));
    scene.sources[1].set_rect((0.0, 0.0, 1920.0, 1080.0));
    // ¿Se usan los píxeles de la pantalla con la cámara enseñando `image`?
    let used_in = |scene: &Scene, canvas: Canvas, size: (u32, u32), image: Option<PixelBuffer>| {
        let (screen, camera) = (Arc::<FrameSlot>::default(), Arc::<FrameSlot>::default());
        if let Some(image) = image {
            camera.publish(image);
        }
        let slots = HashMap::from([
            (CaptureKey::Window(1), CaptureSlot { raw: screen.clone(), mask: None }),
            (CaptureKey::Camera("1".into()), CaptureSlot { raw: camera.clone(), mask: None }),
        ]);
        let _render = RenderScene::resolve(&Arc::new(scene.clone()), canvas, size, &slots);
        assert!(!scene.sources[1].visible || camera.video_users.load(Ordering::Relaxed) == 1, "la cámara se ve siempre");
        screen.video_users.load(Ordering::Relaxed) == 1
    };
    let used = |scene: &Scene, image| used_in(scene, Canvas::Main, size, image);
    let full = || Some(nv12(1920, 1080));
    assert!(!used(&scene, full()), "tapada del todo");
    assert!(!used(&scene, Some(nv12(640, 360))), "la imagen se amplía hasta su rectángulo");
    assert!(used(&scene, None), "la cámara aún no da imagen");
    assert!(used(&scene, Some(frame(1920, 1080, kCVPixelFormatType_32BGRA))), "puede tener transparencia");
    assert!(used(&scene, Some(nv12(1440, 1080))), "una cámara 4:3 deja bandas a los lados");

    let with = |change: &dyn Fn(&mut Scene)| {
        let mut scene = scene.clone();
        change(&mut scene);
        scene
    };
    let reveals: [(&str, &dyn Fn(&mut Scene)); 9] = [
        ("translúcida", &|s| s.sources[1].opacity = 0.99),
        ("oculta", &|s| s.sources[1].visible = false),
        ("sin fondo", &|s| s.sources[1].effects.remove_background = true),
        ("redondeada", &|s| s.sources[1].effects.mask = Mask::Rounded),
        ("círculo", &|s| s.sources[1].effects.mask = Mask::Circle),
        ("con borde", &|s| s.sources[1].effects.border_width = 4.0),
        ("desplazada", &|s| s.sources[1].x = 1.0),
        ("recortada", &|s| s.sources[1].crop.left = 200.0),
        ("detrás", &|s| s.sources.swap(0, 1)),
    ];
    for (what, change) in reveals {
        assert!(used(&with(change), full()), "{what}");
    }
    // Sólo cuenta lo que se ve de la pantalla dentro del lienzo.
    let corner = with(&|s| {
        s.sources[0].set_rect((1500.0, 700.0, 900.0, 900.0));
        s.sources[1].set_rect((1280.0, 720.0, 640.0, 360.0));
    });
    assert!(used(&corner, full()), "asoman 20 px por arriba");
    let corner = with(&|s| {
        s.sources[0].set_rect((1500.0, 730.0, 900.0, 900.0));
        s.sources[1].set_rect((1280.0, 720.0, 640.0, 360.0));
    });
    assert!(!used(&corner, full()));
    let shadow = with(&|s| {
        s.sources[0].set_rect((1500.0, 730.0, 900.0, 900.0));
        s.sources[0].effects.shadow = true;
        s.sources[1].set_rect((1280.0, 720.0, 640.0, 360.0));
    });
    assert!(used(&shadow, full()), "su sombra asoma");
    // En el vertical decide su propia composición.
    let mut vertical = scene.clone();
    let mut layout = vertical.sources[0].layout(Canvas::Vertical);
    (layout.x, layout.y, layout.w, layout.h, layout.visible) = (0.0, 656.0, 1080.0, 608.0, true);
    vertical.sources[0].set_layout(Canvas::Vertical, layout);
    (layout.x, layout.y, layout.w, layout.h) = (-1150.0, 0.0, 3379.0, 1902.0);
    vertical.sources[1].set_layout(Canvas::Vertical, layout);
    assert!(!used_in(&vertical, Canvas::Vertical, (1080, 1920), full()));
    layout.y = 700.0;
    vertical.sources[1].set_layout(Canvas::Vertical, layout);
    assert!(used_in(&vertical, Canvas::Vertical, (1080, 1920), full()));
}

#[cfg(test)]
#[test]
fn a_covered_screen_is_checked_again_when_the_camera_image_changes_shape() {
    use crate::engine::sys::{BufferPool, ColorMatrix};
    use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;

    let size = (1280, 720);
    let frame = |w, h| {
        BufferPool::new(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709).unwrap().next().unwrap()
    };
    let mut scene = Scene::new("Cámara sobre pantalla");
    let camera = SourceKind::Camera { device_id: "1".into() };
    scene.sources.push(Source::new("Cámara al fondo", camera.clone(), size));
    scene.sources.push(Source::new("Pantalla", SourceKind::Window { window_id: 1, title: String::new() }, size));
    let slot = Arc::<FrameSlot>::default();
    let slots = HashMap::from([(CaptureKey::Camera("1".into()), CaptureSlot { raw: slot.clone(), mask: None })]);
    let below = RenderScene::resolve(&Arc::new(scene.clone()), Canvas::Main, size, &slots);
    slot.publish(frame(1280, 720));
    assert!(!below.stale(), "no tapa nada");
    scene.sources.push(Source::new("Cámara", camera, size));
    scene.sources[2].set_rect((0.0, 0.0, 1280.0, 720.0));
    let resolve = || RenderScene::resolve(&Arc::new(scene.clone()), Canvas::Main, size, &slots);
    let render = resolve();
    assert!(!render.stale());
    slot.publish(frame(1280, 720));
    assert!(!render.stale(), "mismo tamaño");
    slot.publish(frame(640, 480));
    assert!(render.stale());
    assert!(!resolve().stale());
}

#[cfg(test)]
#[test]
fn frame_grid_recovers_after_a_stall_without_losing_phase() {
    for fps in [24, 30, 60] {
        let (_, _, start) = crate::engine::sys::video_ticks(Instant::now(), fps);
        let (idx, current, next) = crate::engine::sys::video_ticks(start, fps);
        assert_eq!(current, start);
        assert_eq!(crate::engine::sys::video_ticks(next - Duration::from_nanos(1), fps).0, idx);
        let hour = Duration::from_secs(3600);
        assert_eq!(crate::engine::sys::video_ticks(start + hour, fps), (idx + 3600 * u64::from(fps), start + hour, next + hour));
    }
}
