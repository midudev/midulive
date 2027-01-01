//! Chat combinado (Twitch + YouTube) y el mensaje que se muestra en el directo.
//! Twitch y YouTube añaden aquí sus mensajes; el panel lateral los pinta.

use super::main_view::MainView;
use super::twitch::Twitch;
use super::{AppIcon, palette};
use crate::config::{ChatHighlight, ChatMessage, Platform, UiSettings};
use crate::engine::Engine;
use crate::i18n::tr;
use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

mod twitch_alerts;

/// Mensajes que se conservan (los más antiguos se descartan).
const MAX_LINES: usize = 500;
const EVENT_BATCH: usize = 64;
/// Lo que se juntan los eventos que llegan detrás de una tanda: cada una repinta
/// la ventana entera, y en un chat animado llegarían de uno en uno.
const BATCH_GAP: Duration = Duration::from_millis(100);
/// Mensajes de cada plataforma que reciben las fuentes «Chat»: más de los que caben.
const FEED_LINES: usize = 50;

/// Lo que tarda en quitarse solo un aviso fijado, desde que llega.
pub const ALERT_TIME: Duration = Duration::from_secs(120);

/// Los lectores de red esperan si la interfaz se retrasa; cada evento mantiene
/// su orden, también los borrados de moderación y los cambios de sesión.
pub(super) fn events<T>() -> (async_channel::Sender<T>, async_channel::Receiver<T>) {
    async_channel::bounded(MAX_LINES)
}

/// Pasa al panel los eventos de `rx` en tandas de hasta `EVENT_BATCH` mientras
/// `alive` diga que la sesión es la misma. El primero llega al momento y los de
/// detrás, juntos cada `BATCH_GAP`. Tras una tanda llena sólo espera un fotograma:
/// durante una raid no se retrasa y la interfaz sigue pintando.
pub(super) fn forward_events<T: 'static, E: 'static>(
    rx: async_channel::Receiver<E>,
    cx: &mut Context<T>,
    alive: impl Fn(&T) -> bool + 'static,
    on_batch: impl Fn(&mut T, std::vec::Drain<'_, E>, &mut Context<T>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let mut batch = Vec::with_capacity(EVENT_BATCH);
        while let Ok(first) = rx.recv().await {
            batch.push(first);
            batch.extend((1..EVENT_BATCH).map_while(|_| rx.try_recv().ok()));
            let full = batch.len() == EVENT_BATCH;
            let delivered = this
                .update(cx, |this, cx| {
                    if !alive(this) {
                        return false;
                    }
                    on_batch(this, batch.drain(..), cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !delivered {
                break;
            }
            let pause = if full { Duration::from_millis(16) } else { BATCH_GAP };
            cx.background_executor().timer(pause).await;
        }
    })
    .detach();
}

pub type BadgeKey = (String, String);

#[derive(Clone, Debug, PartialEq)]
pub enum Badge {
    /// Insignia de Twitch: se pinta con su imagen.
    Twitch(BadgeKey),
    Owner,
    Moderator,
    Member,
    Verified,
}

/// Emoji con imagen dentro del texto de un mensaje.
#[derive(Clone, Debug, PartialEq)]
pub struct Emote {
    /// Qué parte del texto sustituye, en bytes.
    pub range: Range<usize>,
    pub url: String,
}

/// Cabecera de un aviso: suscripción, raid, anuncio…
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub icon: AppIcon,
    pub text: String,
    pub color: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SuperChat {
    /// Importe ya formateado («5,00 €»).
    pub amount: String,
    pub background: u32,
    /// El del texto sobre ese fondo.
    pub color: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Se calcula al recibir el mensaje, con la identidad y el rol de esa sesión.
    pub moderator_alert: bool,
    pub platform: Platform,
    pub id: String,
    /// Login en Twitch, id de canal en YouTube: identifica al autor para borrar sus mensajes.
    pub author: String,
    pub name: String,
    pub color: Option<u32>,
    pub text: String,
    /// `/me` de Twitch: el texto va en cursiva y en el color del autor.
    pub action: bool,
    pub badges: Vec<Badge>,
    pub label: Option<Label>,
    pub super_chat: Option<SuperChat>,
    /// En orden y sin solaparse.
    pub emotes: Vec<Emote>,
    /// URL de la foto del autor (la de Twitch se pide al mostrar el mensaje).
    pub avatar: Option<String>,
}

pub(super) fn mentions_channel(text: &str, handle: &str) -> bool {
    let handle = handle.trim_start_matches('@');
    !handle.is_empty() && text
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '@' | '_' | '-' | '.')))
        .any(|word| word.strip_prefix('@').is_some_and(|s| s.trim_end_matches('.').eq_ignore_ascii_case(handle)))
}

/// Imagen de un emoji.
enum Picture {
    Loading,
    Ready(Arc<Image>, PictureUse),
    Failed(std::time::Instant),
}

#[derive(Default)]
struct PictureUse {
    /// GPUI conserva los bytes. Sólo las tarjetas en uso necesitan una
    /// segunda copia, compartida mientras la referencia débil siga viva.
    bytes: std::cell::RefCell<Option<std::sync::Weak<Vec<u8>>>>,
    /// El panel la ha pintado: GPUI la tiene decodificada y en la GPU.
    painted: std::cell::Cell<bool>,
}

impl Picture {
    fn bytes(&self) -> Option<Arc<Vec<u8>>> {
        match self {
            Self::Loading => Some(Arc::default()),
            Self::Failed(_) => None,
            Self::Ready(image, used) => {
                let mut weak = used.bytes.borrow_mut();
                if let Some(bytes) = weak.as_ref().and_then(std::sync::Weak::upgrade) {
                    return Some(bytes);
                }
                let bytes = Arc::new(image.bytes.clone());
                *weak = Some(Arc::downgrade(&bytes));
                Some(bytes)
            }
        }
    }
}

const IMAGE_BYTES: usize = 16 * 1024 * 1024;
const IMAGE_COUNT: usize = 512;
/// Lo que espera la textura de una imagen descartada: el panel ya se ha
/// repintado sin ella.
const TEXTURE_LINGER: Duration = Duration::from_secs(1);

/// Suelta lo que GPUI guarda de una imagen pintada: lo decodificado y su
/// textura, que no libera por su cuenta.
fn forget_image(image: Arc<Image>, cx: &mut App) {
    let decoded = cx.windows().first().and_then(|window| {
        window.update(cx, |_, window, cx| image.clone().get_render_image(window, cx)).ok().flatten()
    });
    image.remove_asset(cx);
    let Some(decoded) = decoded else { return };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(TEXTURE_LINGER).await;
        cx.update(|cx| cx.drop_image(decoded, None));
    })
    .detach();
}

enum CachedFile {
    Emote(String),
    Avatar(String),
}

pub enum Line {
    Message(Message),
    Notice(String),
    Error(String),
}

pub struct ChatLine {
    /// Identificador estable de la línea (para marcar la que está en el directo).
    pub key: u64,
    pub line: Line,
    pub deleted: bool,
}

/// Posiciones absolutas dentro del historial. Al expulsar una línea no hay
/// que desplazar índices ni recorrer la plataforma que lleva tiempo en silencio.
#[derive(Default)]
struct FeedIndex {
    base: usize,
    twitch: VecDeque<usize>,
    youtube: VecDeque<usize>,
    emotes: HashMap<String, usize>,
}

