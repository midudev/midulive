//! Scenes and the sources of the current one.
use super::{App, button, clear, heading, icon_button, menu, muted};
use crate::{
    devices::{self, Device},
    feed::Phase,
    i18n::tr,
    scene::Kind,
};
use gtk::{
    Align,
    Orientation::{Horizontal, Vertical},
    glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

struct Row {
    source: u64,
    root: gtk::Box,
    warning: gtk::Button,
    /// Order and removal, only for the selected row.
    actions: gtk::Box,
}

pub struct Panel {
    pub scenes_box: gtk::Box,
    pub sources_box: gtk::Box,
    scenes: gtk::Box,
    sources: gtk::Box,
    add_scene: gtk::Button,
    add_source: gtk::Button,
    rows: RefCell<Vec<Row>>,
    /// Looking for cameras before showing the menu.
    listing: Cell<bool>,
}

fn section(title: &str, add: &gtk::Button) -> (gtk::Box, gtk::Box) {
    let root = gtk::Box::new(Vertical, 8);
    let top = gtk::Box::new(Horizontal, 6);
    let title = heading(title);
    title.set_hexpand(true);
    top.append(&title);
    top.append(add);
    root.append(&top);
    let list = gtk::Box::new(Vertical, 2);
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list));
    root.append(&scroll);
    (root, list)
}

impl Panel {
    pub fn new() -> Self {
        let add_scene = icon_button("list-add-symbolic", tr("Añadir escena", "Add scene"));
        let add_source = icon_button("list-add-symbolic", tr("Añadir fuente", "Add source"));
        let (scenes_box, scenes) = section(tr("ESCENAS", "SCENES"), &add_scene);
        let (sources_box, sources) = section(tr("FUENTES", "SOURCES"), &add_source);
        scenes_box.set_width_request(190);
        scenes_box.set_hexpand(false);
        sources_box.set_hexpand(true);
        Self {
            scenes_box,
            sources_box,
            scenes,
            sources,
            add_scene,
            add_source,
            rows: RefCell::default(),
            listing: Cell::new(false),
        }
    }
}

pub fn add(app: &Rc<App>, name: &str, kind: Kind) {
    let mut added = None;
    app.restructure(|c| added = c.add(name, kind));
    match added {
        Some(id) => {
            app.canvas.select(Some(id));
            refresh(app);
        }
        None => app.say(tr("No caben más fuentes", "No room for more sources")),
    }
}

pub fn remove(app: &Rc<App>, source: u64) {
    app.restructure(|c| c.remove_layer(source));
}

/// Change what a source shows.
pub fn edit(app: &Rc<App>, source: u64) {
    let kind = app.collection.borrow().source(source).map(|s| s.kind.clone());
    match kind {
        Some(Kind::Text {
            text,
            color,
            backdrop,
        }) => text_dialog(app, Some(source), &text, color, backdrop),
        Some(Kind::Image { .. }) => image_dialog(app, Some(source)),
        Some(Kind::Screen) => {
            // Without a saved grant the portal always shows its picker.
            app.change(|c| {
                if let Some(source) = c.sources.iter_mut().find(|s| s.id == source) {
                    source.token = None;
                }
            });
            app.studio(|s| s.restart(source));
        }
        _ => {}
    }
}

fn replace(app: &Rc<App>, source: u64, kind: Kind) {
    app.restructure(|c| {
        if let Some(source) = c.sources.iter_mut().find(|s| s.id == source) {
            source.name = name(&kind);
            source.kind = kind;
        }
    });
}

