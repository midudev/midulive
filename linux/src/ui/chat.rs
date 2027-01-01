//! The chat of a public Twitch channel, to read while streaming.
use super::{App, clear, heading, muted};
use crate::{
    i18n::tr,
    twitch::{
        api::Client,
        channel,
        chat::{self, ChatEvent, ChatHandle, ChatMessage, ChatStatus},
    },
};
use gtk::{
    Orientation::{Horizontal, Vertical},
    glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
};

/// Enough to scroll back a little. Each message is a widget.
const KEPT: usize = 150;

struct Line {
    id: String,
    login: String,
    label: gtk::Label,
}

pub struct Panel {
    pub root: gtk::Box,
    entry: gtk::Entry,
    toggle: gtk::Button,
    status: gtk::Label,
    scroll: gtk::ScrolledWindow,
    list: gtk::Box,
    lines: RefCell<VecDeque<Line>>,
    handle: RefCell<Option<ChatHandle>>,
    /// Tells the events of this connection from those of the one before.
    session: Cell<u32>,
    /// Keep following new messages until somebody scrolls back.
    follow: Rc<Cell<bool>>,
}

impl Panel {
    pub fn new() -> Self {
        let root = gtk::Box::new(Vertical, 8);
        root.add_css_class("panel");
        root.append(&heading(tr("CHAT DE TWITCH", "TWITCH CHAT")));
        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some(tr("Canal", "Channel")));
        entry.set_max_length(120);
        entry.set_hexpand(true);
        entry.set_width_chars(10);
        let toggle = super::button("");
        let row = gtk::Box::new(Horizontal, 8);
        row.append(&entry);
        row.append(&toggle);
        root.append(&row);
        let status = muted("");
        root.append(&status);
        let list = gtk::Box::new(Vertical, 5);
        list.set_valign(gtk::Align::End);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&list));
        root.append(&scroll);
        let follow = Rc::new(Cell::new(true));
        let view = scroll.vadjustment();
        let following = follow.clone();
        view.connect_value_changed(move |v| {
            following.set(v.value() + v.page_size() >= v.upper() - 24.);
        });
        // The list grows after the layout, not when a message is added.
        let following = follow.clone();
        view.connect_upper_notify(move |v| {
            if following.get() {
                v.set_value(v.upper() - v.page_size());
            }
        });
        Self {
            root,
            entry,
            toggle,
            status,
            scroll,
            list,
            lines: RefCell::default(),
            handle: RefCell::default(),
            session: Cell::new(0),
            follow,
        }
    }

    pub fn apply(&self, event: ChatEvent) {
        match event {
            ChatEvent::Status(status) => {
                let text = match status {
                    ChatStatus::Connecting => tr("Conectando…", "Connecting…"),
                    ChatStatus::Connected => tr("Conectado · sólo lectura", "Connected · read only"),
                    ChatStatus::Disconnected(_) => tr(
                        "Sin conexión con el chat. Se reintentará",
                        "The chat is offline. It will try again",
                    ),
                };
                self.status.set_text(text);
            }
            ChatEvent::Message(message) => self.add(message),
            ChatEvent::Notice(text) => self.status.set_text(&text),
            ChatEvent::Clear(None) => self.remove(|_| true),
            ChatEvent::Clear(Some(login)) => self.remove(|line| line.login == login),
            ChatEvent::Delete(id) => self.remove(|line| line.id == id),
            ChatEvent::Me { .. } | ChatEvent::Expired => {}
        }
    }

    fn add(&self, message: ChatMessage) {
        let label = gtk::Label::new(None);
        label.set_markup(&markup(&message));
        label.set_xalign(0.);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_selectable(true);
        // Otherwise a click would select the first message of the list.
        label.set_focusable(false);
        if message.notice.is_some() {
            label.add_css_class("notice");
        }
        self.list.append(&label);
        let mut lines = self.lines.borrow_mut();
        lines.push_back(Line {
            id: message.id,
            login: message.login,
            label,
        });
        // While somebody reads older messages, removing them would move the text.
        let limit = if self.follow.get() { KEPT } else { KEPT * 4 };
        while lines.len() > limit {
            if let Some(line) = lines.pop_front() {
                self.list.remove(&line.label);
            }
        }
    }

    fn remove(&self, matches: impl Fn(&Line) -> bool) {
        self.lines.borrow_mut().retain(|line| {
            let gone = matches(line);
            if gone {
                self.list.remove(&line.label);
            }
            !gone
        });
    }

    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        self.lines
            .borrow()
            .iter()
            .map(|l| l.label.text().into())
            .collect()
    }

    fn start(&self, app: &App, name: String) {
        let (events, received) = async_channel::bounded(256);
        self.handle
            .replace(Some(chat::connect(Arc::new(Client::guest()), name, events)));
        let session = self.session.get().wrapping_add(1);
        self.session.set(session);
        let weak = app.weak.get().cloned().unwrap_or_default();
        // Ends by itself: dropping the handle closes the sending side.
        glib::spawn_future_local(async move {
            while let Ok(event) = received.recv().await {
                match weak.upgrade() {
                    Some(app) if app.chat.handle.borrow().is_some() && app.chat.session.get() == session => {
                        app.chat.apply(event);
                    }
                    _ => break,
                }
            }
        });
    }

    pub fn stop(&self) {
        self.handle.take();
    }
}

