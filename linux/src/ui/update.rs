//! The button of a new version. It is hidden until there is one.
use super::{App, button};
use crate::{i18n::tr, update, updates::Phase};
use gtk::{gio, glib, prelude::*};
use std::{cell::RefCell, rc::Rc};

pub struct Panel {
    pub button: gtk::Button,
    pub(super) updater: RefCell<update::Updater>,
}

impl Panel {
    pub fn new() -> Self {
        let button = button("");
        button.add_css_class("primary");
        button.set_visible(false);
        Self {
            button,
            updater: RefCell::new(update::updater()),
        }
    }
}

pub fn connect(app: &Rc<App>) {
    app.update.button.connect_clicked(app.on(press));
    let weak = Rc::downgrade(app);
    glib::timeout_add_seconds_local(1, move || {
        let Some(app) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if app.update.updater.borrow_mut().tick() {
            changed(&app);
        }
        glib::ControlFlow::Continue
    });
}

pub(super) fn changed(app: &Rc<App>) {
    let failed = match &app.update.updater.borrow().phase {
        Phase::Failed(error) => Some(error.clone()),
        _ => None,
    };
    match failed {
        Some(error) => app.say(&error),
        None => app.refresh(),
    }
}

pub fn refresh(app: &Rc<App>, active: bool) {
    let updater = app.update.updater.borrow();
    let button = &app.update.button;
    let label = updater.label();
    button.set_visible(label.is_some());
    if let Some(label) = label
        && button.label().as_deref() != Some(&label)
    {
        button.set_label(&label);
    }
    // The page can be opened at any time. The rest waits for the broadcast.
    let busy = matches!(updater.phase, Phase::Downloading(_));
    button.set_sensitive(!app.closing.get() && !busy && (!active || !update::can_install()));
}

fn press(app: &Rc<App>) {
    if !update::can_install() {
        let page = app
            .update
            .updater
            .borrow()
            .release
            .as_ref()
            .map(|r| r.page.clone());
        if let Some(page) = page
            && let Err(error) = gio::AppInfo::launch_default_for_uri(&page, gio::AppLaunchContext::NONE)
        {
            app.say(&format!("{page}: {error}"));
        }
        return;
    }
    if app.active() {
        return;
    }
    if !matches!(app.update.updater.borrow().phase, Phase::Ready(())) {
        app.update.updater.borrow_mut().download(update::install);
        return changed(app);
    }
    app.confirm(
        tr("¿Reiniciar Midulive?", "Restart Midulive?"),
        tr(
            "La versión nueva ya está instalada. Se abrirá con tus escenas.",
            "The new version is installed. It will open with your scenes.",
        ),
        tr("Reiniciar", "Restart"),
        |app| {
            // Something may have started with the question on the screen.
            if !app.active() {
                update::restart_after_closing();
                app.window.close();
            }
        },
    );
}
