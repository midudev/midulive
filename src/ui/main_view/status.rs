//! Barra de estado y diagnóstico de las salidas.

use super::*;

/// Barra de estado: vista cacheada propia, que se repinta cada segundo (CPU,
/// memoria, fps) sin reconstruir el resto de la ventana.
pub(super) struct StatusBar {
    main: Entity<MainView>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    pub(super) renders: usize,
    _subs: [Subscription; 2],
}

impl StatusBar {
    pub(super) fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let ticker = main.read(cx).ticker.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&ticker, |_, _, cx| cx.notify())];
        Self {
            main,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for StatusBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // Vista cacheada: se maqueta como raíz y necesita su ancho explícito.
        status_bar(&self.main, cx).w_full()
    }
}

/// La sesión sigue activa durante los reintentos, aunque no esté publicando.
pub(in crate::ui) fn stream_indicator(stats: &Stats) -> (String, Hsla) {
    let total = stats.dests.len();
    let mut live = 0;
    let mut public = false;
    let mut connecting = false;
    let mut retrying = false;
    for dest in &stats.dests {
        match dest.state {
            Some(DestState::Live) => {
                live += 1;
                public |= !dest.test_mode;
            }
            Some(DestState::Connecting) => connecting = true,
            Some(DestState::Reconnecting { .. }) => retrying = true,
            _ => {}
        }
    }
    if live == 0 {
        return if retrying {
            (tr("Reconectando…", "Reconnecting…").into(), palette::warn())
        } else if connecting {
            (tr("Conectando…", "Connecting…").into(), palette::warn())
        } else {
            (tr("Sin conexión", "Disconnected").into(), palette::live())
        };
    }
    let clock = format_clock(stats.stream_secs);
    if live < total {
        (trf!("{live}/{total} conectados  {clock}", "{live}/{total} connected  {clock}"), palette::warn())
    } else if public {
        (trf!("EN VIVO  {clock}", "LIVE  {clock}"), palette::live())
    } else {
        (trf!("PRUEBA  {clock}", "TEST  {clock}"), palette::warn())
    }
}

/// No se suman los descartes de etapas con unidades distintas.
fn loss_detail(s: &Stats, config: &Config) -> String {
    let l = s.losses;
    let mut lines = vec![
        trf!("Composición · Ciclos omitidos {} · Fotogramas fallidos {}",
             "Composition · Skipped ticks {} · Failed frames {}", l.composition_skipped, l.composition_failed),
        trf!("Codificación · Fotogramas fallidos {} · Tardíos {}",
             "Encoding · Failed frames {} · Late frames {}", l.encoding_failed, l.encoding_late),
        trf!("Red · Descartados {} de {} ({:.1} %)",
             "Network · Dropped frames {} of {} ({:.1} %)", l.network_dropped, l.network_total, l.network_percent()),
    ];
    for d in &s.dests {
        if let Some(dest) = config.destinations.iter().find(|dest| dest.id == d.id) {
            let pct = d.dropped_frames as f64 * 100. / d.total_frames.max(1) as f64;
            lines.push(format!("  {} · {} / {} ({pct:.1} %)", dest.name, d.dropped_frames, d.total_frames));
        }
    }
    lines.push(trf!("Grabación · Paquetes perdidos {}", "Recording · Dropped packets {}", l.recording_packets));
    lines.join("\n")
}

fn loss_summary(s: &Stats) -> String {
    let l = s.losses;
    let mut parts = Vec::new();
    if l.composition_skipped > 0 || l.composition_failed > 0 {
        parts.push(tr("Composición", "Composition").to_string());
    }
    if l.encoding_failed > 0 || l.encoding_late > 0 {
        parts.push(tr("Codificación", "Encoding").to_string());
    }
    if l.network_dropped > 0 {
        parts.push(trf!("Red {:.1} %", "Network {:.1} %", l.network_percent()));
    }
    if l.recording_packets > 0 {
        parts.push(format!("REC {}", l.recording_packets));
    }
    parts.join(" · ")
}