impl FeedIndex {
    fn append(&mut self, index: usize, line: &ChatLine) {
        let Line::Message(m) = &line.line else { return };
        if line.deleted { return; }
        for emote in &m.emotes {
            if let Some(count) = self.emotes.get_mut(&emote.url) {
                *count += 1;
            } else {
                self.emotes.insert(emote.url.clone(), 1);
            }
        }
        if m.super_chat.is_none() && m.text.trim().is_empty() { return; }
        let positions = match m.platform {
            Platform::Twitch => &mut self.twitch,
            Platform::YouTube => &mut self.youtube,
            _ => return,
        };
        positions.push_back(self.base + index);
    }

    fn discard(&mut self, line: ChatLine) {
        if let Line::Message(m) = line.line && !line.deleted {
            for emote in m.emotes {
                if let Some(n) = self.emotes.get_mut(&emote.url) {
                    *n -= 1;
                    if *n == 0 { self.emotes.remove(&emote.url); }
                }
            }
        }
        self.base += 1;
        for positions in [&mut self.twitch, &mut self.youtube] {
            while positions.front().is_some_and(|&n| n < self.base) { positions.pop_front(); }
        }
    }

    fn rebuild(&mut self, lines: &VecDeque<ChatLine>) {
        self.base = 0;
        self.twitch.clear();
        self.youtube.clear();
        self.emotes.clear();
        for (i, line) in lines.iter().enumerate() { self.append(i, line); }
    }

    fn recent(&self) -> impl Iterator<Item = usize> + '_ {
        let mut a = self.twitch.iter().rev().take(FEED_LINES).peekable();
        let mut b = self.youtube.iter().rev().take(FEED_LINES).peekable();
        std::iter::from_fn(move || {
            let index = if a.peek() > b.peek() { a.next() } else { b.next() }?;
            Some(index - self.base)
        })
    }
}

pub struct Chat {
    main: WeakEntity<MainView>,
    engine: Engine,
    lines: VecDeque<ChatLine>,
    feed: FeedIndex,
    next_key: u64,
    pub scroller: Entity<MessageScrollerState>,
    /// Línea que se muestra ahora en el directo.
    pub on_stream: Option<u64>,
    /// Copia de ese mensaje: en un chat con mucho movimiento la línea sale del
    /// historial enseguida, pero sigue en el directo (y moderarla debe quitarlo).
    on_stream_copy: Option<Message>,
    /// Emojis por URL.
    pictures: HashMap<String, Picture>,
    /// Fotos de los autores que han salido en el directo, por `Message::author`.
    avatars: HashMap<String, Arc<[u8]>>,
    loading_avatars: HashSet<String>,
    cached: VecDeque<(CachedFile, usize)>,
    cached_bytes: usize,
    dirty_emotes: HashSet<String>,
    refresh_pending: bool,
    /// Avisos del moderador sin descartar, con la clave de su línea.
    alerts: Vec<(u64, Message)>,
    /// Ver `UiSettings::chat_zoom` y `UiSettings::twitch_badges`.
    zoom: i32,
    twitch_badges: bool,
    /// Alertas para las fuentes «Alertas de Twitch».
    twitch_alerts: twitch_alerts::AlertQueue,
}

impl Chat {
    pub fn new(main: WeakEntity<MainView>, engine: Engine, ui: &UiSettings, cx: &mut Context<Self>) -> Self {
        Self {
            main,
            engine,
            lines: VecDeque::new(),
            feed: FeedIndex::default(),
            next_key: 1,
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            on_stream: None,
            on_stream_copy: None,
            pictures: HashMap::new(),
            avatars: HashMap::new(),
            loading_avatars: HashSet::new(),
            cached: VecDeque::new(),
            cached_bytes: 0,
            dirty_emotes: HashSet::new(),
            refresh_pending: false,
            alerts: Vec::new(),
            zoom: ui.chat_zoom,
            twitch_badges: ui.twitch_badges,
            twitch_alerts: Default::default(),
        }
    }

    pub fn set_look(&mut self, ui: &UiSettings, cx: &mut Context<Self>) {
        self.zoom = ui.chat_zoom;
        self.twitch_badges = ui.twitch_badges;
        self.scroller.update(cx, |s, cx| s.remeasure(cx));
        cx.notify();
    }

    /// Por cuánto se multiplican los tamaños del chat.
    fn scale(&self) -> f32 {
        1. + self.zoom as f32 * 0.1
    }

    pub fn alerts(&self) -> &[(u64, Message)] {
        &self.alerts
    }

    pub fn dismiss_alert(&mut self, key: u64, cx: &mut Context<Self>) {
        self.alerts.retain(|(k, _)| *k != key);
        cx.notify();
    }

    pub fn lines(&self) -> &VecDeque<ChatLine> {
        &self.lines
    }

    pub fn push(&mut self, line: Line, cx: &mut Context<Self>) {
        self.push_batch(std::iter::once(line), cx);
    }

