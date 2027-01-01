//! Controles de emisión, grabación y conexión de destinos.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Starting {
    Stream,
    Recording,
    Destination(u64),
}

/// Solo puede haber un arranque pendiente. Las acciones de teclado, ratón
/// y panel comparten el mismo estado hasta recibir el resultado del motor.
#[derive(Default)]
pub(super) struct OutputControls {
    starting: Option<Starting>,
}

type StartTask = Task<anyhow::Result<Option<crate::engine::recorder::Recording>>>;

impl OutputControls {
    pub(super) fn closing_state(&self, engine: &Engine) -> (bool, bool) {
        (
            engine.is_streaming() || self.starting == Some(Starting::Stream),
            engine.is_recording() || self.starting == Some(Starting::Recording),
        )
    }

    fn begin(
        &mut self, start: Starting, config: &Config, engine: &Engine, cx: &mut Context<MainView>,
    ) -> Option<StartTask> {
        if self.starting.is_some() { return None; }
        self.starting = Some(start);
        cx.notify();
        let config = config.clone();
        let engine = engine.clone();
        Some(cx.background_spawn(async move {
            objc2::rc::autoreleasepool(|_| match start {
                Starting::Stream => engine.start_stream(&config).map(|_| None),
                Starting::Recording => engine.start_record(&config).map(Some),
                Starting::Destination(id) => {
                    let dest = config.destinations.iter().find(|d| d.id == id)
                        .ok_or_else(|| anyhow::anyhow!(tr("Destino eliminado", "Destination removed")))?;
                    engine.add_destination(dest, &config).map(|_| None)
                }
            })
        }))
    }
}

impl MainView {
    /// Activa o desactiva un destino, también en pleno directo: se suma al
    /// momento y, para quitarlo, se pide confirmación. Un destino del lienzo
    /// vertical enciende ese lienzo.
    pub fn set_destination_enabled(&mut self, id: u64, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting_output() { return; }
        let Some(dest) = self.config.destinations.iter().find(|d| d.id == id).cloned() else { return };
        let streaming = self.engine.is_streaming();
        if on {
            if !dest.is_configured() {
                // Sin clave no se puede activar: se abre su configuración, desplegada.
                settings::open_destination(self, id, window, cx);
                return;
            }
            if dest.needs_vertical() && !self.config.vertical.enabled {
                self.set_vertical_enabled(true, cx);
            }
            self.set_dest_flag(id, true);
            if streaming {
                self.begin_output(Starting::Destination(id), window, cx);
                return;
            }
            self.stats = self.engine.stats();
            self.settings_changed(cx);
            return;
        }
        let sending: Vec<u64> = if streaming { self.engine.stats().dests.iter().map(|d| d.id).collect() } else { Vec::new() };
        if !sending.contains(&id) {
            self.set_dest_flag(id, false);
            self.settings_changed(cx);
            return;
        }
        let last = sending.iter().all(|other| *other == id);
        let (title, detail, confirm) = if last {
            (
                tr("¿Detener la transmisión?", "Stop streaming?").to_string(),
                trf!("{} es el único destino en directo.", "{} is the only live destination.", dest.name),
                tr("Detener", "Stop"),
            )
        } else {
            (
                trf!("¿Dejar de emitir a {}?", "Stop streaming to {}?", dest.name),
                tr("El resto de destinos sigue en directo.", "The other destinations stay live.").to_string(),
                tr("Dejar de emitir", "Stop streaming"),
            )
        };
        let answer =
            window.prompt(PromptLevel::Warning, &title, Some(&detail), &[confirm, tr("Cancelar", "Cancel")], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |m, cx| {
                if m.starting_output() { return; }
                m.disconnect_destination(id);
                m.set_dest_flag(id, false);
                m.settings_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Al desactivar o borrar, decide si es el último después de confirmar.
    /// La lista de conexiones puede haber cambiado con el aviso abierto.
    pub(in crate::ui) fn disconnect_destination(&mut self, id: u64) {
        if !self.engine.is_streaming() {
            return;
        }
        self.engine.remove_destination(id);
        self.stats = self.engine.stats();
        if self.stats.dests.is_empty() {
            self.engine.stop_stream();
            self.stats = self.engine.stats();
            self.viewers = Viewers::default();
        }
    }

    fn set_dest_flag(&mut self, id: u64, enabled: bool) {
        if let Some(dest) = self.config.destinations.iter_mut().find(|d| d.id == id) {
            dest.enabled = enabled && dest.is_configured();
        }
    }

    pub(in crate::ui) fn starting_output(&self) -> bool {
        self.controls.starting.is_some()
    }

    pub fn is_live(&self) -> bool {
        self.starting_output() || self.engine.is_streaming() || self.engine.is_recording()
    }

    // ----- emisión y grabación -----

    /// Botón y atajo de emisión: al iniciar, antes revisa que todo esté en
    /// orden y, si algo no lo está, pregunta si emitir igualmente.
    pub fn toggle_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting_output() { return; }
        if self.engine.is_streaming() {
            self.engine.stop_stream();
            self.stats = self.engine.stats();
            self.viewers = Viewers::default();
            cx.notify();
            return;
        }
        let problems = self.preflight();
        if problems.is_empty() {
            self.start_stream(window, cx);
            return;
        }
        let detail = problems.iter().map(|p| format!("• {p}")).collect::<Vec<_>>().join("\n");
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("Revisa esto antes de emitir", "Check this before streaming"),
            Some(&detail),
            &[tr("Emitir igualmente", "Stream anyway"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |m, window, cx| m.start_stream(window, cx)).ok();
            }
        })
        .detach();
    }

