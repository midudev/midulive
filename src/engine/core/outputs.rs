//! Sesión de salida compartida por los destinos, el audio y la grabación.

use super::{Engine, Inner, ix};
use crate::config::{Canvas, Config, Destination, EncoderKind, H264Profile, RateControl};
use crate::engine::audio::SAMPLE_RATE;
use crate::engine::enhanced::Interleaver;
use crate::engine::flv::{self, MediaPacket, StreamInfo};
use crate::engine::output::{BroadcastOptions, Broadcaster, Headers, OutputWorkers};
use crate::engine::recorder::{Recorder, Recording};
use crate::engine::video_encoder::{KeyframeNeed, KeyframeRequester, VideoEncoder, VideoEncoderConfig};
use crate::i18n::tr;
use anyhow::{Result, bail};
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

mod bitrate;
mod enhanced_session;
mod governor;
mod stats;

use bitrate::adapt_bitrate;
pub(super) use governor::ADAPT_INTERVAL;
use governor::Governor;
pub use stats::{DestStats, Stats};
pub(super) use stats::CpuSampler;
#[cfg(test)]
mod test_server;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use test_server::fake_server;

/// Las altas, bajas y recuperaciones comparten un cerrojo. El compositor
/// recibe una instantánea independiente y nunca espera a VideoToolbox.
#[derive(Default)]
pub(super) struct Outputs {
    changes: Mutex<()>,
    session: Mutex<Option<Session>>,
    workers: OutputWorkers,
    stream_started: Mutex<Option<Instant>>,
    record_started: Mutex<Option<Instant>>,
    last_record: Mutex<Option<Recording>>,
    enhanced: enhanced_session::Shared,
}

impl Outputs {
    pub(super) fn active(&self) -> bool {
        self.stream_started.lock().is_some() || self.record_started.lock().is_some()
    }

    pub(super) fn has_session(&self) -> bool {
        self.session.lock().is_some()
    }

    pub(super) fn uses_vertical(&self) -> bool {
        self.session.lock().as_ref().is_some_and(|s| {
            s.pipelines[1].is_some() || s.enhanced.as_ref().is_some_and(|e| e.uses_vertical())
        })
    }

    #[cfg(test)]
    pub(super) fn simulate_stream(&self) {
        *self.stream_started.lock() = Some(Instant::now());
    }
}

pub(super) fn start_controller(inner: &Arc<Inner>) -> crossbeam_channel::Sender<()> {
    // VideoToolbox puede tardar en aplicar un bitrate. El compositor sólo
    // avisa al hilo de control y nunca espera a que termine ese ajuste.
    let (adapt_tx, adapt_rx) = crossbeam_channel::bounded(1);
    let weak = Arc::downgrade(inner);
    std::thread::Builder::new()
        .name("midulive-bitrate".into())
        .spawn(move || {
            let mut next_revive = Instant::now();
            while adapt_rx.recv().is_ok() {
                let Some(inner) = weak.upgrade() else { break };
                let now = Instant::now();
                adapt_bitrate(&inner, now);
                if now >= next_revive {
                    next_revive = now + Duration::from_secs(1);
                    Engine { inner }.revive_enhanced();
                }
            }
        })
        .expect("spawn bitrate thread");
    adapt_tx
}

/// Cuenta los ticks perdidos una vez por sesión y los fallos por lienzo.
/// Se conserva cuando se añade o retira un destino o una grabación.
#[derive(Default)]
pub(super) struct CompositionLosses {
    pub(super) skipped: AtomicU64,
    pub(super) failed: AtomicU64,
}

/// Codificadores que alimenta cada lienzo, con cada cuántos frames y si son de
/// Twitch (reciben también las fuentes que sólo salen en Twitch), y el tamaño al
/// que se compone.
pub(super) type CanvasEncoders = [Option<(Vec<(Arc<VideoEncoder>, u32, bool)>, (u32, u32))>; 2];

/// Se publica al cambiar los codificadores. El hilo de composición sólo lee
/// esta instantánea mientras se prepara otra sesión de VideoToolbox.
pub(super) struct RenderSession {
    pub(super) encoders: CanvasEncoders,
    pub(super) started: Instant,
    pub(super) composition: Arc<CompositionLosses>,
}