fn name(kind: &Kind) -> String {
    match kind {
        Kind::Text { text, .. } => {
            let line = text.lines().next().unwrap_or_default();
            line.chars().take(40).collect()
        }
        Kind::Image { path } => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn image_dialog(app: &Rc<App>, source: Option<u64>) {
    let dialog = gtk::FileChooserNative::new(
        Some(tr("Elegir imagen", "Choose image")),
        Some(&app.window),
        gtk::FileChooserAction::Open,
        None,
        None,
    );
    let filter = gtk::FileFilter::new();
    filter.add_pixbuf_formats();
    filter.set_name(Some(tr("Imágenes", "Images")));
    dialog.add_filter(&filter);
    let weak = Rc::downgrade(app);
    // The native dialog only lives as long as something holds it.
    let keep = RefCell::new(Some(dialog.clone()));
    dialog.connect_response(move |dialog, response| {
        keep.take();
        let Some(app) = weak.upgrade() else { return };
        if response == gtk::ResponseType::Accept
            && let Some(path) = dialog.file().and_then(|f| f.path())
        {
            let kind = Kind::Image { path };
            match source {
                Some(source) => replace(&app, source, kind),
                None => add(&app, &name(&kind), kind),
            }
        }
    });
    dialog.show();
}

fn text_dialog(app: &Rc<App>, source: Option<u64>, text: &str, color: u32, backdrop: bool) {
    let window = gtk::Window::builder()
        .transient_for(&app.window)
        .modal(true)
        .title(tr("Texto", "Text"))
        .default_width(420)
        .resizable(false)
        .build();
    let root = gtk::Box::new(Vertical, 12);
    root.add_css_class("studio");
    let view = gtk::TextView::new();
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_accepts_tab(false);
    view.buffer().set_text(text);
    view.add_css_class("editor");
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_min_content_height(110);
    scroll.set_child(Some(&view));
    root.append(&scroll);
    let options = gtk::Box::new(Horizontal, 12);
    let channel = |shift: u32| (color >> shift & 255) as f32 / 255.;
    let picker = gtk::ColorButton::with_rgba(&gtk::gdk::RGBA::new(channel(16), channel(8), channel(0), 1.));
    let back = gtk::CheckButton::with_label(tr("Fondo oscuro", "Dark background"));
    back.set_active(backdrop);
    options.append(&picker);
    options.append(&back);
    root.append(&options);
    let accept = button(tr("Aceptar", "OK"));
    accept.add_css_class("primary");
    accept.set_halign(Align::End);
    root.append(&accept);
    window.set_child(Some(&root));
    let (weak, owner) = (Rc::downgrade(app), window.downgrade());
    accept.connect_clicked(move |_| {
        let (Some(app), Some(window)) = (weak.upgrade(), owner.upgrade()) else {
            return;
        };
        let buffer = view.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let text: String = text.trim().chars().take(500).collect();
        if !text.is_empty() {
            let rgba = gtk::prelude::ColorChooserExt::rgba(&picker);
            let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
            let kind = Kind::Text {
                text,
                color: byte(rgba.red()) << 16 | byte(rgba.green()) << 8 | byte(rgba.blue()),
                backdrop: back.is_active(),
            };
            match source {
                Some(source) => replace(&app, source, kind),
                None => add(&app, &name(&kind), kind),
            }
        }
        window.close();
    });
    window.present();
}

fn add_menu(app: &Rc<App>, cameras: Vec<Device>) -> gtk::Popover {
    let action = |run: Box<dyn Fn(&Rc<App>)>| -> Box<dyn Fn()> {
        let weak = Rc::downgrade(app);
        Box::new(move || {
            if let Some(app) = weak.upgrade() {
                run(&app);
            }
        })
    };
    let mut items: Vec<(String, Box<dyn Fn()>)> = vec![(
        tr("Pantalla o ventana…", "Screen or window…").into(),
        action(Box::new(|app| add(app, tr("Pantalla", "Screen"), Kind::Screen))),
    )];
    // On Wayland this would only show the few programs that still use X11.
    if gtk::prelude::WidgetExt::display(&app.window)
        .type_()
        .name()
        .contains("X11")
    {
        items.push((
            tr("Escritorio X11 completo", "Whole X11 desktop").into(),
            action(Box::new(|app| add(app, tr("Escritorio", "Desktop"), Kind::X11))),
        ));
    }
    for camera in cameras {
        let label = format!("{} · {}", tr("Cámara", "Camera"), camera.name);
        items.push((
            label,
            action(Box::new(move |app| {
                add(
                    app,
                    &camera.name,
                    Kind::Camera {
                        device: camera.id.clone(),
                    },
                );
            })),
        ));
    }
    items.push((
        tr("Imagen…", "Image…").into(),
        action(Box::new(|app| image_dialog(app, None))),
    ));
    items.push((
        tr("Texto…", "Text…").into(),
        action(Box::new(|app| text_dialog(app, None, "", 0xff_ffff, true))),
    ));
    items.push((
        tr("Señal de prueba", "Test pattern").into(),
        action(Box::new(|app| {
            add(app, tr("Señal de prueba", "Test pattern"), Kind::Test)
        })),
    ));
    for source in app.collection.borrow().elsewhere() {
        let id = source.id;
        items.push((
            format!("{} «{}»", tr("Usar también", "Also use"), source.name),
            action(Box::new(move |app| app.restructure(|c| c.place(id)))),
        ));
    }
    menu(items)
}

/// Listing cameras opens each of them, and one that is asleep takes a while.
fn choose(app: &Rc<App>) {
    if app.sources.listing.replace(true) {
        return;
    }
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(devices::cameras());
    });
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        let found = glib::future_with_timeout(Duration::from_secs(4), receiver.recv()).await;
        let Some(app) = weak.upgrade() else { return };
        app.sources.listing.set(false);
        // The window may have closed in the meantime.
        if app.studio.borrow().is_some() {
            let cameras = found.ok().and_then(Result::ok).unwrap_or_default();
            popup(&add_menu(&app, cameras), &app.sources.add_source);
        }
    });
}

