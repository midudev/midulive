//! Up to three destinations, with servers and keys only in memory and, if the
//! person asks for it, in the system keyring.
use super::{App, clear, heading, icon_button, muted};
use crate::{
    config::{Destination, Platform},
    endpoint,
    engine::output::DestState,
    i18n::tr,
    program::Snapshot,
    scene::{Collection, MAX_DESTINATIONS, Target},
    secrets,
    settings::destination,
};
use anyhow::{Context, Result, ensure};
use gtk::{
    Orientation::{Horizontal, Vertical},
    glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

struct Row {
    id: u64,
    platform: Platform,
    root: gtk::Box,
    enabled: gtk::CheckButton,
    details: gtk::Box,
    server: gtk::Entry,
    key: gtk::PasswordEntry,
    status: gtk::Label,
}

pub struct Panel {
    pub root: gtk::Box,
    list: gtk::Box,
    rows: RefCell<Vec<Row>>,
    add: gtk::MenuButton,
    remember: gtk::CheckButton,
    plain: gtk::CheckButton,
    filling: Cell<bool>,
    loaded: Cell<bool>,
}

impl Panel {
    pub fn new() -> Self {
        let root = gtk::Box::new(Vertical, 10);
        root.add_css_class("panel");
        root.set_width_request(300);
        // Titles expand inside the panel. The canvas takes the free width.
        root.set_hexpand(false);
        let top = gtk::Box::new(Horizontal, 6);
        let title = heading(tr("DESTINOS", "DESTINATIONS"));
        title.set_hexpand(true);
        let add = gtk::MenuButton::new();
        add.set_icon_name("list-add-symbolic");
        add.add_css_class("flat");
        add.set_tooltip_text(Some(tr("Añadir destino", "Add destination")));
        top.append(&title);
        top.append(&add);
        root.append(&top);
        let list = gtk::Box::new(Vertical, 12);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        // As tall as the destinations, up to a point. The chat takes the rest.
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(330);
        scroll.set_child(Some(&list));
        root.append(&scroll);
        let remember = gtk::CheckButton::with_label(tr(
            "Recordar claves en el llavero",
            "Remember keys in the keyring",
        ));
        let plain = gtk::CheckButton::with_label(tr("Permitir RTMP sin cifrar", "Allow unencrypted RTMP"));
        root.append(&remember);
        root.append(&plain);
        Self {
            root,
            list,
            rows: RefCell::default(),
            add,
            remember,
            plain,
            filling: Cell::new(false),
            loaded: Cell::new(false),
        }
    }

    pub fn collect(&self, collection: &Collection) -> Result<Vec<Destination>> {
        let mut destinations = Vec::new();
        for row in self.rows.borrow().iter().filter(|r| r.enabled.is_active()) {
            let mut checked = destination(&row.server.text(), &row.key.text(), self.plain.is_active())
                .with_context(|| row.platform.label().to_owned())?;
            checked.platform = row.platform;
            checked.name = format!("{} · {}", row.platform.label(), checked.name);
            let (size, fps) = (collection.video.size(), collection.video.fps);
            if let Some(limit) = row.platform.video_limits_exceeded(size, fps) {
                anyhow::bail!("{}: {limit}", row.platform.label());
            }
            destinations.push(checked);
        }
        ensure!(
            !destinations.is_empty(),
            "{}",
            tr("Activa al menos un destino", "Enable at least one destination")
        );
        Ok(destinations)
    }

    /// Save the keys that are about to be used, away from the interface.
    pub fn remember(&self, app: &App) {
        if !app.collection.borrow().remember_keys {
            return;
        }
        let used: Vec<_> = self
            .rows
            .borrow()
            .iter()
            .filter(|r| r.enabled.is_active())
            .map(|r| {
                let (server, key) = (r.server.text().to_string(), r.key.text().to_string());
                (
                    r.id,
                    r.platform,
                    zeroize::Zeroizing::new(server),
                    zeroize::Zeroizing::new(key),
                )
            })
            .collect();
        background(app, move || {
            used.iter()
                .try_for_each(|(id, platform, server, key)| secrets::save(*id, platform.label(), server, key))
        });
    }
}

/// Keyring calls may wait for a password prompt.
fn background(app: &App, work: impl FnOnce() -> Result<()> + Send + 'static) {
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(work());
    });
    let Some(app) = app.rc() else { return };
    glib::spawn_future_local(async move {
        if let Ok(Err(error)) = receiver.recv().await {
            app.say(&format!("{}: {error:#}", tr("Llavero", "Keyring")));
        }
    });
}