    /// Añade varios mensajes en una sola operación sobre la lista virtual y un
    /// único `notify` (evita O(N) re-mediciones y notificaciones en raids).
    pub fn push_batch(&mut self, incoming: impl IntoIterator<Item = Line>, cx: &mut Context<Self>) {
        let mut added = 0usize;
        for line in incoming {
            if let Line::Message(message) = &line {
                for emote in &message.emotes {
                    self.load_picture(&emote.url, cx);
                }
            }
            let key = self.next_key;
            self.next_key += 1;
            if let Line::Message(message) = &line
                && message.moderator_alert
            {
                self.alerts.push((key, message.clone()));
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(ALERT_TIME).await;
                    this.update(cx, |this, cx| this.dismiss_alert(key, cx)).ok();
                })
                .detach();
            }
            let item = ChatLine { key, line, deleted: false };
            self.feed.append(self.lines.len(), &item);
            self.lines.push_back(item);
            added += 1;
        }
        if added == 0 {
            return;
        }
        // Si entran más de `MAX_LINES` de golpe, parte de los nuevos ya caen por el principio.
        let prev_len = self.lines.len() - added;
        let total_overflow = self.lines.len().saturating_sub(MAX_LINES);
        for line in self.lines.drain(..total_overflow) {
            self.feed.discard(line);
        }
        let removed_from_prev = total_overflow.min(prev_len);
        let net_added = self.lines.len() - (prev_len - removed_from_prev);
        self.scroller.update(cx, |s, cx| {
            if removed_from_prev > 0 {
                s.splice(0..removed_from_prev, 0, cx);
            }
            if net_added > 0 {
                s.append(net_added, cx);
            }
        });
        self.update_feeds();
        cx.notify();
    }

    /// Reutiliza el contenido anterior por clave. Un emoji que llega sólo
    /// invalida los mensajes que lo contienen. Moderación se aplica al instante.
    pub(super) fn update_feeds(&mut self) {
        let previous = self.engine.chat_messages();
        let dirty = std::mem::take(&mut self.dirty_emotes);
        if !self.engine.wants_chat_feed() {
            if !previous.is_empty() {
                self.engine.set_chat_messages(Vec::new());
            }
            return;
        }
        let mut messages = Vec::with_capacity(previous.len().min(2 * FEED_LINES) + 1);
        let mut cached = previous.iter().rev().peekable();
        for index in self.feed.recent() {
            let line = &self.lines[index];
            let Line::Message(message) = &line.line else { continue };
            while cached.peek().is_some_and(|m| m.content.key > line.key) { cached.next(); }
            let reusable = cached.next_if(|m| m.content.key == line.key)
                .filter(|_| dirty.is_empty() || !message.emotes.iter().any(|e| dirty.contains(&e.url)));
            messages.push(match reusable {
                Some(entry) => entry.clone(),
                None => ChatMessage { platform: message.platform, content: self.highlight(line.key, message).into() },
            });
        }
        messages.reverse();
        if previous.len() != messages.len() || previous.iter().zip(&messages).any(|(a, b)| !Arc::ptr_eq(&a.content, &b.content)) {
            self.engine.set_chat_messages(messages);
        }
    }

    fn refresh_emotes(&mut self, cx: &mut Context<Self>) {
        if self.refresh_pending { return; }
        self.refresh_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            this.update(cx, |chat, cx| {
                chat.refresh_pending = false;
                chat.update_feeds();
                cx.notify();
            }).ok();
        }).detach();
    }

    /// Presupuesto compartido de archivos. Se protegen el mensaje del
    /// directo y las alertas en curso o en cola hasta que dejen de usarlos.
    fn cache_file(&mut self, key: CachedFile, bytes: usize, cx: &mut Context<Self>) {
        self.cached.push_back((key, bytes));
        self.cached_bytes += bytes;
        if self.cached.len() <= IMAGE_COUNT && self.cached_bytes <= IMAGE_BYTES { return; }
        let mut remeasure = false;
        for _ in 0..self.cached.len() {
            if self.cached.len() <= IMAGE_COUNT && self.cached_bytes <= IMAGE_BYTES { break; }
            let Some((key, bytes)) = self.cached.pop_front() else { break };
            let uses = |author: &str, emotes: &[Emote]| match &key {
                CachedFile::Avatar(a) => a == author,
                CachedFile::Emote(url) => emotes.iter().any(|e| e.url == *url),
            };
            if self.twitch_alerts.uses(uses)
                || self.on_stream_copy.as_ref().is_some_and(|m| uses(&m.author, &m.emotes))
                || self.alerts.iter().any(|(_, m)| uses(&m.author, &m.emotes))
            {
                self.cached.push_back((key, bytes));
                continue;
            }
            self.cached_bytes -= bytes;
            match key {
                CachedFile::Avatar(author) => { self.avatars.remove(&author); }
                CachedFile::Emote(url) => {
                    if let Some(Picture::Ready(image, used)) = self.pictures.remove(&url) {
                        if used.painted.get() {
                            // GPUI guarda juntas las imágenes iguales: si queda otra, la hereda.
                            match self.pictures.values().find_map(|p| match p {
                                Picture::Ready(other, used) if other.id == image.id => Some(used),
                                _ => None,
                            }) {
                                Some(other) => other.painted.set(true),
                                None => forget_image(image, cx),
                            }
                        }
                        if self.feed.emotes.contains_key(&url) {
                            self.dirty_emotes.insert(url);
                            remeasure = true;
                        }
                    }
                }
            }
        }
        if remeasure {
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
            self.refresh_emotes(cx);
        }
    }

    /// Marca como eliminados los mensajes que cumplen `matches`.
    pub fn mark_deleted(&mut self, matches: impl Fn(&Message) -> bool, cx: &mut Context<Self>) {
        let mut changed = Vec::new();
        for (ix, line) in self.lines.iter_mut().enumerate() {
            if let Line::Message(message) = &line.line
                && !line.deleted
                && matches(message)
            {
                line.deleted = true;
                changed.push((ix, line.key));
            }
        }
        self.alerts.retain(|(_, message)| !matches(message));
        // Un mensaje borrado por moderación deja de verse también en el directo.
        if changed.iter().any(|(_, key)| Some(*key) == self.on_stream) || self.on_stream_copy.as_ref().is_some_and(&matches) {
            self.hide_on_stream(cx);
        }
        if !changed.is_empty() { self.feed.rebuild(&self.lines); }
        self.scroller.update(cx, |s, cx| {
            for (ix, _) in changed {
                s.remeasure_items(ix..ix + 1, cx);
            }
        });
        self.update_feeds();
        cx.notify();
    }

    /// Quita los mensajes de una plataforma (al desconectarla).
    pub fn remove_platform(&mut self, platform: Platform, cx: &mut Context<Self>) {
        if platform == Platform::Twitch {
            self.clear_twitch_alerts();
        }
        // El destacado y los avisos pueden sobrevivir a su línea en el historial.
        if self.on_stream_copy.as_ref().is_some_and(|m| m.platform == platform) {
            self.hide_on_stream(cx);
        }
        let alerts = self.alerts.len();
        self.alerts.retain(|(_, m)| m.platform != platform);
        let before = self.lines.len();
        self.lines.retain(|line| !matches!(&line.line, Line::Message(m) if m.platform == platform));
        if self.lines.len() != before {
            self.feed.rebuild(&self.lines);
            let count = self.lines.len();
            self.scroller.update(cx, |s, cx| s.reset(count, cx));
            self.update_feeds();
        }
        if self.lines.len() != before || self.alerts.len() != alerts {
            cx.notify();
        }
    }

    /// Muestra la línea en el directo, o la quita si ya estaba.
    pub fn toggle_on_stream(&mut self, key: u64, cx: &mut Context<Self>) {
        if self.on_stream == Some(key) {
            self.hide_on_stream(cx);
            return;
        }
        let Ok(i) = self.lines.binary_search_by_key(&key, |l| l.key) else { return };
        let ChatLine { line: Line::Message(message), deleted: false, .. } = &self.lines[i] else { return };
        let message = message.clone();
        for emote in &message.emotes {
            self.load_picture(&emote.url, cx);
        }
        self.load_avatar(&message, cx);
        self.on_stream = Some(key);
        self.on_stream_copy = Some(message);
        self.update_on_stream(cx);
        cx.notify();
    }

    /// Pasa al directo el mensaje elegido con las imágenes que ya han llegado.
    fn update_on_stream(&mut self, cx: &mut Context<Self>) {
        let (Some(key), Some(message), Some(main)) = (self.on_stream, &self.on_stream_copy, self.main.upgrade()) else {
            return;
        };
        let avatar = self.avatars.get(&message.author).cloned();
        let highlight = ChatHighlight { avatar, ..self.highlight(key, message) };
        main.update(cx, |m, cx| m.show_chat_highlight(Some(highlight), cx));
    }

    /// El mensaje tal como se pinta en el directo, sin la foto de su autor.
    fn highlight(&self, key: u64, message: &Message) -> ChatHighlight {
        let paid = message.super_chat.as_ref();
        ChatHighlight {
            key,
            name: paid.map_or_else(|| message.name.clone(), |paid| format!("{} · {}", message.name, paid.amount)),
            color: paid.map_or_else(|| rgb_of(name_color(message)), |paid| paid.color),
            background: paid.map(|paid| paid.background),
            text: message.text.clone(),
            avatar: None,
            emotes: message
                .emotes
                .iter()
                .filter_map(|emote| Some((emote.range.clone(), self.pictures.get(&emote.url)?.bytes()?)))
                .collect(),
        }
    }

    /// Descarga la imagen de un emoji la primera vez que aparece.
    fn load_picture(&mut self, url: &str, cx: &mut Context<Self>) {
        self.load_picture_with(url, super::twitch::download_image, cx);
    }

    fn load_picture_with<F: Future<Output = anyhow::Result<Vec<u8>>> + 'static>(
        &mut self, url: &str, download: impl Fn(String) -> F + 'static, cx: &mut Context<Self>,
    ) {
        let retry = match self.pictures.get(url) {
            Some(Picture::Failed(at)) if cx.background_executor().now() >= *at => {
                self.cached.retain(|(file, _)| !matches!(file, CachedFile::Emote(key) if key == url));
                true
            }
            Some(_) => return,
            None => false,
        };
        self.pictures.insert(url.to_string(), Picture::Loading);
        let url = url.to_string();
        cx.spawn(async move |this, cx| {
            let mut file = download(url.clone()).await;
            // Una sola tarea por URL, incluso si llega una ráfaga del mismo emoji.
            for delay in [2, 8] {
                let Err(error) = &file else { break };
                if !crate::http::retry_download(error) { break; }
                cx.background_executor().timer(Duration::from_secs(delay)).await;
                let needed = this.update(cx, |chat, _| {
                    let uses = |_: &str, emotes: &[Emote]| emotes.iter().any(|e| e.url == url);
                    let needed = chat.feed.emotes.contains_key(&url)
                        || chat.twitch_alerts.uses(uses)
                        || chat.on_stream_copy.as_ref().is_some_and(|m| uses(&m.author, &m.emotes))
                        || chat.alerts.iter().any(|(_, m)| uses(&m.author, &m.emotes));
                    if !needed { chat.pictures.remove(&url); }
                    needed
                });
                if !matches!(needed, Ok(true)) { return; }
                file = download(url.clone()).await;
            }
            this.update(cx, |this, cx| {
                let picture = file.and_then(|file| {
                    let format = image_format(&file).ok_or_else(|| anyhow::anyhow!("formato desconocido"))?;
                    Ok(Picture::Ready(Arc::new(Image::from_bytes(format, file)), Default::default()))
                });
                let picture = picture.unwrap_or_else(|e| {
                    log::warn!("Emoji del chat: {}", crate::logging::remote_error(&e));
                    Picture::Failed(cx.background_executor().now() + Duration::from_secs(60))
                });
                if retry || matches!(picture, Picture::Failed(_)) {
                    this.scroller.update(cx, |s, cx| s.remeasure(cx));
                }
                let bytes = match &picture { Picture::Ready(image, _) => image.bytes.len(), _ => 0 };
                this.pictures.insert(url.clone(), picture);
                this.cache_file(CachedFile::Emote(url.clone()), bytes, cx);
                if this.on_stream_copy.as_ref().is_some_and(|m| m.emotes.iter().any(|e| e.url == url)) {
                    this.update_on_stream(cx);
                }
                this.refresh_twitch_alert(|_, emotes| emotes.iter().any(|e| e.url == url));
                this.dirty_emotes.insert(url);
                this.refresh_emotes(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Descarga la foto del autor del mensaje que se va a mostrar en el directo.
    fn load_avatar(&mut self, message: &Message, cx: &mut Context<Self>) {
        if self.avatars.contains_key(&message.author) || self.loading_avatars.contains(&message.author) {
            return;
        }
        let twitch = match message.platform {
            Platform::Twitch => self.main.upgrade().and_then(|m| m.read(cx).twitch.read(cx).client()),
            _ => None,
        };
        let (url, author) = (message.avatar.clone(), message.author.clone());
        if url.is_none() && twitch.is_none() {
            return;
        }
        self.loading_avatars.insert(author.clone());
        cx.spawn(async move |this, cx| {
            let login = author.clone();
            let file = async {
                let url = match (url, twitch) {
                    (Some(url), _) => url,
                    (None, Some(client)) => super::twitch::blocking(move || client.avatar(&login)).await?,
                    (None, None) => anyhow::bail!("sin foto"),
                };
                super::twitch::download_image(url).await
            };
            match file.await {
                Ok(file) => {
                    this.update(cx, |this, cx| {
                        this.loading_avatars.remove(&author);
                        let bytes = file.len();
                        this.avatars.insert(author.clone(), file.into());
                        this.cache_file(CachedFile::Avatar(author.clone()), bytes, cx);
                        if this.on_stream_copy.as_ref().is_some_and(|m| m.author == author) {
                            this.update_on_stream(cx);
                        }
                        this.refresh_twitch_alert(|login, _| login == author);
                    })
                    .ok();
                }
                Err(e) => {
                    this.update(cx, |this, _| this.loading_avatars.remove(&author)).ok();
                    log::warn!("Avatar del chat: {}", crate::logging::remote_error(&e));
                }
            }
        })
        .detach();
    }

    pub fn hide_on_stream(&mut self, cx: &mut Context<Self>) {
        self.on_stream_copy = None;
        if self.on_stream.take().is_some()
            && let Some(main) = self.main.upgrade()
        {
            main.update(cx, |m, cx| m.show_chat_highlight(None, cx));
        }
        cx.notify();
    }
}

fn image_format(file: &[u8]) -> Option<ImageFormat> {
    Some(match file {
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [0xFF, 0xD8, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', ..] => ImageFormat::Gif,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::Webp,
        _ => return None,
    })
}

/// Las palabras de `text`, como intervalos en bytes.
pub fn words(text: &str) -> impl Iterator<Item = Range<usize>> {
    text.split_whitespace().map(|word| {
        let start = word.as_ptr() as usize - text.as_ptr() as usize;
        start..start + word.len()
    })
}

/// Terminaciones que cuentan como enlace aunque no lleven `https://`.
const LINK_ENDINGS: [&str; 18] = [
    "com", "net", "org", "dev", "io", "es", "tv", "gg", "app", "ai", "co", "me", "be", "ly", "sh", "xyz", "info", "eu",
];

/// Enlace dentro de una palabra: qué parte ocupa (sin la puntuación que lo
/// rodea) y la dirección que abre.
fn find_link(word: &str) -> Option<(Range<usize>, String)> {
    let start = word.len() - word.trim_start_matches(['(', '[', '<', '"', '\'', '«', '¡', '¿']).len();
    let mut label = word[start..].trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '>', '"', '\'', '»']);
    if !label.contains('(') {
        label = label.trim_end_matches([')', '.', ',']);
    }
    let lower = label.to_ascii_lowercase();
    let (rest, url) = match lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) {
        Some(rest) => (rest, label.to_string()),
        None => (lower.as_str(), format!("https://{label}")),
    };
    let host = rest.split(['/', '?', '#']).next()?;
    if host.contains(['@', '\\']) || host.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return None;
    }
    let host_only = match host.rsplit_once(':') {
        Some((h, port)) => {
            if port.parse::<u16>().ok().filter(|&p| p != 0).is_none() || h.contains(':') {
                return None;
            }
            h
        }
        None => host,
    };
    let (name, ending) = host_only.rsplit_once('.')?;
    let valid = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '-');
    let explicit = rest.len() != lower.len() || host_only.starts_with("www.");
    (name.split('.').all(valid) && valid(ending) && (explicit || LINK_ENDINGS.contains(&ending)))
        .then(|| (start..start + label.len(), url))
}

/// Trozo de un mensaje con enlaces o emojis: cada uno se pinta por separado.
#[derive(Debug, PartialEq)]
enum Piece<'a> {
    Text(&'a str),
    Link(&'a str, String),
    /// Con el texto al que sustituye.
    Emote(&'a str, &'a str),
}

/// Los trozos de un texto, cada uno con si le sigue un espacio. Las palabras
/// van sueltas para que el texto se parta en líneas.
fn pieces<'a>(text: &'a str, emotes: &'a [Emote]) -> Vec<(Piece<'a>, bool)> {
    fn add_text<'a>(out: &mut Vec<(Piece<'a>, bool)>, part: &'a str) {
        if part.starts_with(char::is_whitespace)
            && let Some(last) = out.last_mut()
        {
            last.1 = true;
        }
        for word in part.split_whitespace() {
            match find_link(word) {
                Some((at, url)) => {
                    let around = [Piece::Text(&word[..at.start]), Piece::Link(&word[at.clone()], url), Piece::Text(&word[at.end..])];
                    out.extend(around.into_iter().filter(|p| *p != Piece::Text("")).map(|p| (p, false)));
                }
                None => out.push((Piece::Text(word), false)),
            }
            if let Some(last) = out.last_mut() {
                last.1 = true;
            }
        }
        if !part.ends_with(char::is_whitespace)
            && let Some(last) = out.last_mut()
        {
            last.1 = false;
        }
    }
    let mut out = Vec::new();
    let mut at = 0;
    for emote in emotes {
        let Some(code) = text.get(emote.range.clone()).filter(|_| emote.range.start >= at) else { continue };
        if emote.range.start > at {
            add_text(&mut out, &text[at..emote.range.start]);
        }
        out.push((Piece::Emote(code, &emote.url), false));
        at = emote.range.end;
    }
    if at < text.len() {
        add_text(&mut out, &text[at..]);
    }
    out
}