fn popup(popover: &gtk::Popover, parent: &impl IsA<gtk::Widget>) {
    popover.set_parent(parent);
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}

fn rename(app: &Rc<App>, scene: u64, parent: &gtk::ToggleButton) {
    let popover = gtk::Popover::new();
    let entry = gtk::Entry::new();
    entry.set_max_length(40);
    entry.set_text(&parent.label().unwrap_or_default());
    popover.set_child(Some(&entry));
    let (weak, owner) = (Rc::downgrade(app), popover.downgrade());
    entry.connect_activate(move |entry| {
        let text = entry.text().trim().to_owned();
        if let Some(popover) = owner.upgrade() {
            popover.popdown();
        }
        let weak = weak.clone();
        // The list is drawn again, so let the popover leave it first.
        glib::idle_add_local_once(move || {
            if let Some(app) = weak.upgrade()
                && !text.is_empty()
            {
                app.restructure(|c| {
                    if let Some(scene) = c.scenes.iter_mut().find(|s| s.id == scene) {
                        scene.name = text;
                    }
                });
            }
        });
    });
    popup(&popover, parent);
}

pub fn connect(app: &Rc<App>) {
    app.sources.add_scene.connect_clicked(app.on(|app| {
        app.restructure(|c| {
            let name = format!("{} {}", tr("Escena", "Scene"), c.scenes.len() + 1);
            c.add_scene(&name);
        });
    }));
    app.sources.add_source.connect_clicked(app.on(choose));
}