/// Recibe los paquetes codificados de un lienzo y los reparte a directo y grabación.
#[derive(Default)]
struct Hub {
    interleaver: Option<Mutex<Interleaver>>,
    headers: Mutex<Headers>,
    broadcaster: RwLock<Option<Broadcaster>>,
    recorder: RwLock<Option<Recorder>>,
}

impl Hub {
    fn push(&self, pkt: &MediaPacket) {
        if let Some(interleaver) = &self.interleaver
            && pkt.kind != flv::PacketKind::Script
        {
            // Se conserva el orden también cuando AAC y VideoToolbox llaman desde hilos distintos.
            let mut interleaver = interleaver.lock();
            let late_video = |track| {
                if let Some(output) = self.broadcaster.read().as_ref() {
                    output.late_video(track);
                }
            };
            interleaver.push_with(pkt.clone(), Instant::now(), late_video, |ready| self.forward(&ready));
        } else {
            self.forward(pkt);
        }
    }

    fn forward(&self, pkt: &MediaPacket) {
        if pkt.header {
            self.headers.lock().update(pkt);
        }
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.push(pkt);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            r.push(pkt);
        }
    }

    fn idle(&self) -> bool {
        self.broadcaster.read().is_none() && self.recorder.read().is_none()
    }

    /// Tras instalar un reparto o una grabación con una copia de las cabeceras:
    /// le pasa las que llegaron entre la copia y la instalación. Sin esto, un
    /// destino o un MP4 podían quedarse sin la del vídeo para siempre.
    fn sync_headers(&self) {
        // Copia fuera del cerrojo: `connect_regular` toma los dos al revés.
        let headers = self.headers.lock().clone();
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.adopt_headers(&headers);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            // La grabación conserva la primera cabecera de cada tipo e ignora las repetidas.
            for pkt in headers.video.iter().chain(&headers.audio) {
                r.push(pkt);
            }
        }
    }
}

/// Reparte el audio (codificado una vez) a los lienzos que están en marcha.
#[derive(Default)]
struct AudioFanout {
    hubs: RwLock<Vec<Arc<Hub>>>,
    /// Cabecera AAC: la necesita cualquier lienzo que arranque más tarde.
    header: Mutex<Option<MediaPacket>>,
}

impl AudioFanout {
    fn push(&self, pkt: MediaPacket) {
        if pkt.track != 0 {
            // A otra frecuencia: sólo para los destinos que la piden, nunca para la
            // grabación ni para Enhanced Broadcasting.
            for hub in self.hubs.read().iter().filter(|h| h.interleaver.is_none()) {
                if let Some(b) = hub.broadcaster.read().as_ref() {
                    b.push(&pkt);
                }
            }
            return;
        }
        if pkt.header {
            *self.header.lock() = Some(pkt.clone());
        }
        for hub in self.hubs.read().iter() {
            hub.push(&pkt);
        }
    }

    fn add(&self, hub: &Arc<Hub>) {
        let mut hubs = self.hubs.write();
        if let Some(header) = self.header.lock().clone() {
            hub.push(&header);
        }
        hubs.push(hub.clone());
    }

    fn remove(&self, hub: &Arc<Hub>) {
        self.hubs.write().retain(|h| !Arc::ptr_eq(h, hub));
    }
}

/// Codificador y reparto de un lienzo.
struct Pipeline {
    encoder: Arc<VideoEncoder>,
    kind: EncoderKind,
    hub: Arc<Hub>,
    info: SessionInfo,
    /// Objetivo del lienzo sin los límites temporales de sus destinos.
    configured_kbps: u32,
    /// Bitrate dinámico (`None` si está desactivado).
    governor: Option<Mutex<Governor>>,
}

