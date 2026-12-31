//! Tarjetas dibujadas por adelantado: el mensaje destacado, las alertas de Twitch
//! y el siguiente segundo de las cuentas atrás.
//!
//! Medir y pintar una lleva de 2 a 15 ms, buena parte de un fotograma a 60 fps. Se
//! hace en otro hilo y el de composición sólo la recoge. Si alguna no llega a
//! tiempo, la dibuja él: nunca falta.

use super::*;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

static QUEUE: std::sync::LazyLock<DispatchRetained<DispatchQueue>> =
    std::sync::LazyLock::new(|| DispatchQueue::new("dev.midu.midulive.cards", None));

/// Lo que se guarda una tarjeta que al final nadie recoge (se pausó la cuenta
/// atrás, se quitó la fuente).
const UNUSED: Duration = Duration::from_secs(5);
/// Lo máximo que un mensaje o una alerta esperan a sus tarjetas.
const PATIENCE: Duration = Duration::from_millis(250);

/// Tarjeta encargada para una fuente.
pub(super) struct Upcoming {
    source: u64,
    kind: SourceKind,
    detail: ImageDetail,
    asked: Instant,
    job: Option<Receiver<Option<PixelBuffer>>>,
    buffer: Option<PixelBuffer>,
}

impl Upcoming {
    fn drawn(&mut self) -> bool {
        match self.job.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => return false,
            Some(Ok(buffer)) => (self.buffer, self.job) = (buffer, None),
            Some(Err(TryRecvError::Disconnected)) => self.job = None,
            None => {}
        }
        true
    }

    fn is_for(&self, source: &Source, detail: &ImageDetail) -> bool {
        self.source == source.id && self.detail == *detail && self.kind == source.kind
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.asked) >= UNUSED
    }
}

impl Compositor {
    /// Encarga la tarjeta con la que `source` enseñará `detail`. Devuelve si hay
    /// que esperarla (no está ya dibujada).
    fn prepare(&self, source: &Source, detail: ImageDetail) -> bool {
        let images = &mut *self.cache.borrow_mut();
        if images.entries.get(&source.id).is_some_and(|e| e.iter().any(|e| e.detail == detail && e.kind == source.kind)) {
            return false;
        }
        if let Some(card) = images.upcoming.iter_mut().find(|card| card.is_for(source, &detail)) {
            return !card.drawn();
        }
        let (tx, rx) = sync_channel(1);
        let (kind, shown) = (source.kind.clone(), detail.clone());
        QUEUE.exec_async(move || _ = tx.send(draw_card(&kind, &shown, &mut None)));
        images.upcoming.push(Upcoming {
            source: source.id, kind: source.kind.clone(), detail, asked: self.clock, job: Some(rx), buffer: None,
        });
        true
    }

    /// La tarjeta encargada para `source`, si ya está dibujada.
    pub(super) fn take_upcoming(&self, source: &Source, detail: &ImageDetail) -> Option<PixelBuffer> {
        let upcoming = &mut self.cache.borrow_mut().upcoming;
        let index = upcoming.iter().position(|card| card.is_for(source, detail))?;
        if upcoming[index].drawn() { upcoming.swap_remove(index).buffer } else { None }
    }

    /// El siguiente segundo de una cuenta atrás en marcha.
    pub(super) fn prepare_next_second(&self, source: &Source, countdown: &Countdown, now_ms: u64) {
        if countdown.is_running(now_ms)
            && let Some(seconds) = countdown.remaining_secs(now_ms).checked_sub(1)
        {
            self.prepare(source, ImageDetail::Countdown { seconds, finished: seconds == 0 });
        }
    }