pub fn rebuild(app: &Rc<App>) {
    let panel = &app.sources;
    clear(&panel.scenes);
    let collection = app.collection.borrow();
    for scene in &collection.scenes {
        let id = scene.id;
        let item = gtk::ToggleButton::with_label(&scene.name);
        item.add_css_class("flat");
        item.add_css_class("scene");
        if let Some(label) = item.child().and_downcast::<gtk::Label>() {
            label.set_xalign(0.);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        }
        item.set_active(id == collection.current);
        item.connect_clicked(app.on(move |app| app.restructure(|c| c.current = id)));
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_SECONDARY);
        let (weak, target) = (Rc::downgrade(app), item.downgrade());
        click.connect_pressed(move |_, _, _, _| {
            let (Some(app), Some(target)) = (weak.upgrade(), target.upgrade()) else {
                return;
            };
            let (a, b, t) = (Rc::downgrade(&app), Rc::downgrade(&app), target.downgrade());
            let mut items: Vec<(String, Box<dyn Fn()>)> = vec![(
                tr("Cambiar nombre…", "Rename…").into(),
                Box::new(move || {
                    if let (Some(app), Some(target)) = (a.upgrade(), t.upgrade()) {
                        rename(&app, id, &target);
                    }
                }),
            )];
            if app.collection.borrow().scenes.len() > 1 {
                items.push((
                    tr("Eliminar escena", "Delete scene").into(),
                    Box::new(move || {
                        let b = b.clone();
                        glib::idle_add_local_once(move || {
                            if let Some(app) = b.upgrade() {
                                app.restructure(|c| c.remove_scene(id));
                            }
                        });
                    }),
                ));
            }
            popup(&menu(items), &target);
        });
        item.add_controller(click);
        panel.scenes.append(&item);
    }

    clear(&panel.sources);
    let mut rows = Vec::new();
    let text = |id| matches!(collection.source(id).map(|s| &s.kind), Some(Kind::Text { .. }));
    // The front first, as in the picture. Text is always in front.
    let layers = &collection.scene().layers;
    let order = layers.iter().rev().filter(|l| text(l.source));
    for layer in order.chain(layers.iter().rev().filter(|l| !text(l.source))) {
        let Some(source) = collection.source(layer.source) else {
            continue;
        };
        let id = source.id;
        let root = gtk::Box::new(Horizontal, 4);
        root.add_css_class("source");
        let eye = icon_button(
            if layer.visible {
                "view-reveal-symbolic"
            } else {
                "view-conceal-symbolic"
            },
            if layer.visible {
                tr("Ocultar", "Hide")
            } else {
                tr("Mostrar", "Show")
            },
        );
        eye.connect_clicked(app.on(move |app| {
            app.restructure(|c| {
                if let Some(layer) = c.layer_mut(id) {
                    layer.visible = !layer.visible;
                }
            });
        }));
        root.append(&eye);
        let label = gtk::Button::with_label(&source.name);
        label.add_css_class("flat");
        label.set_hexpand(true);
        if let Some(label) = label.child().and_downcast::<gtk::Label>() {
            label.set_xalign(0.);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        }
        label.connect_clicked(app.on(move |app| {
            app.canvas.select(Some(id));
            refresh(app);
        }));
        root.append(&label);
        let warning = icon_button("dialog-warning-symbolic", "");
        warning.add_css_class("warning");
        warning.connect_clicked(app.on(move |app| {
            app.studio(|s| {
                // A portal grant works once. Use the latest one.
                s.update(&app.collection.borrow());
                s.restart(id);
            });
        }));
        root.append(&warning);
        let actions = gtk::Box::new(Horizontal, 0);
        for (icon, label, up) in [
            ("go-up-symbolic", tr("Traer adelante", "Bring forward"), true),
            ("go-down-symbolic", tr("Llevar atrás", "Send backward"), false),
        ] {
            let item = icon_button(icon, label);
            item.connect_clicked(app.on(move |app| app.restructure(|c| c.reorder(id, up))));
            actions.append(&item);
        }
        let delete = icon_button("user-trash-symbolic", tr("Quitar", "Remove"));
        delete.connect_clicked(app.on(move |app| remove(app, id)));
        actions.append(&delete);
        root.append(&actions);
        panel.sources.append(&root);
        rows.push(Row {
            source: id,
            root,
            warning,
            actions,
        });
    }
    if rows.is_empty() {
        panel.sources.append(&muted(tr(
            "Pulsa + para añadir una pantalla, cámara, imagen o texto.",
            "Press + to add a screen, camera, image or text.",
        )));
    }
    drop(collection);
    panel.rows.replace(rows);
    refresh(app);
}

pub fn refresh(app: &Rc<App>) {
    let selected = app.canvas.selected();
    for row in &*app.sources.rows.borrow() {
        row.actions.set_visible(selected == Some(row.source));
        if selected == Some(row.source) {
            row.root.add_css_class("selected");
        } else {
            row.root.remove_css_class("selected");
        }
        let problem = match app.studio(|s| s.phase(row.source)).flatten() {
            Some(Phase::Retrying(error)) => Some(format!(
                "{error}\n{}",
                tr("Se reintenta solo", "Retrying automatically")
            )),
            Some(Phase::Ended(error)) => Some(format!(
                "{error}\n{}",
                tr("Pulsa para volver a abrirla", "Click to open it again")
            )),
            _ => None,
        };
        row.warning.set_visible(problem.is_some());
        if let Some(text) = problem
            && row.warning.tooltip_text().as_deref() != Some(text.as_str())
        {
            row.warning.set_tooltip_text(Some(&text));
        }
    }
}