fn load(app: &Rc<App>) {
    let (wanted, ids) = {
        let c = app.collection.borrow();
        (
            c.remember_keys,
            c.targets.iter().map(|t| t.id).collect::<Vec<_>>(),
        )
    };
    if !wanted || app.destinations.loaded.replace(true) {
        return;
    }
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(secrets::load(&ids));
    });
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        let Ok(result) = receiver.recv().await else { return };
        let Some(app) = weak.upgrade() else { return };
        match result {
            Ok(found) => {
                for (id, (server, key)) in found {
                    let rows = app.destinations.rows.borrow();
                    // Never over something typed while the keyring was opening.
                    if let Some(row) = rows.iter().find(|r| r.id == id)
                        && row.key.text().is_empty()
                    {
                        row.server.set_text(&server);
                        row.key.set_text(&key);
                    }
                }
            }
            Err(error) => app.say(&format!("{}: {error:#}", tr("Llavero", "Keyring"))),
        }
    });
}

fn row(app: &Rc<App>, target: &Target) -> Row {
    let (id, platform) = (target.id, target.platform);
    let root = gtk::Box::new(Vertical, 6);
    let top = gtk::Box::new(Horizontal, 6);
    let enabled = gtk::CheckButton::with_label(platform.label());
    enabled.set_hexpand(true);
    enabled.set_active(target.enabled);
    top.append(&enabled);
    let page = platform.live_page();
    if let Some(page) = page {
        let open = gtk::Button::with_label("↗");
        open.add_css_class("flat");
        open.add_css_class("icon");
        open.set_tooltip_text(Some(tr("Abrir su panel de directos", "Open its live dashboard")));
        open.connect_clicked(app.on(move |app| {
            let launched = gtk::gio::AppInfo::launch_default_for_uri(page, gtk::gio::AppLaunchContext::NONE);
            if let Err(error) = launched {
                app.say(error.message());
            }
        }));
        top.append(&open);
    }
    let remove = icon_button("user-trash-symbolic", tr("Quitar", "Remove"));
    top.append(&remove);
    root.append(&top);
    let server = gtk::Entry::builder()
        .text(platform.default_server())
        .placeholder_text("rtmps://…")
        .max_length(endpoint::MAX_SERVER as i32)
        .width_chars(10)
        .build();
    let key = gtk::PasswordEntry::builder()
        .placeholder_text(tr("Clave de emisión", "Stream key"))
        .show_peek_icon(true)
        .build();
    if let Some(text) = key.delegate().and_downcast::<gtk::Text>() {
        text.set_max_length(endpoint::MAX_KEY as i32);
        text.set_width_chars(10);
    }
    let details = gtk::Box::new(Vertical, 6);
    details.append(&server);
    details.append(&key);
    let hint = muted(platform.hint());
    hint.set_max_width_chars(30);
    details.append(&hint);
    details.set_visible(target.enabled);
    root.append(&details);
    let status = muted("");
    status.set_visible(false);
    root.append(&status);
    // A key belongs to one server. Another server must not receive it.
    let weak = key.downgrade();
    server.connect_changed(move |_| {
        if let Some(key) = weak.upgrade() {
            key.set_text("");
        }
    });
    enabled.connect_toggled(app.on(move |app| {
        if app.destinations.filling.get() {
            return;
        }
        let rows = app.destinations.rows.borrow();
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            return;
        };
        let on = row.enabled.is_active();
        row.details.set_visible(on);
        drop(rows);
        app.change(|c| {
            if let Some(target) = c.targets.iter_mut().find(|t| t.id == id) {
                target.enabled = on;
            }
        });
        // It also says how much the chosen platforms accept.
        super::settings::rebuild(app);
    }));
    remove.connect_clicked(app.on(move |app| {
        if app.collection.borrow().remember_keys {
            background(app, move || secrets::forget(id));
        }
        app.restructure(|c| c.targets.retain(|t| t.id != id));
    }));
    Row {
        id,
        platform,
        root,
        enabled,
        details,
        server,
        key,
        status,
    }
}