impl Pipeline {
    /// Abre el codificador de `cfg` volcando en un reparto nuevo, que ya lleva
    /// los metadatos del flujo. Abrirlo y precalentarlo tarda: se hace fuera de
    /// `session.lock()` para no bloquear las estadísticas de la interfaz.
    ///
    /// En un Mac Intel el codificador por hardware depende del modelo (chip T2 o
    /// Quick Sync). Si falta el pedido se usa el siguiente que haya, HEVC → H.264 →
    /// software, en vez de quedarse sin emitir o sin grabar. En Apple Silicon
    /// siempre están, y un fallo pasajero no debe dejar todo el directo por software.
    fn open(cfg: &VideoEncoderConfig, audio_kbps: u32, governed: bool) -> Result<Self> {
        let error = match Self::open_exact(cfg, audio_kbps, governed) {
            Err(error) if cfg!(target_arch = "x86_64") => error,
            opened => return opened,
        };
        let next = match cfg.kind {
            EncoderKind::HevcHardware => EncoderKind::H264Hardware,
            EncoderKind::H264Hardware => EncoderKind::H264Software,
            EncoderKind::H264Software => return Err(error),
        };
        log::warn!("{error:#}; se usa {}", next.label());
        let mut pipeline = Self::open(&VideoEncoderConfig { kind: next, ..cfg.clone() }, audio_kbps, governed)?;
        if next == EncoderKind::H264Software {
            // Para el diagnóstico sigue siendo el de hardware, que va por CPU sin pedirlo.
            pipeline.kind = EncoderKind::H264Hardware;
        }
        Ok(pipeline)
    }

    fn open_exact(cfg: &VideoEncoderConfig, audio_kbps: u32, governed: bool) -> Result<Self> {
        let info = SessionInfo {
            width: cfg.width,
            height: cfg.height,
            fps: cfg.fps,
            video_kbps: cfg.bitrate_kbps,
            audio_kbps,
            hevc: cfg.kind.is_hevc(),
        };
        let hub = Arc::new(Hub::default());
        hub.push(&flv::metadata_packet(&info.stream_info()));
        let sink_hub = hub.clone();
        let encoder = Arc::new(VideoEncoder::new(cfg, Box::new(move |pkt| sink_hub.push(&pkt)))?);
        let governor = governed.then(|| Mutex::new(Governor::new(cfg.bitrate_kbps, 1)));
        Ok(Self { encoder, kind: cfg.kind, hub, info, configured_kbps: cfg.bitrate_kbps, governor })
    }

    /// Los destinos que siguen recibiendo el vídeo pueden diferir de los
    /// marcados en Ajustes. Se aplica el límite antes de conectar los nuevos.
    fn update_bitrate(&mut self, incoming: &[Destination]) -> Result<()> {
        let active = self.hub.broadcaster.read().as_ref().and_then(Broadcaster::max_video_kbps);
        let streaming = active.is_some() || !incoming.is_empty();
        let target = Destination::bitrate_target(self.configured_kbps, active, incoming);
        let current = self.encoder.bitrate_kbps();
        // Si hay congestión, deja que el regulador recupere poco a poco. Al
        // quedarse sólo grabando, ya no hay colas de red que vigilar.
        let congested = streaming && self.governor.is_some() && current < self.info.video_kbps;
        let next = if congested { current.min(target) } else { target };
        if next != current {
            if self.encoder.set_bitrate(next) {
                log::info!("Bitrate del lienzo: {current} → {next} kbps");
            } else if next < current {
                // No se publica a un destino cuyo máximo no se pudo aplicar.
                bail!("{}", trf!("No se pudo ajustar el bitrate a {next} kbps", "Could not set the bitrate to {next} kbps"));
            } else {
                // Al subir se puede seguir emitiendo. Guarda el nuevo objetivo
                // para que el hilo de control reintente tras un fallo de VT.
                log::warn!("Pendiente recuperar el bitrate de {next} kbps");
            }
        }
        if let Some(governor) = &mut self.governor {
            let governor = governor.get_mut();
            if !streaming {
                *governor = Governor::new(target, 1);
            } else {
                governor.target = target;
            }
        }
        if self.info.video_kbps != target {
            self.info.video_kbps = target;
            self.hub.push(&flv::metadata_packet(&self.info.stream_info()));
        }
        Ok(())
    }
}

struct Session {
    /// Por lienzo: [principal, vertical].
    pipelines: [Option<Pipeline>; 2],
    /// Codificador propio para grabación local cuando no reutiliza el de emisión.
    recording: Option<Pipeline>,
    /// Twitch Enhanced Broadcasting: sus calidades y su conexión.
    enhanced: Option<enhanced_session::Enhanced>,
    audio: Arc<AudioFanout>,
    started: Instant,
    composition: Arc<CompositionLosses>,
}