    /// Inicia la emisión sin más comprobaciones.
    pub fn start_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_output(Starting::Stream, window, cx);
    }

    /// El arranque puede abrir VideoToolbox, AudioToolbox y el sistema de
    /// archivos. La interfaz sólo prepara la instantánea y recoge el resultado.
    fn begin_output(&mut self, start: Starting, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.controls.begin(start, &self.config, &self.engine, cx) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |m, window, cx| {
                m.controls.starting = None;
                match result {
                    Ok(Some(recording)) => m.watch_recording(recording, window, cx),
                    Ok(None) if start == Starting::Stream => m.youtube.read(cx).stream_started(),
                    Ok(None) => {}
                    Err(error) => {
                        let title = match start {
                            Starting::Stream => tr("No se pudo iniciar la transmisión", "Couldn't start streaming").to_string(),
                            Starting::Recording => tr("No se pudo iniciar la grabación", "Couldn't start recording").to_string(),
                            Starting::Destination(id) => {
                                m.set_dest_flag(id, false);
                                let name = m.config.destinations.iter().find(|d| d.id == id).map_or("", |d| d.name.as_str());
                                trf!("No se pudo emitir a {name}", "Couldn't stream to {name}")
                            }
                        };
                        window.push_notification(Notification::error(format!("{error:#}")).title(title), cx);
                    }
                }
                if matches!(start, Starting::Destination(_)) { m.dirty = true; }
                m.stats = m.engine.stats();
                cx.notify();
            }).ok();
        }).detach();
    }

    /// Páginas donde se prepara el directo de los destinos activos, sin repetir
    /// (YouTube puede tener dos señales).
    fn live_pages(&self, cx: &App) -> Vec<String> {
        let mut pages = Vec::new();
        for dest in self.config.destinations.iter().filter(|d| d.enabled) {
            let page = match (dest.platform, &self.twitch.read(cx).user, &self.config.youtube) {
                (Platform::Twitch, Some(user), _) => Some(user.edit_stream_info_url()),
                (Platform::YouTube, _, Some(account)) => {
                    account.live_page().or_else(|| Platform::YouTube.live_page().map(String::from))
                }
                (platform, _, _) => platform.live_page().map(String::from),
            };
            pages.extend(page.filter(|p| !pages.contains(p)));
        }
        pages
    }

    /// Abre `live_pages` en una ventana nueva de Helium.
    fn open_live_pages(&self, window: &mut Window, cx: &mut Context<Self>) {
        let pages = self.live_pages(cx);
        if pages.is_empty() {
            return;
        }
        let mut open = std::process::Command::new("/usr/bin/open");
        // `-n`: con Helium ya abierto, `open` ignoraría los argumentos; Helium los pasa a su instancia.
        open.args(["-n", "-a", "Helium", "--args", "--new-window"]).args(pages);
        let opened = cx.background_spawn(async move { open.output() });
        cx.spawn_in(window, async move |this, cx| {
            let error = match opened.await {
                Ok(out) if out.status.success() => return,
                Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
                Err(e) => e.to_string(),
            };
            this.update_in(cx, |_, window, cx| {
                window.push_notification(
                    Notification::error(error).title(tr("No se pudo abrir Helium", "Couldn't open Helium")),
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Lo que conviene revisar antes de emitir: micrófono silenciado o sin
    /// señal, fuentes en negro o sin imagen y destinos activos sin clave.
    pub fn preflight(&self) -> Vec<String> {
        let mic_live = self.engine.mixer().mic.is_live();
        let health = self.engine.frame_health(self.config.active_scene());
        preflight_problems(&self.config, mic_live, &health)
    }

    pub fn toggle_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting_output() { return; }
        if self.stats.recording || self.engine.is_recording() {
            self.engine.stop_record();
            self.stats = self.engine.stats();
            cx.notify();
        } else {
            self.begin_output(Starting::Recording, window, cx);
        }
    }

    fn watch_recording(&mut self, recording: crate::engine::recorder::Recording, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = recording.wait().await;
            if result.is_err() {
                cx.background_spawn(async move { objc2::rc::autoreleasepool(|_| engine.stop_failed_record()) }).await;
            }
            this.update_in(cx, |m, window, cx| {
                let path = recording.path;
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let notice = match result {
                    Ok(()) => Notification::success(name)
                        .title(tr("Grabación guardada", "Recording saved")),
                    Err(error) => {
                        Notification::error(format!("{name}\n{error}"))
                            .title(tr("Error de grabación. El MP4 puede estar incompleto.", "Recording failed. The MP4 may be incomplete."))
                            .autohide(false)
                    }
                };
                window.push_notification(notice.on_click(move |_, _, cx| cx.reveal_path(&path)), cx);
                m.stats = m.engine.stats();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn dest_stats(&self, id: u64) -> Option<&DestStats> {
        self.stats.dests.iter().find(|d| d.id == id)
    }
}

/// Problemas que conviene revisar antes de emitir (vacío: todo en orden).
pub fn preflight_problems(config: &Config, mic_live: bool, health: &[(u64, FrameHealth)]) -> Vec<String> {
    let mut problems = Vec::new();
    let audio = &config.audio;
    if audio.mic_enabled && audio.mic_muted {
        problems.push(tr("El micrófono está silenciado.", "The microphone is muted.").to_string());
    } else if audio.mic_enabled && !mic_live {
        problems.push(
            tr(
                "El micrófono no recibe señal: revisa que esté conectado y que Midulive tenga permiso.",
                "The microphone has no signal: check that it's connected and that Midulive has permission.",
            )
            .into(),
        );
    }
    let scene = config.active_scene();
    for (id, state) in health {
        let Some(source) = scene.sources.iter().find(|s| s.id == *id) else { continue };
        match state {
            FrameHealth::Missing => problems.push(trf!(
                "«{}» no muestra imagen: revisa el permiso, el dispositivo o la ventana capturada.",
                "“{}” shows no image: check the permission, the device or the captured window.",
                source.name
            )),
            FrameHealth::Black => problems.push(trf!("«{}» se ve en negro.", "“{}” is showing black.", source.name)),
            FrameHealth::Ok => {}
        }
    }
    for dest in config.destinations.iter().filter(|d| d.enabled) {
        if dest.key.trim().is_empty() {
            problems.push(trf!("{}: falta la clave de emisión.", "{}: stream key missing.", dest.name));
        } else if dest.server.trim().is_empty() {
            problems.push(trf!("{}: falta la URL del servidor.", "{}: server URL missing.", dest.name));
        } else if config.dest_canvas(dest) == Canvas::Main
            && config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc()
            && !dest.uses_enhanced(config)
        {
            problems.push(trf!(
                "{} no admite HEVC: elige H.264 en Ajustes → Salida.",
                "{} doesn't support HEVC: choose H.264 in Settings → Output.",
                dest.name
            ));
        }
        let size = config.canvas_size(config.dest_canvas(dest));
        if let Some(limits) = dest.platform.video_limits_exceeded(size, config.video.fps) {
            problems.push(trf!(
                "{} sólo admite vídeo {limits}: cámbialo en Ajustes → Vídeo.",
                "{} only takes {limits} video: change it in Settings → Video.",
                dest.name
            ));
        }
        if dest.test_mode() {
            problems.push(trf!(
                "{} está en modo prueba: no saldrás en directo ahí.",
                "{} is in test mode: you won't go live there.",
                dest.name
            ));
        }
    }
    problems
}

/// Lo que hay que mantener pulsado el botón para iniciar o detener la emisión.
pub const HOLD_TO_TOGGLE: Duration = Duration::from_millis(1200);
/// Lo que tarda la barra en vaciarse del todo al soltar antes de tiempo.
const HOLD_RELEASE: Duration = Duration::from_millis(250);
/// Lo que se ve el aviso «Mantén pulsado…» tras soltar antes de tiempo.
const HOLD_HINT: Duration = Duration::from_millis(2500);

/// Estado del botón de mantener pulsado. Mientras no está en reposo, el panel
/// se repinta en cada frame para animar el relleno (sólo dura lo que la pulsación).
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Hold {
    #[default]
    Idle,
    /// Pulsado desde este instante.
    Pressed(Instant),
    /// Soltado antes de tiempo: el relleno vuelve a cero desde `from`.
    Releasing { from: f32, at: Instant },
}

impl Hold {
    /// Fracción del botón rellena (0–1).
    pub(super) fn progress(self, now: Instant) -> f32 {
        let secs = |since: Instant| now.saturating_duration_since(since).as_secs_f32();
        match self {
            Hold::Idle => 0.,
            Hold::Pressed(at) => (secs(at) / HOLD_TO_TOGGLE.as_secs_f32()).min(1.),
            Hold::Releasing { from, at } => (from - secs(at) / HOLD_RELEASE.as_secs_f32()).max(0.),
        }
    }
}

impl Dock {
    /// Pulsar el botón de emisión: si se mantiene `HOLD_TO_TOGGLE`, la inicia o la detiene.
    fn press_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main.read(cx).starting_output() { return; }
        self.hold = Hold::Pressed(cx.background_executor().now());
        self.hold_hint = false;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_TO_TOGGLE).await;
            this.update_in(cx, |dock, window, cx| {
                if !matches!(dock.hold, Hold::Pressed(_)) {
                    return;
                }
                dock.hold = Hold::Idle;
                dock.main.update(cx, |m, cx| m.toggle_stream(window, cx));
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    /// Soltar el botón (o salir de él) antes de tiempo: no hace nada, el relleno
    /// se vacía y debajo se recuerda que hay que mantenerlo pulsado.
    fn release_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.hold, Hold::Pressed(_)) {
            return;
        }
        let now = cx.background_executor().now();
        self.hold = Hold::Releasing { from: self.hold.progress(now), at: now };
        self.hold_hint = true;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_HINT).await;
            this.update(cx, |dock, cx| {
                dock.hold_hint = false;
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    fn destination_row(&self, ix: usize, dest: &Destination, m: &MainView, cx: &App) -> Stateful<Div> {
        let main = &self.main;
        let theme = cx.theme();
        let id = dest.id;
        let stat = m.dest_stats(id);
        // Una señal vertical sigue siéndolo aunque el lienzo esté apagado (se enciende con ella).
        let canvas = if dest.needs_vertical() { Canvas::Vertical } else { m.config.dest_canvas(dest) };
        // Twitch con Enhanced Broadcasting lleva sus propios codificadores.
        let enhanced = dest.uses_enhanced(&m.config);
        let enhanced_state = if enhanced && m.stats.streaming { m.stats.enhanced.clone() } else { None };
        let hevc_unsupported = !enhanced
            && canvas == Canvas::Main
            && m.config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc();
        let video_limits = dest.platform.video_limits_exceeded(m.config.canvas_size(canvas), m.config.video.fps);
        let over_bitrate = !enhanced && m.config.canvas_bitrate(canvas) > dest.platform.max_bitrate_kbps();
        let (status, status_color, detail): (String, Hsla, Option<String>) = match stat.and_then(|s| Some((s, s.state.clone()?))) {
            Some((s, DestState::Live)) => {
                let dropped = if s.dropped_frames > 0 {
                    trf!(" · {} descartados por red", " · {} network drops", s.dropped_frames)
                } else {
                    String::new()
                };
                // En modo prueba Twitch recibe la emisión pero no la publica.
                let on_air =
                    if s.test_mode { tr("Prueba (no público)", "Test (not public)") } else { tr("En vivo", "Live") };
                let live = format!("{on_air} · {} kbps{dropped}", s.kbps);
                match enhanced_state {
                    Some(EnhancedState::Active { summary, warning }) => (
                        format!("{on_air} · Enhanced · {} kbps{dropped}", s.kbps),
                        palette::ok(),
                        Some(match warning {
                            Some(w) => format!("Enhanced Broadcasting: {summary}\n{w}"),
                            None => format!("Enhanced Broadcasting: {summary}"),
                        }),
                    ),
                    Some(EnhancedState::Fallback(reason)) => (
                        live,
                        palette::warn(),
                        Some(trf!(
                            "Enhanced Broadcasting no disponible ({reason}). Twitch recibe la emisión normal.",
                            "Enhanced Broadcasting unavailable ({reason}). Twitch gets the regular stream."
                        )),
                    ),
                    _ => (live, palette::ok(), None),
                }
            }
            Some((_, DestState::Connecting)) if enhanced_state == Some(EnhancedState::Preparing) => {
                (tr("Pidiendo calidades a Twitch…", "Asking Twitch for qualities…").into(), palette::warn(), None)
            }
            Some((_, DestState::Connecting)) => (tr("Conectando…", "Connecting…").into(), palette::warn(), None),
            Some((_, DestState::Reconnecting { attempt, error })) => (
                trf!("Reconectando (intento {attempt})", "Reconnecting (attempt {attempt})"),
                palette::warn(),
                Some(error),
            ),
            Some((_, DestState::Failed(error))) => ("Error".into(), palette::live(), Some(error)),
            Some((_, DestState::Stopped)) => (tr("Detenido", "Stopped").into(), theme.muted_foreground, None),
            None if !dest.is_configured() => {
                (tr("Falta la clave de emisión", "Stream key missing").into(), theme.muted_foreground, None)
            }
            None if hevc_unsupported && dest.enabled => {
                (tr("No admite HEVC: usa H.264", "No HEVC support: use H.264").into(), palette::warn(), None)
            }
            None if let Some(limits) = video_limits && dest.enabled => {
                (trf!("Sólo admite {limits}", "Only takes {limits}"), palette::warn(), None)
            }
            None if over_bitrate && dest.enabled => (
                trf!(
                    "Listo · el directo irá a {} kbps",
                    "Ready · will stream at {} kbps",
                    m.config.stream_bitrate(canvas)
                ),
                palette::warn(),
                None,
            ),
            None if dest.test_mode() && dest.enabled => {
                (tr("Listo · modo prueba", "Ready · test mode").into(), palette::warn(), None)
            }
            None if enhanced && dest.enabled => (
                tr("Listo · Enhanced Broadcasting", "Ready · Enhanced Broadcasting").into(),
                theme.muted_foreground,
                None,
            ),
            None => (
                if dest.enabled { tr("Listo", "Ready") } else { tr("Desactivado", "Disabled") }.into(),
                theme.muted_foreground,
                None,
            ),
        };
        h_flex()
            .id(("dest", ix))
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .hover(|s| s.bg(palette::row_hover()))
            .when_some(detail, |el, detail| {
                el.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    // Desactivado: logo y textos atenuados; el interruptor queda nítido.
                    .when(!dest.enabled, |el| el.opacity(0.4))
                    .child(crate::ui::platform_logo(dest.platform, theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(dest.name.clone()))
                                    .when(canvas == Canvas::Vertical, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(palette::accent().opacity(0.18))
                                                .text_color(palette::accent())
                                                .text_xs()
                                                .child("Vertical"),
                                        )
                                    }),
                            )
                            .child(div().text_xs().truncate().text_color(status_color).child(status)),
                    ),
            )
            .child(
                Switch::new(("dest-switch", ix))
                    .disabled(m.starting_output())
                    .small()
                    .checked(dest.enabled)
                    .on_change(on(main, move |m, on: &bool, window, cx| m.set_destination_enabled(id, *on, window, cx))),
            )
    }

    pub(super) fn destinations_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let actions = h_flex()
            .child(
                tool("dest-pages", lucide("globe"), tr("Abrir las páginas de los destinos activos", "Open the pages of the active destinations"))
                    .disabled(m.live_pages(cx).is_empty())
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| m.open_live_pages(window, cx))),
            )
            .child(
                tool("dest-config", IconName::Settings2, tr("Configurar destinos", "Set up destinations"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            );
        let rows: Vec<_> =
            m.config.destinations.iter().enumerate().map(|(ix, d)| self.destination_row(ix, d, m, cx)).collect();
        panel("Destinos", "Destinations", actions, v_flex().size_full().p_1().overflow_y_scrollbar().children(rows), cx)
    }

    /// `hold`: fracción rellena del botón de emisión, que se mantiene pulsado.
    pub(super) fn controls_panel(&self, m: &MainView, hold: f32, dock: WeakEntity<Dock>, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let streaming = m.stats.streaming;
        let recording = m.stats.recording;
        let active = m.config.destinations.iter().filter(|d| d.enabled && d.is_configured()).count();
        let stream = hold_button(
            "toggle-stream",
            if streaming { Icon::new(IconName::Square) } else { AppIcon::Radio.icon() },
            match m.controls.starting {
                Some(Starting::Stream) => tr("Preparando transmisión…", "Preparing stream…"),
                Some(Starting::Destination(_)) => tr("Añadiendo destino…", "Adding destination…"),
                _ if streaming => tr("Detener transmisión", "Stop streaming"),
                _ => tr("Iniciar transmisión", "Start streaming"),
            },
            if streaming { palette::live() } else { palette::accent() },
            hold,
            dock,
        );
        // Parar una grabación no necesita confirmación: se detiene al hacer clic.
        let record = Button::new("toggle-record")
            .w_full()
            .icon(if recording { Icon::new(IconName::Square) } else { AppIcon::Record.icon() })
            .disabled(m.starting_output())
            .label(match m.controls.starting {
                Some(Starting::Recording) => tr("Preparando grabación…", "Preparing recording…"),
                _ if recording => tr("Detener grabación", "Stop recording"),
                _ => tr("Iniciar grabación", "Start recording"),
            })
            .map(|b| if recording { b.danger() } else { b.outline() })
            .on_click(on(main, |m, _: &ClickEvent, window, cx| m.toggle_record(window, cx)));
        let summary = format!(
            "{} · {} kbps · AAC {} kbps",
            if m.config.output.encoder.is_hevc() { "HEVC" } else { "H.264" },
            m.config.output.video_bitrate_kbps,
            m.config.output.audio_bitrate_kbps
        );
        let transition = m.config.transition;
        let transition_label = match transition.kind {
            TransitionKind::Cut => transition.kind.label().to_string(),
            kind => format!("{} · {} ms", kind.label(), transition.duration_ms),
        };
        let weak = main.downgrade();
        let transition_menu = Button::new("transition")
            .ghost()
            .small()
            .w_full()
            .icon(AppIcon::Blend.icon())
            .label(transition_label)
            .dropdown_caret(true)
            .tooltip(tr("Transición al cambiar de escena", "Transition between scenes"))
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label(tr("Transición", "Transition"));
                for kind in TransitionKind::ALL {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(kind.label()).checked(kind == transition.kind).on_click(
                        move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(Some(kind), None, cx)).ok();
                        },
                    ));
                }
                menu = menu.separator().label(tr("Duración", "Duration"));
                for ms in TRANSITION_DURATIONS {
                    let weak = weak.clone();
                    let item = PopupMenuItem::new(format!("{ms} ms"))
                        .checked(ms == transition.duration_ms)
                        .disabled(transition.kind == TransitionKind::Cut)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(None, Some(ms), cx)).ok();
                        });
                    menu = menu.item(item);
                }
                menu
            });
        let body = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            // El selector sólo existe para localizar el botón en los tests de clic.
            .child(div().w_full().debug_selector(|| "toggle-stream".into()).child(stream))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_xs()
                    .text_color(if self.hold_hint || active == 0 { palette::warn() } else { theme.muted_foreground })
                    .child(match active {
                        _ if self.hold_hint && streaming => tr("Mantén pulsado para detener", "Hold to stop").to_string(),
                        _ if self.hold_hint => tr("Mantén pulsado para iniciar", "Hold to start").to_string(),
                        0 => tr("Ningún destino activo", "No active destinations").to_string(),
                        1 => tr("Emitirás a 1 destino", "You'll stream to 1 destination").to_string(),
                        n => trf!("Emitirás a {n} destinos a la vez", "You'll stream to {n} destinations at once"),
                    }),
            )
            .when(streaming, |body| {
                let resync = Button::new("resync-stream")
                    .w_full()
                    .small()
                    .outline()
                    .label(tr("Resincronizar audio y vídeo", "Resync audio and video"))
                    .tooltip(tr(
                        "Retoma el directo desde un fotograma clave y realinea el audio",
                        "Restarts the stream from a keyframe and realigns the audio",
                    ))
                    .disabled(!m.stats.dests.iter().any(|d| d.state == Some(DestState::Live)))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        let message = if m.engine.resync_stream() {
                            tr("Resincronización solicitada", "Resync requested")
                        } else {
                            tr("Esperando a que se conecte un destino", "Waiting for a destination to connect")
                        };
                        window.push_notification(Notification::info(message), cx);
                    }));
                body.child(div().w_full().debug_selector(|| "resync-stream".into()).child(resync))
            })
            .child(record)
            .child(div().w_full().debug_selector(|| "transition".into()).child(transition_menu))
            .child(div().flex_1())
            .child(div().w_full().text_center().text_xs().text_color(theme.muted_foreground).child(summary))
            .child(
                Button::new("controls-settings")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Settings)
                    .label(tr("Ajustes", "Settings"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            )
            // Si la columna es demasiado estrecha y el texto ocupa más líneas, se desplaza en vez de recortarse.
            .overflow_y_scrollbar();
        panel("Controles", "Controls", div(), body, cx)
    }
}