/// Name colors were chosen for a white page too. Keep their hue and make them
/// readable on the dark panel.
fn readable(color: u32) -> u32 {
    let parts = [16, 8, 0].map(|shift| f64::from((color >> shift) & 0xff));
    let light = (0.299 * parts[0] + 0.587 * parts[1] + 0.114 * parts[2]) / 255.;
    let mix = ((0.55 - light) / (1. - light)).clamp(0., 1.);
    parts.into_iter().fold(0, |all, part| {
        (all << 8) | (part + (255. - part) * mix).round() as u32
    })
}

/// Everything from the network is escaped before it becomes markup.
fn markup(message: &ChatMessage) -> String {
    let escape = |text: &str| glib::markup_escape_text(&text.replace(char::is_control, " "));
    let color = readable(message.color.unwrap_or(0xb7_acf9));
    let mut text = format!(
        "<span foreground=\"#{color:06x}\" weight=\"bold\">{}</span>",
        escape(&message.display_name)
    );
    if let Some((_, notice)) = &message.notice {
        text += &format!(" <span weight=\"bold\">{}</span>", escape(notice));
    }
    if message.action {
        text += &format!(" <i>{}</i>", escape(&message.text));
    } else if !message.text.is_empty() {
        text += &format!("  {}", escape(&message.text));
    }
    text
}

fn toggle(app: &Rc<App>) {
    let panel = &app.chat;
    if panel.handle.borrow().is_some() {
        panel.stop();
        app.change(|c| c.chat.connected = false);
        return rebuild(app);
    }
    let Some(name) = channel(&panel.entry.text()) else {
        return panel.status.set_text(tr(
            "Escribe el nombre de un canal de Twitch",
            "Enter the name of a Twitch channel",
        ));
    };
    app.change(|c| {
        c.chat.channel = name.clone();
        c.chat.connected = true;
    });
    panel.lines.borrow_mut().clear();
    clear(&panel.list);
    panel.start(app, name);
    rebuild(app);
}

pub fn connect(app: &Rc<App>) {
    app.chat.toggle.connect_clicked(app.on(toggle));
    app.chat.entry.connect_activate(app.on(|app| {
        if app.chat.handle.borrow().is_none() {
            toggle(app);
        }
    }));
    let saved = app.collection.borrow().chat.clone();
    app.chat.entry.set_text(&saved.channel);
    if let Some(name) = channel(&saved.channel).filter(|_| saved.connected) {
        app.chat.start(app, name);
    }
    rebuild(app);
}

fn rebuild(app: &App) {
    let panel = &app.chat;
    let on = panel.handle.borrow().is_some();
    panel.toggle.set_label(if on {
        tr("Desconectar", "Disconnect")
    } else {
        tr("Conectar", "Connect")
    });
    panel.entry.set_sensitive(!on);
    panel.scroll.set_visible(on);
    if on {
        panel.status.set_text(tr("Conectando…", "Connecting…"));
    } else {
        panel.status.set_text(tr(
            "Lee el chat de un canal, sin iniciar sesión",
            "Read the chat of a channel, without signing in",
        ));
    }
}

#[cfg(test)]
pub fn message(id: &str, login: &str, text: &str) -> ChatMessage {
    ChatMessage {
        moderator: None,
        id: id.into(),
        login: login.into(),
        display_name: login.into(),
        color: Some(0x00_00ff),
        text: text.into(),
        action: false,
        badges: Vec::new(),
        emotes: Vec::new(),
        notice: None,
    }
}

#[test]
fn messages_are_escaped_and_readable() {
    let message = message("1", "Ana <b>", "1 < 2 & \u{1}</span>");
    let text = markup(&message);
    assert!(
        gtk::pango::parse_markup(&text, '\0').is_ok_and(|(_, plain, _)| plain == "Ana <b>  1 < 2 &  </span>")
    );
    for color in [0, 0x00_00ff, 0x8a_2be2, 0xff_ffff] {
        let c = readable(color);
        let light =
            0.299 * f64::from(c >> 16) + 0.587 * f64::from((c >> 8) & 255) + 0.114 * f64::from(c & 255);
        assert!(light / 255. > 0.54, "{color:06x} → {c:06x}");
    }
}