impl Session {
    /// No queda nada que codificar.
    fn is_empty(&self) -> bool {
        self.pipelines.iter().all(Option::is_none) && self.recording.is_none() && self.enhanced.is_none()
    }

    fn canvas_encoders(&self) -> CanvasEncoders {
        [0, 1].map(|i| {
            let pipeline = self.pipelines[i].as_ref();
            let recording = (i == 0).then_some(self.recording.as_ref()).flatten();
            let enhanced = self.enhanced.as_ref();
            let size = pipeline
                .or(recording)
                .map(|p| (p.info.width, p.info.height))
                .or_else(|| enhanced?.canvas_size(i))?;
            let mut encoders: Vec<_> = pipeline
                .into_iter()
                .chain(recording)
                .map(|p| (p.encoder.clone(), 1, false))
                .collect();
            if let Some(enhanced) = enhanced {
                encoders.extend(enhanced.encoders(i));
            }
            (!encoders.is_empty()).then_some((encoders, size))
        })
    }
}

#[derive(Clone)]
struct SessionInfo {
    width: u32,
    height: u32,
    fps: u32,
    video_kbps: u32,
    audio_kbps: u32,
    hevc: bool,
}

impl SessionInfo {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            width: self.width,
            height: self.height,
            fps: self.fps,
            video_kbps: self.video_kbps,
            audio_kbps: self.audio_kbps,
            hevc: self.hevc,
        }
    }
}

impl Inner {
    /// Llamar con el cerrojo de sesión tomado para publicar los cambios en orden.
    fn publish_encoders(&self, session: Option<&Session>) {
        let next = session.filter(|s| !s.is_empty()).map(|s| Arc::new(RenderSession {
            encoders: s.canvas_encoders(),
            started: s.started,
            composition: s.composition.clone(),
        }));
        let previous = std::mem::replace(&mut *self.render_session.lock(), next);
        self.wake_compositor();
        // El último Arc puede drenar VideoToolbox al soltarse, fuera del cerrojo de render.
        drop(previous);
    }
}

/// Peticiones de keyframe a un codificador de una sola pista (sin retenerlo).
fn requester_for(encoder: &Arc<VideoEncoder>) -> KeyframeRequester {
    let weak = Arc::downgrade(encoder);
    Arc::new(move |_, need| {
        if let Some(encoder) = weak.upgrade() {
            encoder.request(need);
        }
    })
}