/// Barra de estado: emisión, grabación, avisos y rendimiento.
fn status_bar(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let theme = cx.theme();
    let s = &m.stats;
    fn item(icon: Option<Icon>, text: impl IntoElement, color: Hsla) -> Div {
        h_flex()
            .gap_1p5()
            .text_color(color)
            .when_some(icon, |el, icon| el.child(icon.xsmall()))
            .child(text)
    }
    let muted = theme.muted_foreground;
    h_flex()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        // El selector sólo existe para comprobar en los tests que ocupa todo el ancho.
        .debug_selector(|| "status-bar".into())
        .px_3()
        .gap_4()
        .text_xs()
        .font_features(crate::ui::tabular_figures())
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.title_bar)
        .child(if s.streaming {
            let (label, color) = stream_indicator(s);
            item(Some(AppIcon::Radio.icon()), label, color)
        } else {
            item(Some(AppIcon::Radio.icon()), tr("Sin emisión", "Not streaming"), muted)
        })
        .when(s.recording, |el| {
            el.child(item(
                Some(AppIcon::Record.icon()),
                steady(
                    format!("REC {} · {}", format_clock(s.record_secs), format_bytes(s.record_bytes)),
                    "REC 00:00:00 · 000.0 MB",
                ),
                palette::live(),
            ))
        })
        .when(m.config.read_only || m.save_failed.load(std::sync::atomic::Ordering::Acquire), |el| {
            let text = if m.config.read_only {
                tr("Perfil de solo lectura", "Read-only profile")
            } else {
                tr("Error al guardar el perfil", "Could not save profile")
            };
            el.child(item(Some(Icon::new(IconName::TriangleAlert)), text, palette::warn()))
        })
        .when_some(s.record_error.clone(), |el, error| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Grabación: {error}", "Recording: {error}"),
                palette::live(),
            ))
        })
        .child(div().flex_1())
        .when(m.viewers != Viewers::default(), |el| {
            let viewers = m.viewers;
            let count = |platform: Platform, n: u64| {
                h_flex()
                    .gap_1()
                    .child(crate::ui::platform_logo_sized(platform, 12., muted))
                    .child(format_count(n))
            };
            el.child(
                h_flex()
                    .id("viewers")
                    .gap_2()
                    .text_color(theme.foreground)
                    .child(Icon::new(IconName::Eye).xsmall().text_color(muted))
                    .when_some(viewers.twitch, |el, n| el.child(count(Platform::Twitch, n)))
                    .when_some(viewers.youtube, |el, n| el.child(count(Platform::YouTube, n)))
                    .tooltip(move |window, cx| {
                        let total = viewers.twitch.unwrap_or(0) + viewers.youtube.unwrap_or(0);
                        Tooltip::new(trf!("Espectadores en directo: {}", "Live viewers: {}", format_count(total)))
                            .build(window, cx)
                    }),
            )
        })
        .children(s.bitrates.iter().filter(|b| b.current < b.target).map(|b| {
            let canvas = if m.config.vertical.enabled { format!(" ({})", b.canvas.label().to_lowercase()) } else { String::new() };
            item(
                Some(Icon::new(IconName::Network)),
                trf!("Bitrate reducido{canvas}: {} / {} kbps", "Reduced bitrate{canvas}: {} / {} kbps", b.current, b.target),
                palette::warn(),
            )
        }))
        // Sólo si se ha perdido alguno: a cero no dice nada.
        .when(s.losses.any(), |el| {
            let detail = loss_detail(s, &m.config);
            let color = if s.losses.network_percent() >= 5. { palette::live() } else { palette::warn() };
            el.child(
                item(Some(Icon::new(IconName::TriangleAlert)), loss_summary(s), color)
                    .id("dropped-frames")
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)),
            )
        })
        .when(s.streaming, |el| {
            el.child(item(Some(Icon::new(IconName::Network)), steady(format!("{} kbps", s.total_kbps), "00000 kbps"), muted))
        })
        .child(fps_status(main, cx))
        .child(crate::ui::gpu::status_item(main, cx))
        .child(item(Some(Icon::new(IconName::Cpu)), steady(format!("{:.1} %", s.cpu_percent), "000.0 %"), muted))
        .child(item(Some(Icon::new(IconName::MemoryStick)), steady(format!("{:.0} MB", s.mem_mb), "0000 MB"), muted))
}

