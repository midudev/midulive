//! Regulación del bitrate según las colas de los destinos activos.

use super::{Inner, enhanced_session};
use std::time::Instant;

pub(super) fn adapt_bitrate(inner: &Inner, now: Instant) {
    let Some(session) = inner.outputs.session.try_lock() else { return };
    let Some(session) = session.as_ref() else { return };
    enhanced_session::adapt_enhanced(session, now);
    for pipeline in session.pipelines.iter().flatten() {
        let current = pipeline.encoder.bitrate_kbps();
        let next = match (&pipeline.governor, pipeline.hub.broadcaster.read().as_ref()) {
            (Some(governor), Some(b)) => governor.lock().step(&b.queue_samples(), current, now),
            // Bitrate fijo o sólo grabando: puede quedar una subida pendiente.
            _ => (current != pipeline.info.video_kbps).then_some(pipeline.info.video_kbps),
        };
        if let Some(kbps) = next && pipeline.encoder.set_bitrate(kbps) {
            log::info!("Bitrate: {current} → {kbps} kbps ({}×{})", pipeline.info.width, pipeline.info.height);
        }
    }
}