fn rgb_of(color: Hsla) -> u32 {
    let c = color.to_rgb();
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    channel(c.r) << 16 | channel(c.g) << 8 | channel(c.b)
}

/// Color del nombre: el elegido en Twitch o el del rango en YouTube; si no, uno
/// estable por autor. Se aclara para que se lea sobre el fondo oscuro.
pub fn name_color(message: &Message) -> Hsla {
    const DEFAULTS: [u32; 8] = [0xFF4A80, 0x8A5CFF, 0x1E90FF, 0x2EC4B6, 0x9ACD32, 0xFF7F50, 0xDAA520, 0xFF69B4];
    let role = || {
        message.badges.iter().find_map(|b| match b {
            Badge::Owner => Some(0xFFD600),
            Badge::Moderator => Some(0x5E84F1),
            Badge::Member => Some(0x2BA640),
            _ => None,
        })
    };
    let rgb_value = message.color.or_else(role).unwrap_or_else(|| {
        let hash = message.author.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
        DEFAULTS[hash as usize % DEFAULTS.len()]
    });
    let mut color: Hsla = rgb(rgb_value).into();
    color.l = color.l.max(0.62);
    color
}

fn badge_box(id: usize, tip: String, scale: f32) -> Stateful<Div> {
    div()
        .id(("chat-badge", id))
        .flex()
        .flex_none()
        // Más alta que la línea: centrada con ella.
        .mt(px(-scale))
        .size(px(18. * scale))
        .items_center()
        .justify_center()
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
}