impl Engine {
    /// La sesión de codificación (audio incluido), creándola si hace falta.
    fn ensure_session<'a>(
        &self, guard: &'a mut parking_lot::MutexGuard<'_, Option<Session>>, config: &Config,
    ) -> Result<&'a mut Session> {
        if guard.is_none() {
            let audio = Arc::new(AudioFanout::default());
            let sink = audio.clone();
            // El cerrojo de salidas serializa los arranques. No bloquees stats ni al
            // compositor mientras AudioToolbox inicializa el primer AAC.
            let started = parking_lot::MutexGuard::unlocked(guard, || {
                self.inner.mixer.start_encoding(config.output.audio_bitrate_kbps, Box::new(move |pkt| sink.push(pkt)))
            })?;
            **guard = Some(Session {
                pipelines: [None, None], recording: None, enhanced: None, audio, started,
                composition: Arc::default(),
            });
        }
        Ok(guard.as_mut().expect("sesión creada"))
    }

    /// Codifica el audio también a la frecuencia que pide cada destino (ver
    /// `Platform::audio_rate`). Necesita la sesión ya creada.
    fn ensure_audio_rates(&self, destinations: &[Destination], config: &Config) -> Result<()> {
        for rate in destinations.iter().map(|d| d.platform.audio_rate()).filter(|r| *r != SAMPLE_RATE) {
            let Some(audio) = self.inner.outputs.session.lock().as_ref().map(|s| s.audio.clone()) else { return Ok(()) };
            self.inner.mixer.add_rate(rate, config.output.audio_bitrate_kbps, Box::new(move |pkt| audio.push(pkt)))?;
        }
        Ok(())
    }

    /// Codificador y reparto del lienzo `canvas`, creándolos si hace falta.
    fn ensure_pipeline(&self, canvas: Canvas, config: &Config, incoming: &[Destination]) -> Result<Arc<Hub>> {
        {
            let mut guard = self.inner.outputs.session.lock();
            if let Some(session) = guard.as_mut()
                && let Some(pipeline) = &mut session.pipelines[ix(canvas)]
            {
                if !incoming.is_empty() {
                    pipeline.update_bitrate(incoming)?;
                }
                return Ok(pipeline.hub.clone());
            }
        }
        let video = self.inner.video.lock().clone();
        let out = &config.output;
        let mut vertical_changed = false;
        let (width, height) = match canvas {
            Canvas::Main => (video.width, video.height),
            Canvas::Vertical => {
                let size = (config.vertical.width, config.vertical.height);
                vertical_changed = self.inner.set_vertical_size(Some(size));
                size
            }
        };
        if vertical_changed {
            self.inner.sync_captures();
        }
        // Las plataformas verticales no aceptan HEVC: el vertical va siempre en H.264.
        let kind = match canvas {
            Canvas::Vertical if out.encoder.is_hevc() => EncoderKind::H264Hardware,
            _ => out.encoder,
        };
        let configured = config.canvas_bitrate(canvas);
        let video_kbps = Destination::bitrate_target(configured, None, incoming);
        if video_kbps < configured {
            log::info!("{width}×{height}: {video_kbps} kbps, el máximo que admiten todos sus destinos");
        }
        let encoder_cfg = VideoEncoderConfig {
            width,
            height,
            fps: video.fps,
            bitrate_kbps: video_kbps,
            keyframe_sec: out.keyframe_interval_sec,
            kind,
            profile: out.profile,
            rate_control: out.rate_control,
            real_time: true,
            quality: None,
        };
        let mut pipeline = Pipeline::open(&encoder_cfg, out.audio_bitrate_kbps, out.dynamic_bitrate)?;
        pipeline.configured_kbps = configured;
        let hub = pipeline.hub.clone();
        self.install_pipeline(config, pipeline, |session| &mut session.pipelines[ix(canvas)])?;
        Ok(hub)
    }

    /// Pone `pipeline` en su hueco de la sesión (creándola si hace falta), con
    /// el audio, y se lo pasa al compositor.
    fn install_pipeline(
        &self,
        config: &Config,
        pipeline: Pipeline,
        slot: impl FnOnce(&mut Session) -> &mut Option<Pipeline>,
    ) -> Result<()> {
        let mut guard = self.inner.outputs.session.lock();
        let session = self.ensure_session(&mut guard, config)?;
        session.audio.add(&pipeline.hub);
        *slot(session) = Some(pipeline);
        self.inner.publish_encoders(Some(session));
        drop(guard);
        // Fuerza recomposición a resolución completa en el siguiente tick.
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Al retirar destinos o abortar una conexión, recalcula los límites con
    /// las publicaciones que han quedado, incluida la grabación compartida.
    fn destinations_removed(&self) {
        if let Some(session) = self.inner.outputs.session.lock().as_mut() {
            let mut secondary_audio = false;
            for pipeline in session.pipelines.iter_mut().flatten() {
                secondary_audio |= pipeline.hub.broadcaster.read().as_ref().is_some_and(Broadcaster::uses_secondary_audio);
                if !pipeline.hub.idle() && let Err(e) = pipeline.update_bitrate(&[]) {
                    log::warn!("{e}");
                }
            }
            // El mezclador entrega paquetes al broadcaster bajo su propio cerrojo.
            // No mantengas el del broadcaster al entrar en el mezclador.
            if !secondary_audio {
                self.inner.mixer.drop_secondary_audio();
            }
        }
        self.end_idle_pipelines();
    }

    /// Suelta los lienzos que ya no emiten ni graban (y la sesión si no queda ninguno).
    fn end_idle_pipelines(&self) {
        let mut guard = self.inner.outputs.session.lock();
        let Some(session) = guard.as_mut() else { return };
        for slot in session.pipelines.iter_mut().chain(std::iter::once(&mut session.recording)) {
            if slot.as_ref().is_some_and(|p| p.hub.idle())
                && let Some(pipeline) = slot.take()
            {
                session.audio.remove(&pipeline.hub);
            }
        }
        if session.is_empty() {
            self.inner.mixer.stop_encoding();
            *guard = None;
        }
        self.inner.publish_encoders(guard.as_ref());
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Codificador propio de grabación (calidad independiente del directo).
    fn ensure_recording_pipeline(&self, config: &Config) -> Result<(Arc<Hub>, StreamInfo, KeyframeRequester)> {
        let video = self.inner.video.lock().clone();
        let Some(video_kbps) = config.output.record_quality.bitrate_kbps(video.width, video.height, video.fps) else {
            let hub = self.ensure_pipeline(Canvas::Main, config, &[])?;
            let info = self.inner.outputs.session.lock().as_ref()
                .and_then(|s| s.pipelines[0].as_ref())
                .map(|p| p.info.stream_info());
            let Some(info) = info else { bail!(tr("No hay sesión de codificación", "No encoding session")) };
            return Ok((hub, info, self.keyframe_requester(Canvas::Main)));
        };
        {
            let guard = self.inner.outputs.session.lock();
            if let Some(session) = guard.as_ref()
                && let Some(pipeline) = &session.recording
            {
                return Ok((pipeline.hub.clone(), pipeline.info.stream_info(), requester_for(&pipeline.encoder)));
            }
        }
        let out = &config.output;
        let kind = out.record_codec.encoder_kind();
        let encoder_cfg = VideoEncoderConfig {
            width: video.width,
            height: video.height,
            fps: video.fps,
            bitrate_kbps: video_kbps,
            keyframe_sec: out.keyframe_interval_sec,
            kind,
            profile: H264Profile::High,
            rate_control: RateControl::Abr,
            real_time: false,
            quality: out.record_quality.vt_quality(),
        };
        let pipeline = Pipeline::open(&encoder_cfg, out.audio_bitrate_kbps, false)?;
        let opened = (pipeline.hub.clone(), pipeline.info.stream_info(), requester_for(&pipeline.encoder));
        self.install_pipeline(config, pipeline, |session| &mut session.recording)?;
        Ok(opened)
    }

    fn keyframe_requester(&self, canvas: Canvas) -> KeyframeRequester {
        let encoder = self.inner.outputs.session.lock().as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .map(|p| Arc::downgrade(&p.encoder));
        Arc::new(move |_, need| {
            if let Some(encoder) = encoder.as_ref().and_then(Weak::upgrade) {
                encoder.request(need);
            }
        })
    }

    fn hub(&self, canvas: Canvas) -> Option<Arc<Hub>> {
        self.inner.outputs.session.lock().as_ref().and_then(|s| s.pipelines[ix(canvas)].as_ref()).map(|p| p.hub.clone())
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.outputs.stream_started.lock().is_some()
    }

    pub fn is_recording(&self) -> bool {
        self.inner.outputs.record_started.lock().is_some() && self.record_error().is_none()
    }

    fn record_error(&self) -> Option<String> {
        self.inner.outputs.last_record.lock().as_ref().and_then(Recording::error)
    }

    /// Una notificación tardía de otro archivo no debe detener la grabación actual.
    pub fn stop_failed_record(&self) {
        let _install = self.inner.outputs.changes.lock();
        self.detach_failed_record();
    }

    fn detach_failed_record(&self) {
        if self.inner.outputs.record_started.lock().is_some() && self.record_error().is_some() {
            self.detach_record();
        }
    }

    pub fn start_stream(&self, config: &Config) -> Result<()> {
        let _install = self.inner.outputs.changes.lock();
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr("Midulive se está cerrando", "Midulive is closing"));
        }
        if self.is_streaming() {
            return Ok(());
        }
        let destinations: Vec<_> =
            config.destinations.iter().filter(|d| d.enabled && d.is_configured()).map(Destination::for_stream).collect();
        if destinations.is_empty() {
            bail!(tr(
                "No hay destinos activos con servidor y clave. Configúralos en Ajustes → Emisión.",
                "No active destinations with a server and stream key. Set them up in Settings → Stream.",
            ));
        }
        // Twitch con Enhanced Broadcasting va por su cuenta (su servidor lo da Twitch).
        let (enhanced, destinations): (Vec<_>, Vec<_>) =
            destinations.into_iter().partition(|d| d.uses_enhanced(config));
        self.connect_regular(&destinations, config)?;
        *self.inner.outputs.stream_started.lock() = Some(Instant::now());
        self.inner.sync_captures();
        let names: Vec<&str> = destinations.iter().chain(&enhanced).map(|d| d.name.as_str()).collect();
        let video = self.inner.video.lock().clone();
        log::info!(
            "Emisión iniciada: {} · {}×{}@{} · {} {} kbps · audio {} kbps",
            names.join(", "), video.width, video.height, video.fps,
            config.output.encoder.label(), config.output.video_bitrate_kbps, config.output.audio_bitrate_kbps,
        );
        if let Some(dest) = enhanced.first() {
            self.start_enhanced(dest, config);
        }
        Ok(())
    }

    fn broadcast_options(&self, canvas: Canvas, config: &Config) -> BroadcastOptions {
        let hevc = self
            .inner
            .outputs.session
            .lock()
            .as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .is_some_and(|p| p.info.hevc);
        BroadcastOptions {
            hevc,
            auto_reconnect: config.output.auto_reconnect,
            // Un directo no se da por perdido: si la red o el servidor vuelven
            // dentro de una hora, el destino vuelve como mucho 10 s después.
            max_reconnect_attempts: None,
            video_tracks: 1,
        }
    }

    /// Suma un destino a la emisión en curso. Si es el primero de su lienzo,
    /// arranca el codificador de ese lienzo.
    pub fn add_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        // El fallback de Enhanced también puede añadir un destino normal.
        // El cálculo del límite y el alta deben ver los mismos destinos.
        let _install = self.inner.outputs.changes.lock();
        if !self.is_streaming() {
            return Ok(());
        }
        if !dest.is_configured() {
            bail!("{}", trf!("{}: falta el servidor o la clave", "{}: missing server or stream key", dest.name));
        }
        let dest = &dest.for_stream();
        if dest.uses_enhanced(config) {
            self.start_enhanced(dest, config);
            return Ok(());
        }
        self.add_regular_destination(dest, config)
    }

    /// Como [`Self::add_destination`], sin Enhanced Broadcasting.
    fn add_regular_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        self.connect_regular(std::slice::from_ref(dest), config)
    }

    /// Tanto al iniciar como al ampliar el directo, valida el lote completo
    /// antes de abrir sesiones. Sólo publica tras preparar ambos lienzos y AAC.
    fn connect_regular(&self, destinations: &[Destination], config: &Config) -> Result<()> {
        let mut groups = Canvas::ALL.map(|_| Vec::new());
        for dest in destinations {
            crate::engine::rtmp::parse_url(&dest.server).map_err(|e| anyhow::anyhow!("{}: {e}", dest.name))?;
            groups[ix(config.dest_canvas(dest))].push(dest.clone());
        }
        let mut prepared = Vec::new();
        for (canvas, group) in Canvas::ALL.into_iter().zip(groups) {
            if group.is_empty() { continue; }
            match self.ensure_pipeline(canvas, config, &group) {
                Ok(hub) => prepared.push((canvas, group, hub)),
                Err(error) => {
                    self.destinations_removed();
                    return Err(error);
                }
            }
        }
        if let Err(error) = self.ensure_audio_rates(destinations, config) {
            self.destinations_removed();
            return Err(error);
        }
        for (canvas, group, hub) in prepared {
            let options = self.broadcast_options(canvas, config);
            let requester = self.keyframe_requester(canvas);
            let mut slot = hub.broadcaster.write();
            if let Some(broadcaster) = slot.as_mut() {
                for dest in &group { broadcaster.add(dest); }
            } else {
                let headers = hub.headers.lock().clone();
                *slot = Some(Broadcaster::start(self.inner.outputs.workers.clone(), &group, options, headers, requester));
                drop(slot);
                hub.sync_headers();
            }
        }
        Ok(())
    }

    /// Quita un destino de la emisión en curso. Si su lienzo se queda sin
    /// destinos (y no se graba), se para su codificador.
    pub fn remove_destination(&self, id: u64) {
        let _install = self.inner.outputs.changes.lock();
        if self.remove_enhanced(id) {
            self.end_idle_pipelines();
            return;
        }
        let mut removed = false;
        for canvas in Canvas::ALL {
            let Some(hub) = self.hub(canvas) else { continue };
            let mut slot = hub.broadcaster.write();
            if let Some(b) = slot.as_mut()
                && b.remove(id)
            {
                removed = true;
                if b.is_empty() {
                    slot.take();
                }
            }
        }
        if removed {
            self.destinations_removed();
        }
    }

    /// Recupera un punto común de audio y vídeo en las publicaciones conectadas.
    pub fn resync_stream(&self) -> bool {
        let guard = self.inner.outputs.session.lock();
        let Some(session) = guard.as_ref() else { return false };
        let now = Instant::now();
        let cutoff = now.saturating_duration_since(session.started).as_millis() as u32;
        let hubs = session.pipelines.iter().flatten().map(|p| &p.hub)
            .chain(session.enhanced.iter().map(|e| &e.hub));
        let mut requested = false;
        for hub in hubs {
            if let Some(b) = hub.broadcaster.read().as_ref() {
                requested |= b.resync(cutoff);
            }
        }
        if requested { self.inner.mixer.resync(now); }
        requested
    }

    pub fn stop_stream(&self) {
        let _install = self.inner.outputs.changes.lock();
        self.inner.outputs.enhanced.reset();
        if let Some(session) = self.inner.outputs.session.lock().as_mut() {
            session.stop_enhanced();
        }
        for canvas in Canvas::ALL {
            if let Some(hub) = self.hub(canvas)
                && let Some(b) = hub.broadcaster.write().take()
            {
                b.stop();
            }
        }
        if let Some(started) = self.inner.outputs.stream_started.lock().take() {
            log::info!("Emisión detenida tras {} s", started.elapsed().as_secs());
        }
        self.destinations_removed();
        self.inner.sync_captures();
    }

    /// Graba el lienzo principal.
    pub fn start_record(&self, config: &Config) -> Result<Recording> {
        let _install = self.inner.outputs.changes.lock();
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr("Midulive se está cerrando", "Midulive is closing"));
        }
        self.detach_failed_record();
        if self.is_recording() && let Some(recording) = self.inner.outputs.last_record.lock().clone() {
            return Ok(recording);
        }
        let (hub, info, requester) = self.ensure_recording_pipeline(config)?;
        let headers = hub.headers.lock().clone();
        let result = Recorder::start(
            &config.output.record_dir, info, headers, requester.clone(), &self.inner.outputs.workers,
        );
        match result {
            Ok((recorder, recording)) => {
                *self.inner.outputs.last_record.lock() = Some(recording.clone());
                *hub.recorder.write() = Some(recorder);
                hub.sync_headers();
                requester(None, KeyframeNeed::Now);
                *self.inner.outputs.record_started.lock() = Some(Instant::now());
                self.inner.sync_captures();
                Ok(recording)
            }
            Err(e) => {
                self.end_idle_pipelines();
                Err(e)
            }
        }
    }

    /// Detiene el vídeo ya. El mezclador entrega el AAC pendiente y el
    /// grabador drena la cola antes de resolver `Recording::wait`.
    pub fn stop_record(&self) {
        let _install = self.inner.outputs.changes.lock();
        self.detach_record();
    }

    fn detach_record(&self) {
        if let Some(session) = self.inner.outputs.session.lock().as_ref() {
            let now_ms = session.started.elapsed().as_millis() as u32;
            for pipeline in session.recording.iter().chain(session.pipelines[0].iter()) {
                self.inner.mixer.finish_recording(|| {
                    let recorder = pipeline.hub.recorder.write().take()?;
                    recorder.finish_audio(now_ms, pipeline.info.fps)
                });
            }
        }
        *self.inner.outputs.record_started.lock() = None;
        self.end_idle_pipelines();
        self.inner.sync_captures();
    }

    pub fn wait_for_outputs(&self) {
        self.inner.outputs.workers.wait();
    }

}