/// Botón que hay que mantener pulsado `HOLD_TO_TOGGLE` (iniciar y detener la
/// emisión, para que no se haga por un clic sin querer). En reposo va tintado
/// de `color`; al pulsarlo se rellena de izquierda a derecha y, si se suelta o
/// se sale de él antes de llenarse, se vacía sin hacer nada.
fn hold_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    color: Hsla,
    progress: f32,
    dock: WeakEntity<Dock>,
) -> Stateful<Div> {
    let press = {
        let dock = dock.clone();
        move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            dock.update(cx, |dock, cx| dock.press_stream(window, cx)).ok();
        }
    };
    let release = move |window: &mut Window, cx: &mut App| {
        dock.update(cx, |dock, cx| dock.release_stream(window, cx)).ok();
    };
    let (on_up, on_up_out, on_leave) = (release.clone(), release.clone(), release);
    div()
        .id(id)
        .relative()
        .w_full()
        .h_9()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(color.opacity(0.6))
        .bg(color.opacity(0.18))
        .hover(|el| el.bg(color.opacity(0.26)))
        .text_base()
        .text_color(gpui_kit::white())
        // GPUI recorta en rectángulo: el relleno redondea sus propias esquinas (por dentro del borde).
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(progress))
                .rounded_l(px(5.))
                .when(progress >= 1., |el| el.rounded_r(px(5.)))
                .bg(color),
        )
        .child(
            h_flex()
                .relative()
                .size_full()
                .px_3()
                .gap_2()
                .justify_center()
                .whitespace_nowrap()
                .child(icon)
                .child(div().min_w_0().text_ellipsis().child(label)),
        )
        .on_mouse_down(MouseButton::Left, press)
        .on_mouse_up(MouseButton::Left, move |_, window, cx| on_up(window, cx))
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| on_up_out(window, cx))
        .on_hover(move |hovered, window, cx| {
            if !hovered {
                on_leave(window, cx);
            }
        })
}