fn badge_element(id: usize, badge: &Badge, twitch: &Twitch, scale: f32) -> Option<AnyElement> {
    let role = |icon: Icon, color: u32, tip: &str| {
        badge_box(id, tip.into(), scale)
            .rounded(px(4.))
            .bg(rgb(color))
            .child(icon.with_size(px(12. * scale)).text_color(gpui_kit::white()))
            .into_any_element()
    };
    Some(match badge {
        Badge::Twitch(key) => {
            let (image, title) = twitch.badge(key)?;
            badge_box(id, title, scale).when_some(image, |el, image| el.child(img(image).size_full())).into_any_element()
        }
        Badge::Owner => role(AppIcon::Radio.icon(), 0xCC0000, tr("Propietario del canal", "Channel owner")),
        Badge::Moderator => role(AppIcon::Wrench.icon(), 0x5E84F1, tr("Moderador", "Moderator")),
        Badge::Member => role(Icon::new(gpui_kit::component::IconName::Star), 0x2BA640, tr("Miembro", "Member")),
        Badge::Verified => role(AppIcon::BadgeCheck.icon(), 0x606060, tr("Verificado", "Verified")),
    })
}

/// Tamaños de letra del chat: el de los mensajes y el de avisos y cabeceras.
fn text_size(scale: f32) -> Rems {
    rems(0.875 * scale)
}

fn small_text_size(scale: f32) -> Rems {
    rems(0.75 * scale)
}

/// Interlineado del chat. El de GPUI (1,618) separa las líneas de un mensaje casi tanto como
/// los mensajes entre sí.
fn line_height() -> DefiniteLength {
    relative(1.4)
}

fn notice(chat: &Chat, key: u64, text: &str, color: Hsla, bg: Hsla) -> AnyElement {
    let pieces = pieces(text, &[]);
    let links = pieces.iter().any(|(piece, _)| matches!(piece, Piece::Link(..)));
    div()
        .id(("chat-notice", key as usize))
        .px_2()
        .py_1()
        .rounded(px(4.))
        .bg(bg)
        .text_size(small_text_size(chat.scale()))
        .line_height(line_height())
        .text_color(color)
        .map(|el| if links { el.child(rich_text(chat, None, pieces, None, palette::accent())) } else { el.child(text.to_string()) })
        .into_any_element()
}

/// Lo que ocupa un espacio con el tamaño de letra del chat.
const SPACE: f32 = 3.2;

