//! GTK runs on the main thread and only describes what it wants. Devices,
//! encoding, network and files belong to the studio's own threads. Without
//! sources nothing is captured, and the only timer is that of the updates.
mod canvas;
mod chat;
mod destinations;
mod mixer;
mod settings;
mod sources;
mod update;

use crate::{
    config::Destination,
    i18n::tr,
    program::Snapshot,
    scene::{Collection, Video},
    settings::directory,
    store,
    studio::Studio,
};
use anyhow::{Context, Result, ensure};
use gtk::{
    Orientation::{Horizontal, Vertical},
    gio, glib,
    prelude::*,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(80);

pub fn run() -> Result<()> {
    let app = gtk::Application::builder()
        .application_id("dev.midu.Midulive")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let failed: Rc<RefCell<Option<anyhow::Error>>> = Rc::default();
    let (error, open) = (failed.clone(), Holder::default());
    app.connect_activate(move |app| {
        if let Err(e) = activate(app, &open, store::path().ok()) {
            *error.borrow_mut() = Some(e);
            app.quit();
        }
    });
    let result = app.run_with_args(&["midulive"]);
    if let Some(error) = failed.take() {
        return Err(error);
    }
    ensure!(result == glib::ExitCode::SUCCESS, "GTK exited with {result:?}");
    // Nothing is left open by now, so the new version can take its devices.
    crate::update::restart_if_asked()
}

/// Widgets only refer back to the studio weakly, so something has to own it.
type Holder = Rc<RefCell<Option<Rc<App>>>>;

fn activate(app: &gtk::Application, open: &Holder, path: Option<PathBuf>) -> Result<()> {
    if let Some(window) = app.active_window() {
        window.present();
    } else {
        open.replace(Some(App::open(app, path)?));
    }
    Ok(())
}

fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.);
    label.add_css_class("section");
    label
}

fn muted(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.);
    label.set_wrap(true);
    label.add_css_class("muted");
    label
}

fn button(text: &str) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.add_css_class("control");
    button
}

fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.add_css_class("icon");
    // Screen readers also take the name of an icon from here.
    button.set_tooltip_text(Some(label));
    button
}

/// A popover of plain actions that closes after each one.
fn menu(items: Vec<(String, Box<dyn Fn()>)>) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.add_css_class("menu");
    let list = gtk::Box::new(Vertical, 2);
    for (label, action) in items {
        let item = gtk::Button::with_label(&label);
        item.add_css_class("flat");
        if let Some(label) = item.child().and_downcast::<gtk::Label>() {
            label.set_xalign(0.);
        }
        let owner = popover.downgrade();
        item.connect_clicked(move |_| {
            if let Some(popover) = owner.upgrade() {
                popover.popdown();
            }
            action();
        });
        list.append(&item);
    }
    popover.set_child(Some(&list));
    popover
}

fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

struct App {
    window: gtk::ApplicationWindow,
    collection: RefCell<Collection>,
    /// Taken when the window closes, so files and devices end before the process.
    studio: RefCell<Option<Studio>>,
    path: Option<PathBuf>,
    canvas: canvas::Canvas,
    sources: sources::Panel,
    mixer: mixer::Mixer,
    destinations: destinations::Panel,
    chat: chat::Panel,
    settings: settings::Panel,
    update: update::Panel,
    status: gtk::Label,
    record: gtk::Button,
    live: gtk::Button,
    ticking: Cell<bool>,
    saving: RefCell<Option<glib::SourceId>>,
    closing: Cell<bool>,
    message: RefCell<Option<(Instant, String)>>,
    shown: RefCell<Snapshot>,
    /// Keeps the computer awake during a broadcast or a recording.
    awake: Cell<Option<u32>>,
    weak: OnceCell<std::rc::Weak<App>>,
}

