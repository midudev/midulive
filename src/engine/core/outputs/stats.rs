//! Medición de composición, codificación, transporte y grabación.

use super::Engine;
use crate::config::{Canvas, EncoderKind};
use crate::engine::enhanced::EnhancedState;
use crate::engine::gpu::{EncoderStatus, GpuStats};
use crate::engine::output::{Broadcaster, DestState};
use crate::engine::video_encoder::VideoEncoder;
use crate::i18n::tr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct DestStats {
    pub id: u64,
    pub test_mode: bool,
    pub state: Option<DestState>,
    pub kbps: u32,
    pub dropped_frames: u64,
    /// Fotogramas de vídeo que llegaron a este destino (enviados + descartados).
    pub total_frames: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Levels {
    pub mic: (f32, f32),
    pub system: (f32, f32),
    pub master: (f32, f32),
    pub mic_live: bool,
    pub system_live: bool,
    /// El micrófono llega recortado del dispositivo (ver `AudioInput::clipping`).
    pub mic_clipping: bool,
}

/// Bitrate de vídeo de un lienzo en marcha: el configurado y el que usa ahora
/// (menor si el bitrate dinámico lo ha bajado por congestión).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasBitrate {
    pub canvas: Canvas,
    pub current: u32,
    pub target: u32,
}

/// Cada etapa tiene su propia unidad y duración. Un tick de los dos
/// lienzos no equivale a dos frames de red ni a dos paquetes del MP4.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LossStats {
    pub composition_skipped: u64,
    pub composition_failed: u64,
    pub encoding_failed: u64,
    pub encoding_late: u64,
    pub network_dropped: u64,
    pub network_total: u64,
    pub recording_packets: u64,
}

impl LossStats {
    pub fn network_percent(self) -> f64 {
        if self.network_total == 0 { return 0.; }
        self.network_dropped as f64 * 100. / self.network_total as f64
    }

    pub fn any(self) -> bool {
        self.composition_skipped > 0 || self.composition_failed > 0 || self.encoding_failed > 0
            || self.encoding_late > 0 || self.network_dropped > 0 || self.recording_packets > 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub render_fps: f32,
    pub streaming: bool,
    pub recording: bool,
    pub stream_secs: u64,
    pub record_secs: u64,
    pub frames_encoded: u64,
    pub losses: LossStats,
    pub total_kbps: u32,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub record_bytes: u64,
    pub record_error: Option<String>,
    pub cpu_percent: f32,
    pub mem_mb: f32,
    pub gpu: GpuStats,
    /// Codificadores activos (uno por lienzo que emite o graba, más las
    /// calidades de Twitch Enhanced Broadcasting).
    pub encoders: Vec<EncoderStatus>,
    /// Twitch Enhanced Broadcasting en la emisión en curso.
    pub enhanced: Option<EnhancedState>,
}

impl Stats {
    /// Cuenta los frames fallidos de un codificador y lo añade a la lista.
    /// Los codificados se cuentan aparte: cada sesión los suma a su manera.
    pub(super) fn add_encoder(&mut self, canvas: Canvas, kind: EncoderKind, encoder: &VideoEncoder, detail: Option<String>) {
        self.losses.encoding_failed += encoder.frames_failed();
        self.encoders.push(EncoderStatus { canvas, kind, hardware: encoder.hardware(), detail });
    }

    /// Estado y bitrate de cada destino de un reparto.
    pub(super) fn add_destinations(&mut self, broadcaster: &Broadcaster) {
        for status in broadcaster.statuses() {
            let kbps = status.kbps.load(Ordering::Relaxed);
            self.total_kbps += kbps;
            let dropped_frames = status.dropped_frames.load(Ordering::Relaxed);
            let total_frames = status.total_frames.load(Ordering::Relaxed);
            self.losses.network_dropped += dropped_frames;
            self.losses.network_total += total_frames;
            self.losses.encoding_late += status.late_frames.load(Ordering::Relaxed);
            self.dests.push(DestStats {
                id: status.id,
                test_mode: status.test_mode,
                state: Some(status.state()),
                kbps,
                dropped_frames,
                total_frames,
            });
        }
    }
}

impl Engine {
    /// Picos de audio desde la última lectura (para los vúmetros).
    pub fn levels(&self) -> Levels {
        let mixer = &self.inner.mixer;
        Levels {
            mic: mixer.mic.take_peak(),
            system: mixer.system.take_peak(),
            master: mixer.take_master_peak(),
            mic_live: mixer.mic.is_live(),
            system_live: mixer.system.is_live(),
            mic_clipping: mixer.mic.clipping(),
        }
    }