/// Texto con enlaces o emojis, detrás de `name`. Con `action` (`/me`), en cursiva y de ese color.
fn rich_text(chat: &Chat, name: Option<Div>, pieces: Vec<(Piece<'_>, bool)>, action: Option<Hsla>, link: Hsla) -> Div {
    let scale = chat.scale();
    let space_width = px(SPACE * scale);
    let emote_size = px(22. * scale);
    let word = |text: &str| div().max_w_full().child(text.to_string());
    h_flex().flex_wrap().children(name).children(pieces.into_iter().enumerate().map(|(ix, (piece, space))| {
        let el = match piece {
            Piece::Text(text) => word(text).when_some(action, |el, color| el.text_color(color).italic()).into_any_element(),
            Piece::Link(label, url) => word(label)
                .id(("chat-link", ix))
                .debug_selector(|| "chat-link".into())
                .text_color(link)
                .underline()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    // El clic es del enlace: no pone el mensaje en el directo.
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
                .into_any_element(),
            Piece::Emote(code, url) => match chat.pictures.get(url) {
                Some(Picture::Ready(image, used)) => {
                    used.painted.set(true);
                    img(image.clone()).size(emote_size).object_fit(ObjectFit::Contain).into_any_element()
                }
                Some(Picture::Loading) => div().size(emote_size).into_any_element(),
                Some(Picture::Failed(_)) | None => word(code).into_any_element(),
            },
        };
        div().max_w_full().when(space, |d| d.mr(space_width)).child(el)
    }))
}

/// Nombre del autor y texto de un mensaje.
fn message_text(chat: &Chat, message: &Message, deleted: bool, muted: Hsla) -> AnyElement {
    // Sobre el fondo de un Super Chat todo va de su color.
    let paid: Option<Hsla> = message.super_chat.as_ref().filter(|_| !deleted).map(|paid| rgb(paid.color).into());
    let color = paid.unwrap_or_else(|| name_color(message));
    let body = if deleted { tr("mensaje eliminado", "message deleted") } else { message.text.as_str() };
    let separator = match message.action {
        _ if body.is_empty() => "",
        true => " ",
        false => ": ",
    };
    // Con enlaces o emojis, cada trozo es un elemento; el resto, un solo texto.
    let pieces = if deleted { Vec::new() } else { pieces(body, &message.emotes) };
    if pieces.iter().any(|(piece, _)| !matches!(piece, Piece::Text(_))) {
        let name = format!("{}{}", message.name, separator.trim_end());
        let name = div().max_w_full().mr(px(SPACE * chat.scale())).text_color(color).font_weight(FontWeight::BOLD).child(name);
        let link = paid.unwrap_or(palette::accent());
        return rich_text(chat, Some(name), pieces, message.action.then_some(color), link).into_any_element();
    }
    let text = format!("{}{separator}{body}", message.name);
    let name_end = message.name.len();
    let body_range = name_end + separator.len()..text.len();
    let mut highlights =
        vec![(0..name_end, HighlightStyle { color: Some(color), font_weight: Some(FontWeight::BOLD), ..Default::default() })];
    if deleted || message.action {
        let color = if deleted { muted } else { color };
        highlights.push((body_range, HighlightStyle { color: Some(color), font_style: Some(FontStyle::Italic), ..Default::default() }));
    }
    StyledText::new(text).with_highlights(highlights).into_any_element()
}

/// Fila del chat. Un clic en cualquier punto del mensaje lo muestra en el directo (u otro lo quita).
pub fn chat_line(chat: &Chat, line: &ChatLine, twitch: &Twitch, handle: WeakEntity<Chat>, cx: &App) -> AnyElement {
    let on_stream = chat.on_stream == Some(line.key);
    let scale = chat.scale();
    let muted = cx.theme().muted_foreground;
    let message = match &line.line {
        Line::Error(text) => return notice(chat, line.key, text, palette::live(), palette::live().opacity(0.12)),
        Line::Notice(text) => return notice(chat, line.key, text, muted, palette::accent().opacity(0.1)),
        Line::Message(message) => message,
    };
    let label = message.label.as_ref().filter(|_| !line.deleted);
    let paid = message.super_chat.as_ref().filter(|_| !line.deleted);
    // Los avisos del moderador y los mensajes especiales van sobre un fondo de su color.
    let tint: Option<Hsla> = match label {
        _ if !line.deleted && message.moderator_alert => Some(palette::warn()),
        label => label.map(|label| rgb(label.color).into()),
    };
    let key = line.key;
    let can_show = !line.deleted && (paid.is_some() || !message.text.trim().is_empty());
    let row = h_flex()
        .id(("chat-line", key as usize))
        .group("chat-line")
        .relative()
        .items_start()
        .gap_1()
        .px_1()
        .py_1()
        .rounded(px(4.))
        .line_height(line_height())
        .when_some(tint, |el, color| el.border_l_2().border_color(color).bg(color.opacity(0.14)))
        .when(on_stream, |el| el.bg(palette::accent().opacity(0.18)).debug_selector(|| "chat-line-on-stream".into()))
        // Un Super Chat conserva su color también en el directo.
        .when_some(paid, |el, paid| el.my_0p5().px_2().py_1p5().bg(rgb(paid.background)).text_color(rgb(paid.color)))
        .hover(|s| {
            s.bg(match (paid, tint) {
                (Some(paid), _) => Hsla::from(rgb(paid.background)).opacity(0.9),
                (None, Some(color)) => color.opacity(0.22),
                (None, None) => palette::row_hover(),
            })
        })
        .child(div().flex_none().mt(px(scale)).child(super::platform_logo_sized(message.platform, 14. * scale, muted)))
        .children(message.badges.iter().enumerate().filter_map(|(n, badge)| {
            if matches!(badge, Badge::Twitch(_)) && !chat.twitch_badges {
                return None;
            }
            badge_element((key as usize).wrapping_mul(16).wrapping_add(n), badge, twitch, scale)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(text_size(scale))
                .when_some(paid, |el, paid| {
                    el.child(div().text_size(text_size(scale * 1.25)).font_weight(FontWeight::BOLD).child(paid.amount.clone()))
                })
                .when_some(label, |el, label| {
                    let color: Hsla = rgb(label.color).into();
                    el.child(
                        h_flex()
                            .items_start()
                            .gap_1()
                            .text_size(small_text_size(scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(label.icon.icon().with_size(px(12. * scale)).mt(px(scale)).text_color(color))
                            .child(div().flex_1().min_w_0().child(label.text.clone())),
                    )
                })
                .child(message_text(chat, message, line.deleted, muted)),
        );
    if !can_show {
        return row.into_any_element();
    }
    row.pr(px(22.))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            handle.update(cx, |c, cx| c.toggle_on_stream(key, cx)).ok();
        })
        .child(
            // Sólo indica qué hace el clic. Centrado en vertical sobre la fila, sea
            // de una línea o de varias, en el hueco que deja el texto a la derecha.
            h_flex()
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(4.))
                .items_center()
                .when(!on_stream, |el| el.invisible().group_hover("chat-line", |s| s.visible()))
                .when(on_stream, |el| el.debug_selector(|| "chat-on-stream-icon".into()))
                .child(
                    AppIcon::MonitorUp
                        .icon()
                        .with_size(px(14.))
                        .text_color(match paid {
                            Some(paid) => rgb(paid.color).into(),
                            None if on_stream => palette::accent(),
                            None => muted,
                        }),
                ),
        )
        .into_any_element()
}

/// Aviso del moderador fijado sobre el chat. Un clic en cualquier punto lo descarta.
pub fn pinned_alert(chat: &Chat, key: u64, message: &Message, handle: WeakEntity<Chat>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    div()
        .w_full()
        .px_2()
        .pt_1()
        .child(
            h_flex()
                .id(("chat-alert", key as usize))
                .debug_selector(|| "chat-alert".into())
                .occlude()
                .items_start()
                .gap_2()
                .p_2()
                .rounded(px(6.))
                .border_1()
                .border_color(palette::warn().opacity(0.6))
                .bg(palette::panel().blend(palette::warn().opacity(0.2)))
                .shadow_md()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    handle.update(cx, |c, cx| c.dismiss_alert(key, cx)).ok();
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text_size(chat.scale()))
                        .line_height(line_height())
                        .text_color(cx.theme().foreground)
                        .child(message_text(chat, message, false, muted)),
                )
                .child(Icon::new(gpui_kit::component::IconName::Close).with_size(px(14.)).text_color(muted)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` también exporta un `test`.
    use core::prelude::v1::test;

    fn message(badges: Vec<Badge>, color: Option<u32>) -> Message {
        Message {
            moderator_alert: false,
            platform: Platform::YouTube,
            id: "1".into(),
            author: "UC1".into(),
            name: "Ana".into(),
            color,
            text: "hola".into(),
            action: false,
            badges,
            label: None,
            super_chat: None,
            emotes: Vec::new(),
            avatar: None,
        }
    }

    #[gpui_kit::test]
    fn youtube_logout_clears_a_highlight_evicted_from_history(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let (chat, youtube) = main.read_with(cx, |m, _| (m.chat.clone(), m.youtube.clone()));
        chat.update(cx, |chat, cx| {
            let mut alert = message(Vec::new(), None);
            alert.moderator_alert = true;
            alert.text = "@canal".into();
            chat.push(Line::Message(alert), cx);
            chat.toggle_on_stream(chat.lines.back().unwrap().key, cx);
            chat.push_batch((0..MAX_LINES).map(|_| Line::Notice(String::new())), cx);
            chat.remove_platform(Platform::Twitch, cx);
            assert_eq!(chat.alerts.len(), 1);
        });
        assert!(main.read_with(cx, |m, _| m.chat_highlight.is_some()));
        youtube.update(cx, |yt, cx| yt.logout(cx));
        chat.read_with(cx, |chat, _| {
            assert!(chat.alerts.is_empty());
            assert!(chat.on_stream.is_none() && chat.on_stream_copy.is_none());
            assert_eq!(chat.lines.len(), MAX_LINES);
        });
        assert!(main.read_with(cx, |m, _| m.chat_highlight.is_none()));
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn events_that_arrive_close_together_repaint_once(cx: &mut TestAppContext) {
        struct Panel(Vec<usize>);
        let (tx, rx) = events::<usize>();
        let panel = cx.new(|cx| {
            forward_events(rx, cx, |_| true, |this: &mut Panel, events, _| this.0.push(events.len()));
            Panel(Vec::new())
        });
        let send = |n: usize, cx: &mut TestAppContext| {
            (0..n).for_each(|i| tx.try_send(i).unwrap());
            cx.run_until_parked();
        };
        let batches = |cx: &mut TestAppContext| panel.read_with(cx, |panel, _| panel.0.clone());
        // El primero, al momento; los de detrás, juntos.
        send(1, cx);
        assert_eq!(batches(cx), [1]);
        (0..3).for_each(|_| send(1, cx));
        assert_eq!(batches(cx), [1]);
        cx.executor().advance_clock(BATCH_GAP);
        cx.run_until_parked();
        assert_eq!(batches(cx), [1, 3]);
        // En una raid no se acumulan: tras una tanda llena sólo espera un fotograma.
        cx.executor().advance_clock(BATCH_GAP);
        send(EVENT_BATCH + 5, cx);
        assert_eq!(batches(cx), [1, 3, EVENT_BATCH]);
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        assert_eq!(batches(cx), [1, 3, EVENT_BATCH, 5]);
    }

    #[gpui_kit::test]
    fn feed_reuses_messages_and_recovers_after_being_hidden(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        chat.update(cx, |chat, cx| {
            chat.push_batch((0..1000).map(|_| Line::Message(message(Vec::new(), None))), cx);
            assert!(chat.engine.chat_messages().is_empty());
        });
        main.update(cx, |m, cx| m.add_source("Chat".into(), crate::config::SourceKind::ChatFeed(Default::default()), cx));
        chat.update(cx, |chat, cx| {
            let first = chat.engine.chat_messages();
            assert_eq!(first.len(), FEED_LINES);
            chat.push(Line::Message(message(Vec::new(), None)), cx);
            let next = chat.engine.chat_messages();
            assert!(Arc::ptr_eq(&first[1].content, &next[0].content));
            chat.engine.set_transition(crate::config::TransitionSettings {
                kind: crate::config::TransitionKind::Cut, ..Default::default()
            });
            let mut scene = crate::config::Scene::new("Sin chat");
            chat.engine.set_scene(&scene);
            chat.update_feeds();
            assert!(chat.engine.chat_messages().is_empty());
            scene.sources.push(crate::config::Source::new("Chat", crate::config::SourceKind::ChatFeed(Default::default()), (640, 480)));
            chat.engine.set_scene(&scene);
            chat.update_feeds();
            assert_eq!(chat.engine.chat_messages(), next);
        });
    }

    #[gpui_kit::test]
    fn emote_arrival_only_rebuilds_affected_messages(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        main.update(cx, |m, cx| m.add_source("Chat".into(), crate::config::SourceKind::ChatFeed(Default::default()), cx));
        chat.update(cx, |chat, cx| {
            let mut with_emote = message(Vec::new(), None);
            with_emote.emotes.push(Emote { range: 0..4, url: "emoji".into() });
            chat.pictures.insert("emoji".into(), Picture::Loading);
            chat.push_batch([
                Line::Message(message(Vec::new(), None)), Line::Message(with_emote.clone()), Line::Message(with_emote),
            ], cx);
            let before = chat.engine.chat_messages();
            assert!(before[1].content.emotes[0].1.is_empty());
            let png = include_bytes!("../../resources/platforms/twitch.png");
            let image = Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec()));
            chat.pictures.insert("emoji".into(), Picture::Ready(image, Default::default()));
            chat.dirty_emotes.insert("emoji".into());
            chat.update_feeds();
            let after = chat.engine.chat_messages();
            assert!(Arc::ptr_eq(&before[0].content, &after[0].content));
            let bytes = &after[1].content.emotes[0].1;
            assert_eq!(bytes.as_slice(), png);
            assert!(Arc::ptr_eq(bytes, &after[2].content.emotes[0].1));
            let weak = Arc::downgrade(bytes);
            drop(after);
            chat.remove_platform(Platform::YouTube, cx);
            assert!(weak.upgrade().is_none());
        });
    }

    #[gpui_kit::test]
    fn temporary_emote_failure_retries_once_for_all_messages(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        let attempts = std::rc::Rc::new(std::cell::Cell::new(0));
        chat.update(cx, |chat, cx| {
            let count = attempts.clone();
            chat.load_picture_with("test", move |_| {
                count.set(count.get() + 1);
                let n = count.get();
                async move {
                    if n == 1 { anyhow::bail!("temporal"); }
                    Ok(include_bytes!("../../resources/platforms/twitch.png").to_vec())
                }
            }, cx);
            let mut msg = message(Vec::new(), None);
            msg.emotes.push(Emote { range: 0..4, url: "test".into() });
            chat.push_batch((0..100).map(|_| Line::Message(msg.clone())), cx);
        });
        cx.run_until_parked();
        assert_eq!(attempts.get(), 1);
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert_eq!(attempts.get(), 2);
        chat.read_with(cx, |chat, _| {
            assert!(matches!(chat.pictures.get("test"), Some(Picture::Ready(..))));
            assert_eq!(chat.cached.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn failed_emote_cools_down_then_reloads_without_duplicate_cache_entries(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        chat.update(cx, |chat, cx| {
            let retry_at = cx.background_executor().now() + Duration::from_secs(60);
            chat.pictures.insert("test".into(), Picture::Failed(retry_at));
            chat.cache_file(CachedFile::Emote("test".into()), 0, cx);
            chat.load_picture_with("test", |_| async { panic!("premature retry") }, cx);
            assert!(matches!(chat.pictures["test"], Picture::Failed(_)));
        });
        cx.executor().advance_clock(Duration::from_secs(61));
        chat.update(cx, |chat, cx| {
            chat.load_picture_with("test", |_| async {
                Ok(include_bytes!("../../resources/platforms/twitch.png").to_vec())
            }, cx);
        });
        cx.run_until_parked();
        chat.read_with(cx, |chat, _| {
            assert!(matches!(chat.pictures["test"], Picture::Ready(..)));
            assert_eq!(chat.cached.len(), 1);
            assert!(chat.cached_bytes > 0);
        });
    }

    #[gpui_kit::test]
    fn removed_messages_cancel_pending_emote_retries(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        chat.update(cx, |chat, cx| {
            chat.load_picture_with("old", |_| async { anyhow::bail!("temporal") }, cx);
            let mut msg = message(Vec::new(), None);
            msg.emotes.push(Emote { range: 0..4, url: "old".into() });
            chat.push(Line::Message(msg), cx);
        });
        cx.run_until_parked();
        chat.update(cx, |chat, cx| {
            chat.push_batch((0..MAX_LINES).map(|_| Line::Notice(String::new())), cx);
            assert!(chat.feed.emotes.is_empty());
        });
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        chat.read_with(cx, |chat, _| assert!(!chat.pictures.contains_key("old")));
    }

    #[gpui_kit::test]
    fn mixed_feed_stays_ordered_after_overflow_deletion_and_logout(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        main.update(cx, |m, cx| m.add_source("Chat".into(), crate::config::SourceKind::ChatFeed(Default::default()), cx));
        chat.update(cx, |chat, cx| {
            chat.push_batch((0..700).map(|i| {
                let mut m = message(Vec::new(), None);
                m.id = i.to_string();
                if i % 7 == 0 { m.platform = Platform::Twitch; }
                Line::Message(m)
            }), cx);
            let messages = chat.engine.chat_messages();
            assert_eq!(messages.len(), 2 * FEED_LINES);
            assert!(messages.windows(2).all(|pair| pair[0].content.key < pair[1].content.key));
            chat.mark_deleted(|m| m.id == "693", cx);
            let messages = chat.engine.chat_messages();
            assert_eq!(messages.len(), 2 * FEED_LINES);
            assert!(!messages.iter().any(|m| m.content.key == 694));
            chat.remove_platform(Platform::YouTube, cx);
            chat.push(Line::Message(message(Vec::new(), None)), cx);
            let messages = chat.engine.chat_messages();
            assert_eq!(messages.len(), FEED_LINES + 1);
            assert_eq!(messages.last().unwrap().content.key, 701);
        });
    }

    #[gpui_kit::test]
    fn chat_cache_limits_files_and_bytes_while_protecting_the_highlight(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        chat.update(cx, |chat, cx| {
            let pinned = message(Vec::new(), None);
            let author = pinned.author.clone();
            chat.on_stream_copy = Some(pinned);
            chat.avatars.insert(author.clone(), Arc::from([1u8]));
            chat.cache_file(CachedFile::Avatar(author.clone()), 1, cx);
            for i in 0..10000 {
                let key = i.to_string();
                chat.pictures.insert(key.clone(), Picture::Failed(std::time::Instant::now()));
                chat.cache_file(CachedFile::Emote(key), 0, cx);
            }
            assert_eq!(chat.cached.len(), IMAGE_COUNT);
            assert_eq!(chat.pictures.len(), IMAGE_COUNT - 1);
            for i in 0..20 {
                let name = i.to_string();
                chat.avatars.insert(name.clone(), Arc::from([1u8]));
                chat.cache_file(CachedFile::Avatar(name), IMAGE_BYTES / 4, cx);
            }
            assert!(chat.avatars.contains_key(&author));
            assert_eq!(chat.avatars.len(), 4);
            assert!(chat.cached_bytes <= IMAGE_BYTES);
        });
    }

    #[gpui_kit::test]
    fn a_discarded_emote_leaves_the_gpu_unless_another_one_shares_its_image(cx: &mut TestAppContext) {
        use crate::ui::test_support::{drawer, open_shell, test_config};
        let mut config = test_config("chat-gpu-test");
        config.ui.twitch_panel = true;
        config.twitch = Some(crate::config::TwitchAccount {
            user_id: "1".into(),
            login: "midudev".into(),
            display_name: "midudev".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
        });
        let (handle, shell) = open_shell(cx, config, None);
        let draw = drawer(handle);
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        let image = |bytes: &[u8]| Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()));
        let (twitch, youtube) = (
            image(include_bytes!("../../resources/platforms/twitch.png")),
            image(include_bytes!("../../resources/platforms/youtube.png")),
        );
        chat.update(cx, |chat, cx| {
            // «copia» llega en otra dirección con los mismos bytes que «a» y no se pinta.
            for (url, image) in [("a", &twitch), ("copia", &twitch), ("b", &youtube)] {
                let image = Arc::new(Image::clone(image));
                chat.pictures.insert(url.into(), Picture::Ready(image, Default::default()));
            }
            let mut line = message(Vec::new(), None);
            line.text = "ab".into();
            line.emotes = [(0..1, "a"), (1..2, "b")].map(|(range, url)| Emote { range, url: url.into() }).into();
            chat.push(Line::Message(line), cx);
        });
        draw(cx);
        cx.run_until_parked();
        draw(cx);
        let decoded = cx.update_window(handle, |_, window, cx| {
            [&twitch, &youtube].map(|image| image.clone().get_render_image(window, cx).expect("emoji decodificado"))
        }).unwrap();
        let in_gpu = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, _| [0, 1].map(|i| window.has_image_atlas_entry(&decoded[i]))).unwrap()
        };
        assert_eq!(in_gpu(cx), [true, true]);
        let linger = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            draw(cx);
            cx.executor().advance_clock(TEXTURE_LINGER);
            cx.run_until_parked();
            draw(cx);
        };
        chat.update(cx, |chat, cx| {
            chat.cache_file(CachedFile::Emote("a".into()), IMAGE_BYTES, cx);
            chat.cache_file(CachedFile::Emote("copia".into()), 1, cx);
            assert!(!chat.pictures.contains_key("a"));
        });
        linger(cx);
        assert_eq!(in_gpu(cx), [true, true], "su imagen es también la de «copia»");
        chat.update(cx, |chat, cx| {
            chat.cache_file(CachedFile::Emote("b".into()), 1, cx);
            chat.cache_file(CachedFile::Avatar("ana".into()), IMAGE_BYTES, cx);
            assert!(chat.pictures.is_empty());
        });
        assert_eq!(in_gpu(cx), [true, true], "el fotograma anterior aún puede repetirse");
        linger(cx);
        assert_eq!(in_gpu(cx), [false, false]);
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[test]
    fn finds_links_without_their_punctuation() {
        let link = |word: &str| find_link(word).map(|(at, url)| (word[at].to_string(), url));
        let found = |label: &str, url: &str| Some((label.to_string(), url.to_string()));
        assert_eq!(link("https://midu.dev/a?b=1#c"), found("https://midu.dev/a?b=1#c", "https://midu.dev/a?b=1#c"));
        assert_eq!(link("(midu.dev)."), found("midu.dev", "https://midu.dev"));
        assert_eq!(link("¡www.Ejemplo.cat/Ñ!"), found("www.Ejemplo.cat/Ñ", "https://www.Ejemplo.cat/Ñ"));
        assert_eq!(link("https://es.wikipedia.org/wiki/Go_(lenguaje)"), found("https://es.wikipedia.org/wiki/Go_(lenguaje)", "https://es.wikipedia.org/wiki/Go_(lenguaje)"));
        for word in [
            "hola",
            "hola...",
            "3.5",
            "main.rs",
            "ana@midu.dev",
            "https://midu.dev:@evil.example/phish",
            "midu.dev:80@evil.example",
            "https://midu.dev:0/x",
            "https://midu.dev:abc/x",
            "https://",
            ".com",
            "a..com",
            "javascript:alert(1)",
            "file:///etc/hosts",
        ] {
            assert_eq!(link(word), None, "{word}");
        }
    }

    #[test]
    fn splits_messages_with_links_and_emotes() {
        let mut m = message(vec![], None);
        m.text = "Mira :a::b: (midu.dev) ya :a:!".into();
        m.emotes = [5..8, 8..11, 26..29].map(|range| Emote { range, url: "u".into() }).into();
        let text = |t| Piece::Text(t);
        assert_eq!(
            pieces(&m.text, &m.emotes),
            [
                (text("Mira"), true),
                (Piece::Emote(":a:", "u"), false),
                (Piece::Emote(":b:", "u"), true),
                (text("("), false),
                (Piece::Link("midu.dev", "https://midu.dev".into()), false),
                (text(")"), true),
                (text("ya"), true),
                (Piece::Emote(":a:", "u"), false),
                (text("!"), false),
            ]
        );
        assert_eq!(words(" a  ñu ").map(|r| &" a  ñu "[r]).collect::<Vec<_>>(), ["a", "ñu"]);
    }

    #[test]
    fn mentions_match_only_the_connected_handle() {
        assert!(mentions_channel("oye, @Canal: el micro", "canal"));
        assert!(mentions_channel("@canal.", "@canal"));
        for text in ["hola canal", "@canal_fan", "@canal.otro", "@canal-otro", "ana@canal", "@otro"] {
            assert!(!mentions_channel(text, "canal"));
        }
        assert!(!mentions_channel("@", ""));
    }

    #[test]
    fn name_colors() {
        // El color propio manda; si no, el del rango; y siempre legible sobre oscuro.
        assert!(name_color(&message(vec![], Some(0x000080))).l >= 0.62);
        let owner = name_color(&message(vec![Badge::Owner], None));
        let member = name_color(&message(vec![Badge::Member], None));
        assert_ne!(rgb_of(owner), rgb_of(member));
        assert_eq!(rgb_of(name_color(&message(vec![], None))), rgb_of(name_color(&message(vec![], None))));
    }
}
