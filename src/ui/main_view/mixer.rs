//! Controles de mezcla y selección de micrófono.

use super::*;

impl Dock {
    /// Tramos de la escala de color de `meters::segments` hasta `db`, con opacidad `alpha`.
    fn meter_scale(db: f32, alpha: f32) -> Div {
        let segments = meters::segments(db);
        let last = segments.len().saturating_sub(1);
        h_flex().size_full().children(segments.into_iter().enumerate().map(|(i, (width, from, to))| {
            div()
                .h_full()
                .w(relative(width))
                .flex_none()
                .when(i == 0, |d| d.rounded_l_full())
                .when(i == last, |d| d.rounded_r_full())
                .bg(meters::segment_fill(from.opacity(alpha), to.opacity(alpha)))
        }))
    }

    /// Par de barras L/R (huecos `slot` y `slot + 1` de `meter_slots`). Activas,
    /// el fondo deja ver tenue la escala de color (verde → amarillo → rojo según
    /// la zona de dB) y el nivel la pinta entera encima; desactivadas o en
    /// silencio, en gris. Aquí sólo se pinta la pista, que no cambia: el nivel
    /// lo pinta `paint_meter_levels` en la posición que se anota aquí.
    fn meter(&self, slot: usize, active: bool, cx: &App) -> Div {
        let theme = cx.theme();
        let bar = |slot: usize| {
            let slots = self.meter_slots.clone();
            let track = div().relative().h(px(4.)).w_full().rounded_full().bg(theme.muted).overflow_hidden();
            track.when(active, |track| track.child(Self::meter_scale(0., 0.2))).child(
                canvas(
                    move |bounds, window, _| {
                        slots.borrow_mut()[slot] = Some((bounds, window.content_mask().bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        };
        v_flex().gap(px(3.)).child(bar(slot)).child(bar(slot + 1))
    }

    /// Selector del micrófono del mezclador. Los dispositivos se vuelven a listar al
    /// abrirlo, así aparece lo que se acabe de enchufar.
    fn mic_device_menu(&self, m: &MainView) -> impl IntoElement {
        let current = m.config.audio.mic_device.clone();
        let label = settings::mic_choices(m.mics.as_deref(), m.default_mic.as_ref(), &current)
            .into_iter()
            .find(|(_, id)| *id == current)
            .map(|(label, _)| label)
            .unwrap_or_default();
        let weak = self.main.downgrade();
        Button::new("mixer-mic-device")
            .ghost()
            .xsmall()
            .max_w_full()
            .icon(IconName::Mic)
            .label(label)
            .dropdown_caret(true)
            .tooltip(tr("Dispositivo de entrada", "Input device"))
            .dropdown_menu(move |mut menu, _, cx| {
                // Usa la caché refrescada cada segundo en segundo plano para no bloquear
                // el hilo de la UI en CoreAudio al abrir el menú.
                let (mics, default, current) = weak
                    .read_with(cx, |m, _| (m.mics.clone(), m.default_mic.clone(), m.config.audio.mic_device.clone()))
                    .unwrap_or_default();
                for (label, id) in settings::mic_choices(mics.as_deref(), default.as_ref(), &current) {
                    let weak = weak.clone();
                    let checked = id == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| {
                            m.config.audio.mic_device = id.clone();
                            m.audio_changed(cx);
                        })
                        .ok();
                    }));
                }
                menu
            })
    }

    pub(super) fn mixer_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let audio = &m.config.audio;
        let meters = self.meters.read(cx);
        let channel = |id: &'static str,
                       name: &'static str,
                       source: AnyElement,
                       enabled: bool,
                       muted: bool,
                       volume: f32,
                       live: bool,
                       clipping: bool,
                       slot: usize,
                       slider: &Entity<SliderState>,
                       icons: (Icon, Icon),
                       toggle: fn(&mut MainView),
                       enable: fn(&mut MainView)| {
            let db = if volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20. * volume.log10()) };
            let state = if !enabled {
                tr("desactivado", "disabled")
            } else if live {
                ""
            } else {
                tr("sin señal", "no signal")
            };
            // Lo que llega recortado del dispositivo no se puede reparar aquí.
            let clipping = enabled && live && clipping;
            v_flex()
                .gap_1p5()
                .px_3()
                .py_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().text_sm().child(name))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(state))
                                .when(clipping, |el| {
                                    el.child(
                                        div()
                                            .id((id, 2usize))
                                            .text_xs()
                                            .text_color(palette::live())
                                            .child(tr("satura", "clipping"))
                                            .tooltip(|window, cx| {
                                                Tooltip::new(tr(
                                                    "La señal ya llega recortada del micrófono o de la interfaz. \
                                                     Baja su ganancia de entrada (o el volumen de entrada en \
                                                     Ajustes del Sistema → Sonido) hasta que deje de aparecer.",
                                                    "The signal is already clipped when it leaves the microphone \
                                                     or the interface. Lower its input gain (or the input volume \
                                                     in System Settings → Sound) until this goes away.",
                                                ))
                                                .build(window, cx)
                                            }),
                                    )
                                }),
                        )
                        .when(!enabled, |el| {
                            el.child(Button::new((id, 1usize)).xsmall().outline().label(tr("Activar", "Enable")).on_click(on(
                                main,
                                move |m, _: &ClickEvent, _, cx| {
                                    enable(m);
                                    m.audio_changed(cx);
                                },
                            )))
                        })
                        .when(enabled, |el| el.child(div().text_xs().text_color(theme.muted_foreground).child(db))),
                )
                .child(source)
                .child(self.meter(slot, enabled && !muted, cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(id)
                                .ghost()
                                .xsmall()
                                .icon(if muted { icons.1 } else { icons.0 })
                                .when(muted, |b| b.text_color(palette::live()))
                                .tooltip(if muted { tr("Activar sonido", "Unmute") } else { tr("Silenciar", "Mute") })
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                                    toggle(m);
                                    m.audio_changed(cx);
                                })),
                        )
                        .child(div().flex_1().child(Slider::new(slider).disabled(!enabled))),
                )
        };
        let body = v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(channel(
                "mute-mic",
                tr("Micrófono", "Microphone"),
                // El selector sólo existe para localizar el desplegable en los tests de clic.
                h_flex().min_w_0().debug_selector(|| "mixer-mic-device".into()).child(self.mic_device_menu(m)).into_any_element(),
                audio.mic_enabled,
                audio.mic_muted,
                audio.mic_volume,
                meters.mic_live,
                meters.mic_clipping,
                0,
                &m.mic_slider,
                (Icon::new(IconName::Mic), AppIcon::MicOff.icon()),
                |m| m.config.audio.mic_muted = !m.config.audio.mic_muted,
                |m| m.config.audio.mic_enabled = true,
            ))
            .child(div().h(px(1.)).mx_3().bg(theme.border))
            .child(channel(
                "mute-system",
                tr("Audio del sistema", "System audio"),
                // No hay dispositivo que elegir: se captura la mezcla de todo el Mac.
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(tr(
                        "Todo lo que suena en el Mac (excepto Midulive)",
                        "Everything playing on the Mac (except Midulive)",
                    ))
                    .into_any_element(),
                audio.system_enabled,
                audio.system_muted,
                audio.system_volume,
                meters.system_live,
                false,
                2,
                &m.system_slider,
                (AppIcon::Volume.icon(), AppIcon::VolumeOff.icon()),
                |m| m.config.audio.system_muted = !m.config.audio.system_muted,
                |m| m.config.audio.system_enabled = true,
            ))
            .child(div().h(px(1.)).mx_3().bg(theme.border))
            .child(
                v_flex()
                    .gap_1p5()
                    .px_3()
                    .py_2()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(tr("Salida (máster)", "Output (master)")))
                    .child(self.meter(4, true, cx)),
            );
        panel("Mezclador de audio", "Audio mixer", div(), body, cx)
    }
}