impl App {
    fn open(app: &gtk::Application, path: Option<PathBuf>) -> Result<Rc<Self>> {
        let collection = path.as_deref().map(store::load).unwrap_or_default();
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Midulive · Linux ALPHA")
            .default_width(1240)
            .default_height(800)
            .build();
        let css = gtk::CssProvider::new();
        css.load_from_data(include_str!("studio.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&window),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_application_prefer_dark_theme(true);
        }
        let root = gtk::Box::new(Vertical, 14);
        root.add_css_class("studio");
        window.set_child(Some(&root));

        let header = gtk::Box::new(Horizontal, 12);
        let brand = gtk::Label::new(Some("Midulive"));
        brand.add_css_class("brand");
        let alpha = gtk::Label::new(Some("LINUX  ·  ALPHA"));
        alpha.add_css_class("badge");
        let spacer = gtk::Box::new(Horizontal, 0);
        spacer.set_hexpand(true);
        let recordings = button(tr("Grabaciones", "Recordings"));
        let settings = settings::Panel::new();
        let update = update::Panel::new();
        for widget in [
            brand.upcast_ref::<gtk::Widget>(),
            alpha.upcast_ref(),
            spacer.upcast_ref(),
            update.button.upcast_ref(),
            settings.button.upcast_ref(),
            recordings.upcast_ref(),
        ] {
            header.append(widget);
        }
        root.append(&header);

        let canvas = canvas::Canvas::new();
        let sources = sources::Panel::new();
        let mixer = mixer::Mixer::new();
        let destinations = destinations::Panel::new();
        let chat = chat::Panel::new();
        let right = gtk::Box::new(Vertical, 14);
        right.append(&destinations.root);
        right.append(&chat.root);
        let left = gtk::Box::new(Vertical, 14);
        left.set_hexpand(true);
        left.append(&canvas.frame);
        let panels = gtk::Box::new(Horizontal, 14);
        for panel in [&sources.scenes_box, &sources.sources_box, &mixer.root] {
            panel.add_css_class("panel");
            panels.append(panel);
        }
        panels.set_size_request(-1, 236);
        left.append(&panels);
        let body = gtk::Box::new(Horizontal, 14);
        body.set_vexpand(true);
        body.append(&left);
        body.append(&right);
        root.append(&body);

        let footer = gtk::Box::new(Horizontal, 12);
        let status = gtk::Label::new(None);
        status.set_xalign(0.);
        status.set_hexpand(true);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_width_chars(16);
        status.set_selectable(true);
        let record = button("");
        let live = button("");
        live.add_css_class("primary");
        for action in [&record, &live] {
            action.set_width_request(150);
        }
        footer.append(&status);
        footer.append(&record);
        footer.append(&live);
        root.append(&footer);

        let this = Rc::new(Self {
            window,
            collection: RefCell::new(collection),
            studio: RefCell::new(Some(Studio::start()?)),
            path,
            canvas,
            sources,
            mixer,
            destinations,
            chat,
            settings,
            update,
            status,
            record,
            live,
            ticking: Cell::new(false),
            saving: RefCell::default(),
            closing: Cell::new(false),
            message: RefCell::default(),
            shown: RefCell::default(),
            awake: Cell::new(None),
            weak: OnceCell::new(),
        });
        let _ = this.weak.set(Rc::downgrade(&this));
        this.connect();
        canvas::connect(&this);
        sources::connect(&this);
        mixer::connect(&this);
        destinations::connect(&this);
        settings::connect(&this);
        chat::connect(&this);
        update::connect(&this);
        recordings.connect_clicked(this.on(|app| {
            if let Err(error) = open_recordings() {
                app.say(&error.to_string());
            }
        }));
        this.rebuild();
        this.window.present();
        Ok(this)
    }

    /// A handler that does not keep the window alive.
    fn on<W>(&self, action: impl Fn(&Rc<Self>) + 'static) -> impl Fn(&W) + 'static {
        let weak = self.weak.get().cloned().unwrap_or_default();
        move |_| {
            if let Some(app) = weak.upgrade() {
                action(&app);
            }
        }
    }

    fn rc(&self) -> Option<Rc<Self>> {
        self.weak.get()?.upgrade()
    }

    fn studio<T>(&self, read: impl FnOnce(&Studio) -> T) -> Option<T> {
        self.studio.borrow().as_ref().map(read)
    }

    fn connect(&self) {
        self.record.connect_clicked(self.on(|app| app.toggle_record()));
        self.live.connect_clicked(self.on(|app| app.toggle_live()));
        let weak = self.weak.get().cloned().unwrap_or_default();
        self.window.connect_close_request(move |_| {
            let Some(app) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if app.active() && !app.closing.replace(true) {
                // Finish the file and say goodbye to each server first.
                app.studio(|studio| {
                    studio.stop_stream();
                    studio.stop_record();
                });
                app.refresh();
                return glib::Propagation::Stop;
            }
            if app.active() {
                return glib::Propagation::Stop;
            }
            app.save_now();
            app.chat.stop();
            app.studio.take();
            glib::Propagation::Proceed
        });
    }

    fn active(&self) -> bool {
        self.studio(|s| s.snapshot().active()).unwrap_or(false)
    }

    /// Apply a change of the scenes, sound or quality.
    fn change(&self, edit: impl FnOnce(&mut Collection)) {
        edit(&mut self.collection.borrow_mut());
        self.studio(|s| s.update(&self.collection.borrow()));
        self.save_later();
        self.tick_while_needed();
        self.canvas.selection.queue_draw();
    }

    /// The same, when lists or labels also have to be drawn again.
    fn restructure(&self, edit: impl FnOnce(&mut Collection)) {
        self.change(edit);
        self.rebuild();
    }

    fn rebuild(&self) {
        if let Some(app) = self.rc() {
            canvas::rebuild(&app);
            sources::rebuild(&app);
            mixer::rebuild(&app);
            destinations::rebuild(&app);
            settings::rebuild(&app);
        }
        self.studio(|s| s.update(&self.collection.borrow()));
        self.tick_while_needed();
        self.refresh();
    }

    fn save_later(&self) {
        if self.saving.borrow().is_some() {
            return;
        }
        let weak = self.weak.get().cloned().unwrap_or_default();
        let id = glib::timeout_add_local_once(Duration::from_millis(700), move || {
            if let Some(app) = weak.upgrade() {
                app.saving.take();
                app.save_now();
            }
        });
        self.saving.replace(Some(id));
    }

    fn save_now(&self) {
        if let Some(id) = self.saving.take() {
            id.remove();
        }
        if let Some(path) = &self.path
            && let Err(error) = store::save(path, &self.collection.borrow())
        {
            self.say(&format!(
                "{}: {error:#}",
                tr("No se guardaron los ajustes", "Settings were not saved")
            ));
        }
    }

    /// A message that stays for a while instead of the status.
    fn say(&self, text: &str) {
        self.message.replace(Some((Instant::now(), text.to_owned())));
        self.refresh();
        self.tick_while_needed();
    }

    fn video(&self) -> Video {
        self.collection.borrow().video.clone()
    }

    fn toggle_record(&self) {
        let recording = self.studio(|s| s.snapshot().recording_since.is_some());
        if recording == Some(true) {
            self.studio(Studio::stop_record);
        } else {
            match directory(false) {
                Ok(directory) => {
                    self.studio(|s| s.record(directory));
                }
                Err(error) => self.say(&format!("{error:#}")),
            }
        }
        self.refresh();
        self.tick_while_needed();
    }

    fn toggle_live(&self) {
        let live = self.studio(|s| s.snapshot().live_since.is_some());
        if live == Some(true) {
            self.confirm(
                tr("¿Terminar el directo?", "End the broadcast?"),
                "",
                tr("Terminar", "End"),
                |app| {
                    app.studio(Studio::stop_stream);
                    app.refresh();
                },
            );
            return;
        }
        let destinations = match self.destinations.collect(&self.collection.borrow()) {
            Ok(destinations) => destinations,
            Err(error) => return self.say(&format!("{error:#}")),
        };
        let hosts = destinations.iter().map(describe).collect::<Vec<_>>().join("\n");
        let pending = RefCell::new(Some(destinations));
        self.confirm(
            tr("¿Empezar el directo?", "Start broadcasting?"),
            &hosts,
            tr("Emitir", "Go live"),
            move |app| {
                if let Some(destinations) = pending.take() {
                    app.destinations.remember(app);
                    app.studio(|s| s.stream(destinations));
                    app.refresh();
                    app.tick_while_needed();
                }
            },
        );
    }

    fn confirm(&self, title: &str, detail: &str, accept: &str, action: impl Fn(&App) + 'static) {
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&self.window)
            .modal(true)
            .buttons(gtk::ButtonsType::Cancel)
            .text(title)
            .secondary_text(detail)
            .build();
        dialog.add_button(accept, gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let weak = self.weak.get().cloned().unwrap_or_default();
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response == gtk::ResponseType::Accept
                && let Some(app) = weak.upgrade()
            {
                action(&app);
            }
        });
        dialog.present();
    }