/// Fps de la barra de estado: los que da el render y, al hacer clic, un menú
/// para elegir los del lienzo y el modo ahorro del preview.
fn fps_status(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let video = m.config.video.clone();
    let live = m.is_live();
    let eco = video.eco_preview && video.fps > 30;
    let tooltip = if eco {
        trf!(
            "Preview en modo ahorro: hasta 30 fps.\nLa emisión y la grabación van a {} fps. Haz clic para cambiarlo.",
            "Eco preview: up to 30 fps.\nThe stream and the recording run at {} fps. Click to change it.",
            video.fps
        )
    } else if live {
        trf!(
            "Lienzo a {} fps. Detén la emisión y la grabación para cambiarlos.",
            "Canvas at {} fps. Stop streaming and recording to change it.",
            video.fps
        )
    } else {
        trf!("Lienzo a {} fps. Haz clic para cambiarlos.", "Canvas at {} fps. Click to change it.", video.fps)
    };
    let tooltip = if live {
        format!("{tooltip}\n\n{}", loss_detail(&m.stats, &m.config))
    } else {
        tooltip
    };
    let weak = main.downgrade();
    let button = Button::new("fps-status")
        .ghost()
        .xsmall()
        .child(steady(format!("{:.0} fps", m.stats.render_fps), "00 fps"))
        .when(eco, |el| el.child(tr("· ahorro", "· eco")))
        .text_color(cx.theme().muted_foreground)
        .tooltip(tooltip)
        // La barra está al pie de la ventana: el menú se abre hacia arriba.
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            menu = menu.label(tr("Fotogramas por segundo", "Frames per second"));
            for fps in FRAME_RATES {
                let weak = weak.clone();
                let item = PopupMenuItem::new(format!("{fps} fps"))
                    .checked(fps == video.fps)
                    .disabled(live)
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_fps(fps, cx)).ok();
                    });
                menu = menu.item(item);
            }
            if live {
                menu = menu.label(tr(
                    "Detén la emisión y la grabación para cambiarlos",
                    "Stop streaming and recording to change it",
                ));
            }
            let weak = weak.clone();
            menu.separator().item(
                PopupMenuItem::new(tr("Preview en modo ahorro (30 fps)", "Eco preview (30 fps)")).checked(video.eco_preview).on_click(
                    move |_, _, cx| {
                        weak.update(cx, |m, cx| m.toggle_eco_preview(cx)).ok();
                    },
                ),
            )
        });
    // El selector sólo existe para localizar el botón en los tests de clic.
    div().debug_selector(|| "fps-status".into()).child(button)
}

#[core::prelude::v1::test]
fn loss_details_keep_stage_units_and_only_use_network_frames_for_percentages() {
    let mut stats = Stats::default();
    assert!(!stats.losses.any());
    assert_eq!(stats.losses.network_percent(), 0.);
    stats.losses.composition_skipped = 3;
    stats.losses.composition_failed = 1;
    stats.losses.encoding_failed = 2;
    stats.losses.encoding_late = 4;
    stats.losses.network_dropped = 5;
    stats.losses.network_total = 200;
    stats.losses.recording_packets = 7;
    let detail = loss_detail(&stats, &Config::default());
    assert!(detail.contains("Ciclos omitidos 3 · Fotogramas fallidos 1"));
    assert!(detail.contains("Fotogramas fallidos 2 · Tardíos 4"));
    assert!(detail.contains("Descartados 5 de 200 (2.5 %)"));
    assert!(detail.contains("Paquetes perdidos 7"));
    assert!(stats.losses.any());
    assert_eq!(loss_summary(&stats), "Composición · Codificación · Red 2.5 % · REC 7");
}