    /// Las tarjetas con las que `scene` enseñará ese mensaje o esa alerta.
    /// Devuelve si hay que esperar a alguna.
    fn prepare_cards(&self, scene: &Scene, chat: Option<&Arc<ChatHighlight>>, alert: Option<&Arc<TwitchAlert>>) -> bool {
        let mut waiting = false;
        for source in scene.sources.iter().filter(|source| composed(source)) {
            let detail = match (&source.kind, chat, alert) {
                (SourceKind::Chat(_), Some(chat), _) => ImageDetail::Chat(chat.clone(), chat_wrap(source)),
                (SourceKind::TwitchAlerts(style), _, Some(alert)) if alert.test || style.shows(alert.event) => {
                    ImageDetail::TwitchAlert(alert.clone(), twitch_alerts::alert_wrap(source))
                }
                _ => continue,
            };
            waiting |= self.prepare(source, detail);
        }
        waiting
    }

    /// ¿Están dibujadas todas las de mensajes y alertas?
    fn cards_drawn(&self) -> bool {
        self.cache.borrow_mut().upcoming.iter_mut()
            .filter(|card| matches!(card.detail, ImageDetail::Chat(..) | ImageDetail::TwitchAlert(..)))
            .all(Upcoming::drawn)
    }
}

/// El mensaje destacado y la alerta que se ven. Uno nuevo espera a que sus
/// tarjetas estén dibujadas (uno o dos fotogramas) y mientras sigue el anterior;
/// quitarlo es inmediato.
#[derive(Default)]
pub struct Relay {
    chat: Turn<ChatHighlight>,
    alert: Turn<TwitchAlert>,
}

struct Turn<T> {
    shown: Option<Arc<T>>,
    /// El que espera y desde cuándo.
    waiting: Option<(Arc<T>, Instant)>,
}

impl<T> Default for Turn<T> {
    fn default() -> Self {
        Self { shown: None, waiting: None }
    }
}

impl<T: PartialEq> Turn<T> {
    fn next(&mut self, wanted: Option<Arc<T>>, now: Instant, drawn: bool, prepare: impl FnOnce(&Arc<T>) -> bool) -> Option<Arc<T>> {
        let settled = match (&wanted, &self.waiting) {
            (None, _) => true,
            (Some(new), _) if self.shown.as_ref() == Some(new) => true,
            (Some(new), Some((waiting, since))) if waiting == new => drawn || now.saturating_duration_since(*since) >= PATIENCE,
            (Some(new), _) => {
                let wait = prepare(new);
                self.waiting = wait.then(|| (new.clone(), now));
                !wait
            }
        };
        if settled {
            (self.shown, self.waiting) = (wanted, None);
        }
        self.shown.clone()
    }
}

impl Relay {
    /// ¿Puede salir ya el que esperaba? Entonces hay que volver a llamar a `next`.
    pub fn due(&self, comp: &Compositor, now: Instant) -> bool {
        let since = [self.chat.waiting.as_ref().map(|w| w.1), self.alert.waiting.as_ref().map(|w| w.1)];
        let since = since.into_iter().flatten().min();
        since.is_some_and(|since| comp.cards_drawn() || now.saturating_duration_since(since) >= PATIENCE)
    }

