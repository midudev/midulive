//! Compatibilidad con perfiles anteriores y reparación de valores al cargar.

use super::*;
use crate::i18n::tr;

/// La caja que se le daba antes en cualquier lienzo: un tercio del ancho, abajo
/// a la izquierda.
pub(super) fn old_chat_rect(cw: f32, ch: f32) -> Rect {
    let (w, h) = ((cw * 0.34).round(), (ch * 0.42).round());
    ((cw * 0.03).round(), (ch - h - ch * 0.06).round(), w, h)
}

impl Config {
    pub(super) fn migrate_twitch_server(&mut self) {
        // Las versiones anteriores podían vincular la clave automática a cualquier
        // servidor. Aplica la misma política antes de poder iniciar un directo.
        if self.twitch.is_some()
            && let Some(dest) = self.primary_destination(Platform::Twitch)
            && dest.server != Platform::Twitch.default_server()
        {
            self.set_twitch_key(dest.key.clone(), false);
        }
    }

    /// Garantiza invariantes: al menos una escena, valores finitos y una escena activa válida.
    pub fn normalize(&mut self) {
        fn finite_clamp(v: f32, default: f32, min: f32, max: f32) -> f32 {
            if v.is_finite() { v.clamp(min, max) } else { default }
        }
        fn sanitize_layout(layout: &mut Layout) {
            layout.x = finite_clamp(layout.x, 0.0, -32768.0, 32768.0);
            layout.y = finite_clamp(layout.y, 0.0, -32768.0, 32768.0);
            layout.w = finite_clamp(layout.w, 64.0, 1.0, 32768.0);
            layout.h = finite_clamp(layout.h, 64.0, 1.0, 32768.0);
            let crop = &mut layout.crop;
            crop.left = finite_clamp(crop.left, 0.0, 0.0, 32768.0);
            crop.top = finite_clamp(crop.top, 0.0, 0.0, 32768.0);
            crop.right = finite_clamp(crop.right, 0.0, 0.0, 32768.0);
            crop.bottom = finite_clamp(crop.bottom, 0.0, 0.0, 32768.0);
        }
        if self.scenes.is_empty() {
            self.scenes.push(Scene::new(tr("Escena", "Scene")));
        }
        self.video.fps = self.video.fps.clamp(1, 120);
        self.video.width = self.video.width.clamp(160, 7680) & !1;
        self.video.height = self.video.height.clamp(90, 4320) & !1;
        self.vertical.width = self.vertical.width.clamp(160, 4320) & !1;
        self.vertical.height = self.vertical.height.clamp(160, 7680) & !1;
        self.vertical.bitrate_kbps = self.vertical.bitrate_kbps.clamp(200, 100_000);
        self.output.video_bitrate_kbps = self.output.video_bitrate_kbps.clamp(200, 150_000);
        self.output.keyframe_interval_sec = self.output.keyframe_interval_sec.clamp(1, 30);
        if !AUDIO_BITRATES.contains(&self.output.audio_bitrate_kbps) {
            self.output.audio_bitrate_kbps = 160;
        }
        self.audio.mic_volume = finite_clamp(self.audio.mic_volume, 1.0, 0.0, 2.0);
        self.audio.system_volume = finite_clamp(self.audio.system_volume, 1.0, 0.0, 2.0);
        self.ui.dock_height = if self.ui.dock_height.is_finite() && self.ui.dock_height > 0.0 {
            self.ui.dock_height.clamp(100.0, 2000.0)
        } else {
            0.0
        };
        for col in &mut self.ui.dock_columns {
            *col = finite_clamp(*col, 220.0, 80.0, 2000.0);
        }

        // Asegura que NEXT_ID supera cualquier id cargado antes de reparar duplicados.
        let initial_max = self
            .scenes
            .iter()
            .flat_map(|s| std::iter::once(s.id).chain(s.sources.iter().map(|x| x.id)))
            .chain(self.destinations.iter().map(|d| d.id))
            .max()
            .unwrap_or(0);
        new_id();
        NEXT_ID.fetch_max(initial_max.saturating_add(1), Ordering::Relaxed);

        // Cada plataforma tiene su destino principal, que no se puede borrar. Un
        // perfil guardado antes de que existiera una plataforma la recibe
        // desactivada, detrás de las demás y antes de los personalizados.
        for platform in Platform::ALL {
            if platform == Platform::Custom || self.destinations.iter().any(|d| d.platform == platform) {
                continue;
            }
            let at = self.destinations.iter().rposition(|d| d.platform != Platform::Custom).map_or(0, |ix| ix + 1);
            self.destinations.insert(at, Destination::new(platform));
        }

        // Destinos, escenas y fuentes comparten espacio de ids: uno nulo o repetido se renueva.
        let mut seen_ids = std::collections::HashSet::new();
        let mut unique = |id: &mut u64| {
            if *id == 0 || !seen_ids.insert(*id) {
                *id = new_id();
                seen_ids.insert(*id);
            }
        };
        for dest in &mut self.destinations {
            unique(&mut dest.id);
        }
        let effects = Effects::default();
        for scene in &mut self.scenes {
            unique(&mut scene.id);
            for source in &mut scene.sources {
                unique(&mut source.id);
                let mut main = source.layout(Canvas::Main);
                sanitize_layout(&mut main);
                source.set_layout(Canvas::Main, main);
                source.opacity = finite_clamp(source.opacity, 1.0, 0.0, 1.0);
                if let Some(v) = &mut source.vertical {
                    sanitize_layout(v);
                }
                source.effects.radius = finite_clamp(source.effects.radius, effects.radius, 0.0, 8192.0);
                source.effects.border_width = finite_clamp(source.effects.border_width, effects.border_width, 0.0, 512.0);
                match &mut source.kind {
                    SourceKind::Text { size, .. } => *size = finite_clamp(*size, 48.0, 4.0, 2000.0),
                    SourceKind::Ticker(ticker) => {
                        let (default, speeds) = (Ticker::default(), Ticker::SPEEDS);
                        ticker.size = finite_clamp(ticker.size, default.size, 4.0, 2000.0);
                        ticker.speed = finite_clamp(ticker.speed, default.speed, *speeds.start(), *speeds.end());
                    }
                    SourceKind::Chat(style) => style.size = finite_clamp(style.size, ChatOverlayStyle::SIZE, 8.0, 500.0),
                    SourceKind::ChatFeed(feed) => {
                        let default = ChatFeed::default();
                        feed.size = finite_clamp(feed.size, default.size, 8.0, 400.0);
                        feed.bg_opacity = finite_clamp(feed.bg_opacity, default.bg_opacity, 0.0, 1.0);
                        feed.bg_radius = finite_clamp(feed.bg_radius, default.bg_radius, 0.0, 1000.0);
                        feed.gap = finite_clamp(feed.gap, default.gap, 0.0, 500.0);
                    }
                    SourceKind::Browser(b) => {
                        b.width = b.width.clamp(1, 8192);
                        b.height = b.height.clamp(1, 8192);
                        b.fps = b.fps.clamp(1, 60);
                    }
                    SourceKind::TwitchAlerts(style) => {
                        let default = TwitchAlertStyle::default();
                        style.size = finite_clamp(style.size, default.size, 8.0, 400.0);
                        style.bg_opacity = finite_clamp(style.bg_opacity, default.bg_opacity, 0.0, 1.0);
                        let durations = TwitchAlertStyle::DURATION_SECS;
                        style.duration_secs = style.duration_secs.clamp(*durations.start(), *durations.end());
                    }
                    SourceKind::Countdown(c) => {
                        let default = CountdownStyle::default();
                        c.duration_secs = c.duration_secs.clamp(1, COUNTDOWN_MAX_SECS);
                        c.style.size = finite_clamp(c.style.size, default.size, 8.0, 2000.0);
                        c.style.bg_opacity = finite_clamp(c.style.bg_opacity, default.bg_opacity, 0.0, 1.0);
                        c.style.bg_radius = finite_clamp(c.style.bg_radius, default.bg_radius, 0.0, 2000.0);
                        c.style.bg_padding = finite_clamp(c.style.bg_padding, default.bg_padding, 0.0, 1000.0);
                    }
                    _ => {}
                }
            }
        }

        if !self.scenes.iter().any(|s| s.id == self.active_scene) {
            self.active_scene = self.scenes[0].id;
        }
        self.ensure_vertical_layouts();
        self.update_chat_defaults();
    }