pub fn connect(app: &Rc<App>) {
    let popover = gtk::Popover::new();
    let list = gtk::Box::new(Vertical, 2);
    for platform in Platform::ALL {
        let item = gtk::Button::with_label(platform.label());
        item.add_css_class("flat");
        let owner = popover.downgrade();
        item.connect_clicked(app.on(move |app| {
            if let Some(popover) = owner.upgrade() {
                popover.popdown();
            }
            app.restructure(|c| {
                if let Some(id) = c.add_target(platform)
                    && let Some(target) = c.targets.iter_mut().find(|t| t.id == id)
                {
                    target.enabled = true;
                }
            });
        }));
        list.append(&item);
    }
    popover.set_child(Some(&list));
    app.destinations.add.set_popover(Some(&popover));
    app.destinations.remember.connect_toggled(app.on(|app| {
        if app.destinations.filling.get() {
            return;
        }
        let on = app.destinations.remember.is_active();
        app.change(|c| c.remember_keys = on);
        if on {
            app.destinations.loaded.set(true);
        } else {
            let ids: Vec<_> = app.collection.borrow().targets.iter().map(|t| t.id).collect();
            background(app, move || ids.into_iter().try_for_each(secrets::forget));
        }
    }));
}

pub fn rebuild(app: &Rc<App>) {
    let panel = &app.destinations;
    panel.filling.set(true);
    let (targets, remember) = {
        let c = app.collection.borrow();
        (c.targets.clone(), c.remember_keys)
    };
    panel.remember.set_active(remember);
    panel.add.set_sensitive(targets.len() < MAX_DESTINATIONS);
    // Keep the rows that exist. They hold keys that are saved nowhere else.
    let same = panel
        .rows
        .borrow()
        .iter()
        .map(|r| r.id)
        .eq(targets.iter().map(|t| t.id));
    if !same {
        let mut old = panel.rows.take();
        clear(&panel.list);
        let rows: Vec<Row> = targets
            .iter()
            .map(|target| match old.iter().position(|r| r.id == target.id) {
                Some(index) => old.swap_remove(index),
                None => row(app, target),
            })
            .collect();
        for row in &rows {
            panel.list.append(&row.root);
        }
        if rows.is_empty() {
            panel.list.append(&hint());
        }
        panel.rows.replace(rows);
    }
    panel.filling.set(false);
    load(app);
}

fn hint() -> gtk::Label {
    muted(tr(
        "Pulsa + para añadir una plataforma.",
        "Press + to add a platform.",
    ))
}

pub fn refresh(app: &Rc<App>, snapshot: &Snapshot) {
    let panel = &app.destinations;
    let live = snapshot.live_since.is_some();
    // Receivers are matched by order, so the list waits while it connects.
    let fixed = live || snapshot.busy;
    panel
        .add
        .set_sensitive(!fixed && panel.rows.borrow().len() < MAX_DESTINATIONS);
    panel.plain.set_sensitive(!fixed);
    let mut receivers = snapshot.receivers.iter();
    for row in &*panel.rows.borrow() {
        row.root.set_sensitive(!fixed);
        let receiver = if live && row.enabled.is_active() {
            receivers.next()
        } else {
            None
        };
        row.status.set_visible(receiver.is_some());
        let Some(receiver) = receiver else { continue };
        let text = match &receiver.state {
            DestState::Connecting => tr("Conectando…", "Connecting…").to_owned(),
            DestState::Live => format!("● {} · {} kbps", tr("En directo", "Live"), receiver.kbps),
            DestState::Reconnecting { attempt, error } => {
                format!("{} ({attempt}) · {error}", tr("Reconectando", "Reconnecting"))
            }
            DestState::Failed(error) => error.clone(),
            DestState::Stopped => tr("Detenido", "Stopped").to_owned(),
        };
        if row.status.text() != text {
            row.status.set_text(&text);
        }
    }
}

#[cfg(test)]
impl Panel {
    pub fn fill(&self, index: usize, server: &str, key: &str) {
        let rows = self.rows.borrow();
        rows[index].server.set_text(server);
        rows[index].key.set_text(key);
    }

    pub fn key(&self, index: usize) -> String {
        self.rows.borrow()[index].key.text().into()
    }
}