    /// One timer, and only while something is being captured or sent.
    fn tick_while_needed(&self) {
        if self.ticking.replace(true) {
            return;
        }
        let weak = self.weak.get().cloned().unwrap_or_default();
        glib::timeout_add_local(TICK, move || {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            app.refresh();
            let collection = app.collection.borrow();
            let waiting =
                !collection.sources.is_empty() || collection.mic.enabled || collection.system.enabled;
            if waiting || app.active() || app.message.borrow().is_some() {
                glib::ControlFlow::Continue
            } else {
                app.ticking.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    /// An idle desktop would lock the captured screen or suspend the stream.
    fn keep_awake(&self, on: bool) {
        let Some(app) = self.window.application() else {
            return;
        };
        match (on, self.awake.get()) {
            (true, None) => {
                let flags = gtk::ApplicationInhibitFlags::IDLE | gtk::ApplicationInhibitFlags::SUSPEND;
                let reason = tr("Emitiendo o grabando", "Streaming or recording");
                self.awake
                    .set(Some(app.inhibit(Some(&self.window), flags, Some(reason))));
            }
            (false, Some(cookie)) => {
                // Zero means that the desktop has no way to do it.
                if cookie != 0 {
                    app.uninhibit(cookie);
                }
                self.awake.set(None);
            }
            _ => {}
        }
    }

    fn refresh(&self) {
        let Some((snapshot, canvas, tokens)) = self.studio(|s| (s.snapshot(), s.canvas(), s.tokens())) else {
            return;
        };
        for (id, token) in tokens {
            let mut collection = self.collection.borrow_mut();
            if let Some(source) = collection.sources.iter_mut().find(|s| s.id == id)
                && source.token != token
            {
                source.token = token;
                drop(collection);
                self.save_later();
            }
        }
        if let Some(app) = self.rc() {
            canvas::refresh(&app);
            sources::refresh(&app);
            mixer::refresh(&app);
            destinations::refresh(&app, &snapshot);
            settings::refresh(&app, &snapshot);
            update::refresh(&app, snapshot.active());
        }
        let (live, recording) = (snapshot.live_since.is_some(), snapshot.recording_since.is_some());
        for (action, on, start, stop) in [
            (
                &self.record,
                recording,
                tr("Grabar", "Record"),
                tr("Detener grabación", "Stop recording"),
            ),
            (
                &self.live,
                live,
                tr("Emitir", "Go live"),
                tr("Terminar directo", "End stream"),
            ),
        ] {
            action.set_label(if on { stop } else { start });
            action.set_sensitive(!self.closing.get() && (on || (canvas.is_some() && !snapshot.busy)));
            if on {
                action.add_css_class("stop");
            } else {
                action.remove_css_class("stop");
            }
        }
        self.status.set_text(&self.status_text(&snapshot));
        self.keep_awake(snapshot.active());
        if self.shown.borrow().active() && !snapshot.active() {
            // Changes that had to wait for the end of the broadcast.
            self.studio(|s| s.update(&self.collection.borrow()));
        }
        if self.closing.get() && !snapshot.active() {
            self.window.close();
        }
        self.shown.replace(snapshot);
    }

    fn status_text(&self, s: &Snapshot) -> String {
        if self.closing.get() {
            return tr("Finalizando…", "Finishing…").into();
        }
        let fresh = |since: &Instant| since.elapsed() < Duration::from_secs(8);
        if self
            .message
            .borrow()
            .as_ref()
            .is_some_and(|(since, _)| !fresh(since))
        {
            self.message.take();
        }
        if let Some((_, text)) = &*self.message.borrow() {
            return text.clone();
        }
        let mut parts = Vec::new();
        for (since, label) in [
            (s.live_since, tr("EN DIRECTO", "LIVE")),
            (s.recording_since, tr("GRABANDO", "REC")),
        ] {
            if let Some(since) = since {
                let t = since.elapsed().as_secs();
                parts.push(format!(
                    "{label} {:02}:{:02}:{:02}",
                    t / 3600,
                    t / 60 % 60,
                    t % 60
                ));
            }
        }
        if let (false, Some(encoder)) = (parts.is_empty(), s.encoder) {
            parts.push(format!(
                "{} · {:.0} fps · {} kbps",
                encoder.plugin(),
                s.fps,
                s.kbps
            ));
            let lost: u64 = s.receivers.iter().map(|r| r.dropped).sum();
            if s.dropped + lost > 0 {
                parts.push(format!(
                    "{} {} / {} {lost}",
                    tr("Perdidos: equipo", "Dropped: computer"),
                    s.dropped,
                    tr("red", "network")
                ));
            }
        }
        if let Some(error) = &s.error {
            parts.push(error.chars().take(160).collect());
        } else if s.finishing {
            parts.push(tr("Finalizando…", "Finishing…").into());
        } else if s.busy {
            parts.push(tr("Preparando…", "Preparing…").into());
        } else if parts.is_empty() {
            let waiting = self.studio(Studio::canvas).flatten().is_none();
            parts.push(match &s.saved {
                Some(path) => format!("{} {}", tr("Guardado en", "Saved to"), path.display()),
                None if self.collection.borrow().sources.is_empty() => {
                    tr("Añade una fuente para empezar", "Add a source to start").into()
                }
                None if waiting => tr("Preparando las fuentes…", "Preparing sources…").into(),
                None => tr("Listo", "Ready").into(),
            });
        }
        parts.join("  ·  ")
    }
}

fn describe(d: &Destination) -> String {
    let security = if d.server.starts_with("rtmps://") {
        "RTMPS"
    } else {
        tr("RTMP sin cifrar", "Unencrypted RTMP")
    };
    format!("{security} · {}", d.name)
}

fn open_recordings() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = directory(false)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .context("Cannot open recordings directory")?;
    let uri = gio::File::for_path(dir).uri();
    gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE)?;
    Ok(())
}

#[cfg(test)]
mod tests;