    /// Las fuentes del chat que siguen con el tamaño de letra y las cajas por
    /// defecto anteriores pasan a las actuales (ninguna de las dos cosas se
    /// distingue de una elección del usuario salvo por coincidir exactamente).
    fn update_chat_defaults(&mut self) {
        let sizes = Canvas::ALL.map(|canvas| {
            let (w, h) = self.canvas_size(canvas);
            (w as f32, h as f32)
        });
        for source in self.scenes.iter_mut().flat_map(|scene| scene.sources.iter_mut()) {
            let SourceKind::Chat(style) = &mut source.kind else { continue };
            // El nombre que se le ponía antes.
            if source.name == "Mensaje del chat" {
                source.name = tr("Chat individual", "Chat message").into();
            }
            const OLD_SIZE: f32 = 34.0;
            if style.size == OLD_SIZE {
                style.size = ChatOverlayStyle::SIZE;
            }
            for (canvas, (cw, ch)) in Canvas::ALL.into_iter().zip(sizes) {
                let layout = match canvas {
                    Canvas::Main => source.layout(canvas),
                    Canvas::Vertical => match source.vertical {
                        Some(layout) => layout,
                        None => continue,
                    },
                };
                if (layout.x, layout.y, layout.w, layout.h) == old_chat_rect(cw, ch) {
                    source.set_geometry(canvas, chat_rect(cw, ch), layout.crop);
                }
            }
        }
    }
}