    /// El mensaje y la alerta que tocan en `now`, dado lo que se ha pedido enseñar.
    /// `layouts`: las escenas que los pintarán, como se ven en cada lienzo.
    pub fn next(
        &mut self,
        comp: &Compositor,
        (chat, alert): (Option<Arc<ChatHighlight>>, Option<Arc<TwitchAlert>>),
        now: Instant,
        layouts: impl Fn() -> Vec<Scene>,
    ) -> (Option<Arc<ChatHighlight>>, Option<Arc<TwitchAlert>>) {
        let drawn = comp.cards_drawn();
        // Sin cortocircuito: hay que encargarlas todas.
        let prepare = |chat: Option<&Arc<ChatHighlight>>, alert: Option<&Arc<TwitchAlert>>| {
            layouts().iter().fold(false, |wait, scene| comp.prepare_cards(scene, chat, alert) | wait)
        };
        (
            self.chat.next(chat, now, drawn, |chat| prepare(Some(chat), None)),
            self.alert.next(alert, now, drawn, |alert| prepare(None, Some(alert))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CountdownState, TwitchAlertStyle};

    fn compositor() -> Compositor {
        let mut comp = Compositor::new(MetalResources::prepare().unwrap());
        comp.set_canvas(1920, 1080);
        comp
    }

    fn scene(kind: SourceKind) -> Scene {
        let mut scene = Scene::new("Prueba");
        scene.sources.push(Source::new("Tarjeta", kind, (900, 400)));
        scene
    }

    fn chat(key: u64) -> Arc<ChatHighlight> {
        let text = format!("Mensaje {key} con bastante texto para que ocupe más de una línea en la tarjeta del directo");
        Arc::new(ChatHighlight { key, name: "midu".into(), color: 0xFF7755, text, ..Default::default() })
    }

    fn alert(key: u64) -> Arc<TwitchAlert> {
        Arc::new(TwitchAlert { key, name: "midu".into(), title: "Suscripción de nivel 1".into(), text: "¡Hola!".into(), ..Default::default() })
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "la tarjeta no llega");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// La primera capa con imagen (las tarjetas llevan antes su sombra).
    fn card(layers: Vec<Layer>) -> PixelBuffer {
        let raster = layers.into_iter().find_map(|l| match l.content {
            LayerContent::Frame(frame) => Some(frame.buffer().clone()),
            _ => None,
        });
        raster.expect("sin tarjeta")
    }

    fn pixels(buffer: &PixelBuffer) -> Vec<u8> {
        let lock = buffer.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        (0..buffer.height()).flat_map(|y| plane.row(y, buffer.width() * 4).to_vec()).collect()
    }

    #[test]
    fn a_new_message_waits_for_its_card_and_looks_the_same() {
        objc2::rc::autoreleasepool(|_| {
            let scene = scene(SourceKind::Chat(Default::default()));
            let keep = HashMap::from([(scene.sources[0].id, true)]);
            let mut comp = compositor();
            let mut relay = Relay::default();
            let start = Instant::now();
            let layouts = || vec![scene.clone()];
            // Hasta que su tarjeta está dibujada no se enseña.
            assert_eq!(relay.next(&comp, (Some(chat(1)), None), start, layouts).0, None);
            wait_for(|| relay.due(&comp, start));
            assert_eq!(relay.next(&comp, (Some(chat(1)), None), start, layouts).0, Some(chat(1)));
            assert!(!relay.due(&comp, start), "ya no espera nadie");
            let prepared = comp.cache.borrow().upcoming[0].buffer.clone().expect("dibujada");
            comp.retain_sources(&keep, Some(chat(1)));
            assert!(card(comp.compose(&scene, |_| None)) == prepared, "usa la que ya estaba dibujada");
            assert!(comp.cache.borrow().upcoming.is_empty());
            // Es idéntica a la que dibujaría el hilo de composición.
            let mut direct = compositor();
            direct.retain_sources(&keep, Some(chat(1)));
            assert!(pixels(&card(direct.compose(&scene, |_| None))) == pixels(&prepared));

            // Con otro mensaje, el anterior sigue hasta que el nuevo está listo.
            assert_eq!(relay.next(&comp, (Some(chat(2)), None), start, layouts).0, Some(chat(1)));
            // Quitarlo no espera a nada.
            assert_eq!(relay.next(&comp, (None, None), start, layouts).0, None);
            assert!(!relay.due(&comp, start));
        });
    }

    #[test]
    fn nobody_waits_without_a_source_nor_forever() {
        objc2::rc::autoreleasepool(|_| {
            let comp = compositor();
            let mut relay = Relay::default();
            let start = Instant::now();
            let mut hidden = scene(SourceKind::Chat(Default::default()));
            hidden.sources[0].visible = false;
            assert_eq!(relay.next(&comp, (Some(chat(1)), Some(alert(1))), start, || vec![hidden.clone()]), (Some(chat(1)), Some(alert(1))));

            // Si la cola se atasca, sale igualmente y la dibuja el compositor.
            let scene = scene(SourceKind::Chat(Default::default()));
            let (stuck, rx) = sync_channel(1);
            comp.cache.borrow_mut().upcoming.push(Upcoming {
                source: scene.sources[0].id,
                kind: scene.sources[0].kind.clone(),
                detail: ImageDetail::Chat(chat(2), chat_wrap(&scene.sources[0])),
                asked: start,
                job: Some(rx),
                buffer: None,
            });
            assert_eq!(relay.next(&comp, (Some(chat(2)), Some(alert(1))), start, || vec![scene.clone()]).0, Some(chat(1)));
            assert!(!relay.due(&comp, start + PATIENCE / 2));
            assert!(relay.due(&comp, start + PATIENCE));
            assert_eq!(relay.next(&comp, (Some(chat(2)), None), start + PATIENCE, || vec![scene.clone()]).0, Some(chat(2)));
            assert!(comp.take_upcoming(&scene.sources[0], &ImageDetail::Chat(chat(2), chat_wrap(&scene.sources[0]))).is_none());
            drop(stuck);
        });
    }

    #[test]
    fn alerts_are_only_prepared_for_the_sources_that_show_them() {
        objc2::rc::autoreleasepool(|_| {
            let comp = compositor();
            let mut relay = Relay::default();
            let start = Instant::now();
            let quiet = scene(SourceKind::TwitchAlerts(TwitchAlertStyle { subscriptions: false, ..Default::default() }));
            assert_eq!(relay.next(&comp, (None, Some(alert(1))), start, || vec![quiet.clone()]).1, Some(alert(1)));
            assert!(comp.cache.borrow().upcoming.is_empty(), "no la enseña: no hay nada que dibujar");
            // La prueba del editor se ve siempre.
            let test = Arc::new(TwitchAlert { test: true, ..(*alert(2)).clone() });
            assert_eq!(relay.next(&comp, (None, Some(test.clone())), start, || vec![quiet.clone()]).1, Some(alert(1)));
            wait_for(|| relay.due(&comp, start));
            assert_eq!(relay.next(&comp, (None, Some(test.clone())), start, || vec![quiet.clone()]).1, Some(test));
        });
    }

    #[test]
    fn a_countdown_has_its_next_second_ready() {
        objc2::rc::autoreleasepool(|_| {
            const END: u64 = 1_000_000;
            let running = |state| {
                let mut countdown = Countdown { duration_secs: 60, state, ..Default::default() };
                countdown.style.end_text = "¡Empezamos!".into();
                countdown
            };
            let countdown = running(CountdownState::Running { ends_at_ms: END });
            let mut scene = scene(SourceKind::Countdown(countdown.clone()));
            let (mut comp, mut direct) = (compositor(), compositor());
            comp.compose_at(&scene, END - 3_000, |_| None);
            for left in [2, 1, 0] {
                wait_for(|| comp.cache.borrow_mut().upcoming.iter_mut().all(Upcoming::drawn));
                let next = comp.cache.borrow().upcoming[0].buffer.clone().expect("dibujada");
                let now = END - left * 1_000;
                assert!(card(comp.compose_at(&scene, now, |_| None)) == next, "quedan {left} s");
                assert!(pixels(&card(direct.compose_at(&scene, now, |_| None))) == pixels(&next), "quedan {left} s");
                assert_eq!(comp.cache.borrow().entries[&scene.sources[0].id].len(), 1, "el segundo anterior se suelta");
            }
            assert!(comp.cache.borrow().upcoming.is_empty(), "ha terminado: no viene otro");

            // Al pausarla, la que estaba preparada se suelta sola.
            comp.compose_at(&scene, END - 30_000, |_| None);
            scene.sources[0].kind = SourceKind::Countdown(running(CountdownState::Paused { remaining_ms: 30_000 }));
            comp.compose_at(&scene, END - 30_000, |_| None);
            assert_eq!(comp.cache.borrow().upcoming.len(), 1);
            comp.trim_hidden(comp.clock + UNUSED);
            assert!(comp.cache.borrow().upcoming.is_empty());
        });
    }
}