    pub fn stats(&self) -> Stats {
        let inner = &self.inner;
        // Cada lock en su propia sentencia: los temporales de un literal de struct
        // viven hasta el final de la expresión y se bloquearían entre sí.
        let stream_started = *inner.outputs.stream_started.lock();
        let record_error = self.record_error();
        let record_started = inner.outputs.record_started.lock().filter(|_| record_error.is_none());
        let mut stats = Stats {
            render_fps: inner.render_fps_x100.load(Ordering::Relaxed) as f32 / 100.0,
            stream_secs: stream_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            record_secs: record_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            streaming: stream_started.is_some(),
            recording: record_started.is_some(),
            record_error,
            ..Stats::default()
        };
        // El resultado del archivo sigue disponible al terminar de vaciar la cola.
        if let Some(record) = inner.outputs.last_record.lock().as_ref() {
            stats.losses.recording_packets = record.dropped_packets();
        }
        let session = inner.outputs.session.lock();
        self.enhanced_stats(session.as_ref(), &mut stats);
        if let Some(session) = session.as_ref() {
            stats.losses.composition_skipped = session.composition.skipped.load(Ordering::Relaxed);
            stats.losses.composition_failed = session.composition.failed.load(Ordering::Relaxed);
            for (canvas, pipeline) in Canvas::ALL.into_iter().zip(&session.pipelines) {
                let Some(pipeline) = pipeline else { continue };
                stats.frames_encoded += pipeline.encoder.frames_encoded();
                stats.add_encoder(canvas, pipeline.kind, &pipeline.encoder, None);
                stats.bitrates.push(CanvasBitrate {
                    canvas,
                    current: pipeline.encoder.bitrate_kbps(),
                    target: pipeline.info.video_kbps,
                });
                if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
                    stats.add_destinations(b);
                }
                if let Some(r) = pipeline.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                }
            }
            if let Some(recording) = &session.recording {
                if session.pipelines[0].is_none() {
                    stats.frames_encoded += recording.encoder.frames_encoded();
                }
                stats.add_encoder(Canvas::Main, recording.kind, &recording.encoder, Some(tr("Grabación", "Recording").into()));
                if let Some(r) = recording.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                }
            }
        }
        drop(session);
        let (cpu, mem) = inner.cpu.lock().sample();
        stats.cpu_percent = cpu;
        stats.mem_mb = mem;
        let renderer = inner.renderer.lock().clone();
        stats.gpu = inner.gpu.lock().sample(&renderer);
        stats
    }

}

/// Uso de CPU (porcentaje de un núcleo) y memoria física del proceso.
#[derive(Default)]
pub(in crate::engine::core) struct CpuSampler {
    last: Option<(Instant, f64)>,
    cpu: f32,
    mem: f32,
}

impl CpuSampler {
    fn sample(&mut self) -> (f32, f32) {
        let now = Instant::now();
        if self.last.is_some_and(|(t, _)| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            return (self.cpu, self.mem);
        }
        let total = platform::process::cpu_time_secs();
        if let Some((t, prev)) = self.last {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt > 0.0 {
                self.cpu = (((total - prev).max(0.0) / dt) * 100.0) as f32;
            }
        }
        self.last = Some((now, total));
        if let Some(footprint) = platform::process::phys_footprint() {
            self.mem = footprint as f32 / (1024.0 * 1024.0);
        }
        (self.cpu, self.mem)
    }
}
