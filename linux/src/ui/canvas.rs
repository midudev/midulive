//! The preview, where layers are also placed: drag to move, pull a corner to
//! resize, right click for everything else.
use super::{App, button, menu};
use crate::{
    i18n::tr,
    scene::{Collection, Corner, Kind, Rect},
};
use gtk::{Align, Orientation::Vertical, gdk, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// Size of a corner handle, in pixels of the window.
const HANDLE: f64 = 12.;
const NUDGE: f64 = 0.005;

#[derive(Clone, Copy)]
enum Grip {
    Move,
    Resize(Corner),
}

#[derive(Clone, Copy)]
struct Drag {
    source: u64,
    rect: Rect,
    grip: Grip,
    from: (f64, f64),
}

pub struct Canvas {
    pub frame: gtk::AspectFrame,
    picture: gtk::Picture,
    pub selection: gtk::DrawingArea,
    prompt: gtk::Box,
    add: gtk::Button,
    selected: Cell<Option<u64>>,
    drag: Cell<Option<Drag>>,
    /// Which canvas the preview is reading.
    reading: Cell<Option<u64>>,
    gate: RefCell<Option<gst::Element>>,
    shown: RefCell<Option<Frame>>,
}

/// Keeps the small preview buffer alive inside GTK without copying it.
#[derive(PartialEq, Eq)]
pub struct Frame {
    width: i32,
    height: i32,
    stride: usize,
    bytes: glib::Bytes,
}

impl Frame {
    pub fn read(sample: &gst::Sample) -> Option<Self> {
        let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
        if info.format() != gst_video::VideoFormat::Rgba {
            return None;
        }
        let (width, height) = (info.width() as usize, info.height() as usize);
        let buffer = sample.buffer_owned()?;
        let (offset, stride) = if let Some(meta) = buffer.meta::<gst_video::VideoMeta>() {
            (*meta.offset().first()?, *meta.stride().first()?)
        } else {
            (info.offset()[0], info.stride()[0])
        };
        let stride = usize::try_from(stride).ok()?;
        if offset != 0 || stride < width * 4 || buffer.size() < stride.checked_mul(height)? {
            return None;
        }
        Some(Self {
            width: width as i32,
            height: height as i32,
            stride,
            bytes: glib::Bytes::from_owned(buffer.into_mapped_buffer_readable().ok()?),
        })
    }

    fn texture(&self) -> gdk::MemoryTexture {
        gdk::MemoryTexture::new(
            self.width,
            self.height,
            gdk::MemoryFormat::R8g8b8a8,
            &self.bytes,
            self.stride,
        )
    }
}

impl Canvas {
    pub fn new() -> Self {
        let scene = gtk::Overlay::new();
        scene.add_css_class("canvas");
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk::ContentFit::Fill);
        scene.set_child(Some(&picture));
        let selection = gtk::DrawingArea::new();
        selection.set_focusable(true);
        scene.add_overlay(&selection);
        let prompt = gtk::Box::new(Vertical, 14);
        prompt.set_halign(Align::Center);
        prompt.set_valign(Align::Center);
        let icon = glib::Bytes::from_static(include_bytes!("../../../docs/icon.png"));
        if let Ok(texture) = gdk::Texture::from_bytes(&icon) {
            let image = gtk::Image::from_paintable(Some(&texture));
            image.set_pixel_size(74);
            prompt.append(&image);
        }
        prompt.append(&gtk::Label::new(Some(tr(
            "Comparte tu pantalla para empezar. Puedes añadir una cámara encima.",
            "Share your screen to start. You can add a camera on top.",
        ))));
        let add = button(tr("Compartir pantalla", "Share screen"));
        add.add_css_class("primary");
        add.set_halign(Align::Center);
        prompt.append(&add);
        scene.add_overlay(&prompt);
        let frame = gtk::AspectFrame::new(0.5, 0.5, 16. / 9., false);
        frame.set_child(Some(&scene));
        frame.set_size_request(480, 270);
        frame.set_vexpand(true);
        Self {
            frame,
            picture,
            selection,
            prompt,
            add,
            selected: Cell::new(None),
            drag: Cell::new(None),
            reading: Cell::new(None),
            gate: RefCell::default(),
            shown: RefCell::default(),
        }
    }

    pub fn select(&self, source: Option<u64>) {
        self.selected.set(source);
        self.selection.queue_draw();
    }

    pub fn selected(&self) -> Option<u64> {
        self.selected.get()
    }

    fn fraction(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x / f64::from(self.selection.width().max(1)),
            y / f64::from(self.selection.height().max(1)),
        )
    }

    #[cfg(test)]
    pub fn has_picture(&self) -> bool {
        self.picture.paintable().is_some()
    }
}

/// The box a layer really covers, without its empty margins.
fn shown(app: &App, collection: &Collection, source: u64) -> Option<Rect> {
    let layer = collection
        .scene()
        .layers
        .iter()
        .find(|l| l.source == source && l.visible)?;
    let (w, h) = app.studio(|s| s.size(source)).flatten().unwrap_or((16, 9));
    Some(
        layer
            .rect
            .fitted(f64::from(w) / f64::from(h), collection.video.aspect()),
    )
}

/// The frontmost layer at a point. Text is always drawn over the rest.
fn hit(app: &App, x: f64, y: f64) -> Option<u64> {
    let collection = app.collection.borrow();
    let text = |id| matches!(collection.source(id).map(|s| &s.kind), Some(Kind::Text { .. }));
    let at = |wanted: bool| {
        collection
            .scene()
            .layers
            .iter()
            .rev()
            .map(|l| l.source)
            .filter(|id| text(*id) == wanted)
            .find(|id| shown(app, &collection, *id).is_some_and(|r| r.contains(x, y)))
    };
    at(true).or_else(|| at(false))
}

fn corner(app: &App, source: u64, x: f64, y: f64) -> Option<Corner> {
    let rect = shown(app, &app.collection.borrow(), source)?;
    let (w, h) = (
        f64::from(app.canvas.selection.width()),
        f64::from(app.canvas.selection.height()),
    );
    Corner::ALL.into_iter().find(|corner| {
        let (cx, cy) = corner.of(rect);
        (cx * w - x).abs() <= HANDLE && (cy * h - y).abs() <= HANDLE
    })
}

fn place(app: &App, source: u64, rect: Rect) {
    app.change(|c| {
        if let Some(layer) = c.layer_mut(source) {
            layer.rect = rect.bounded();
        }
    });
}

pub fn connect(app: &Rc<App>) {
    let area = &app.canvas.selection;
    app.canvas.add.connect_clicked(app.on(|app| {
        super::sources::add(app, tr("Pantalla", "Screen"), Kind::Screen);
    }));

    let weak = Rc::downgrade(app);
    area.set_draw_func(move |_, ctx, width, height| {
        let Some(app) = weak.upgrade() else { return };
        let Some(source) = app.canvas.selected.get() else {
            return;
        };
        let Some(r) = shown(&app, &app.collection.borrow(), source) else {
            return;
        };
        let (w, h) = (f64::from(width), f64::from(height));
        ctx.set_source_rgb(0.57, 0.48, 1.);
        ctx.set_line_width(2.);
        ctx.rectangle(r.x * w, r.y * h, r.w * w, r.h * h);
        let _ = ctx.stroke();
        for corner in Corner::ALL {
            let (x, y) = corner.of(r);
            ctx.rectangle(x * w - HANDLE / 2., y * h - HANDLE / 2., HANDLE, HANDLE);
            ctx.set_source_rgb(1., 1., 1.);
            let _ = ctx.fill_preserve();
            ctx.set_source_rgb(0.41, 0.32, 0.86);
            let _ = ctx.stroke();
        }
    });

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let weak = Rc::downgrade(app);
    drag.connect_drag_begin(move |_, px, py| {
        let Some(app) = weak.upgrade() else { return };
        app.canvas.selection.grab_focus();
        let from = app.canvas.fraction(px, py);
        let resize = app
            .canvas
            .selected
            .get()
            .and_then(|id| Some((id, corner(&app, id, px, py)?)));
        let (source, grip) = match resize {
            Some((id, corner)) => (Some(id), Grip::Resize(corner)),
            None => (hit(&app, from.0, from.1), Grip::Move),
        };
        app.canvas.select(source);
        super::sources::refresh(&app);
        let rect = source.and_then(|id| shown(&app, &app.collection.borrow(), id));
        app.canvas.drag.set(source.zip(rect).map(|(source, rect)| Drag {
            source,
            rect,
            grip,
            from,
        }));
    });
    let weak = Rc::downgrade(app);
    drag.connect_drag_update(move |_, dx, dy| {
        let Some(app) = weak.upgrade() else { return };
        let Some(drag) = app.canvas.drag.get() else {
            return;
        };
        // A click alone must not replace the box by its visible part.
        if dx.abs() + dy.abs() < 3. {
            return;
        }
        let (fx, fy) = app.canvas.fraction(dx, dy);
        let rect = match drag.grip {
            Grip::Move => drag.rect.moved(fx, fy),
            Grip::Resize(corner) => drag.rect.resized(corner, drag.from.0 + fx, drag.from.1 + fy),
        };
        place(&app, drag.source, rect);
    });
    let weak = Rc::downgrade(app);
    drag.connect_drag_end(move |_, _, _| {
        if let Some(app) = weak.upgrade() {
            app.canvas.drag.set(None);
        }
    });
    area.add_controller(drag);

    let click = gtk::GestureClick::new();
    click.set_button(0);
    let weak = Rc::downgrade(app);
    click.connect_pressed(move |gesture, count, px, py| {
        let Some(app) = weak.upgrade() else { return };
        let (x, y) = app.canvas.fraction(px, py);
        let Some(source) = hit(&app, x, y) else { return };
        if gesture.current_button() == gdk::BUTTON_SECONDARY {
            app.canvas.select(Some(source));
            super::sources::refresh(&app);
            let popover = actions(&app, source);
            popover.set_parent(&app.canvas.selection);
            popover.set_has_arrow(false);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(px as i32, py as i32, 1, 1)));
            popover.connect_closed(|popover| {
                // Let the chosen action run before the menu goes away.
                let popover = popover.clone();
                glib::idle_add_local_once(move || popover.unparent());
            });
            popover.popup();
        } else if count == 2 {
            // Choosing another screen stops the current one. Only from the menu.
            let screen = app
                .collection
                .borrow()
                .source(source)
                .is_some_and(|s| s.kind == Kind::Screen);
            if !screen {
                super::sources::edit(&app, source);
            }
        }
    });
    area.add_controller(click);

    let keys = gtk::EventControllerKey::new();
    let weak = Rc::downgrade(app);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(app) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let Some(source) = app.canvas.selected.get() else {
            return glib::Propagation::Proceed;
        };
        let step = if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            NUDGE * 8.
        } else {
            NUDGE
        };
        let (dx, dy) = match key {
            gdk::Key::Left => (-step, 0.),
            gdk::Key::Right => (step, 0.),
            gdk::Key::Up => (0., -step),
            gdk::Key::Down => (0., step),
            gdk::Key::Delete => {
                super::sources::remove(&app, source);
                return glib::Propagation::Stop;
            }
            gdk::Key::Escape => {
                app.canvas.select(None);
                super::sources::refresh(&app);
                return glib::Propagation::Stop;
            }
            _ => return glib::Propagation::Proceed,
        };
        let rect = shown(&app, &app.collection.borrow(), source);
        if let Some(r) = rect {
            // Exact steps. Snapping would hold the layer at an edge.
            let rect = Rect {
                x: r.x + dx,
                y: r.y + dy,
                ..r
            };
            if rect.is_valid() {
                place(&app, source, rect);
            }
        }
        glib::Propagation::Stop
    });
    area.add_controller(keys);
}

fn actions(app: &Rc<App>, source: u64) -> gtk::Popover {
    let action = |run: fn(&Rc<App>, u64)| -> Box<dyn Fn()> {
        let weak = Rc::downgrade(app);
        Box::new(move || {
            if let Some(app) = weak.upgrade() {
                run(&app, source);
            }
        })
    };
    let mut items: Vec<(String, Box<dyn Fn()>)> = vec![
        (
            tr("Ajustar al lienzo", "Fit to canvas").into(),
            action(|app, id| place(app, id, Rect::FULL)),
        ),
        (
            tr("Llenar el lienzo", "Fill canvas").into(),
            action(|app, id| {
                let rect = shown(app, &app.collection.borrow(), id);
                if let Some(r) = rect {
                    let scale = (1. / r.w).max(1. / r.h);
                    let (w, h) = (r.w * scale, r.h * scale);
                    place(
                        app,
                        id,
                        Rect {
                            x: (1. - w) / 2.,
                            y: (1. - h) / 2.,
                            w,
                            h,
                        },
                    );
                }
            }),
        ),
        (
            tr("Centrar", "Center").into(),
            action(|app, id| {
                let rect = shown(app, &app.collection.borrow(), id);
                if let Some(r) = rect {
                    place(
                        app,
                        id,
                        Rect {
                            x: (1. - r.w) / 2.,
                            y: (1. - r.h) / 2.,
                            ..r
                        },
                    );
                }
            }),
        ),
        (
            tr("Traer adelante", "Bring forward").into(),
            action(|app, id| app.restructure(|c| c.reorder(id, true))),
        ),
        (
            tr("Llevar atrás", "Send backward").into(),
            action(|app, id| app.restructure(|c| c.reorder(id, false))),
        ),
    ];
    let kind = app.collection.borrow().source(source).map(|s| s.kind.clone());
    match kind {
        Some(Kind::Text { .. } | Kind::Image { .. }) => {
            items.push((tr("Editar…", "Edit…").into(), action(super::sources::edit)));
        }
        Some(Kind::Screen) => items.push((
            tr("Elegir otra pantalla…", "Choose another screen…").into(),
            action(super::sources::edit),
        )),
        _ => {}
    }
    items.push((
        tr("Ocultar", "Hide").into(),
        action(|app, id| {
            app.restructure(|c| {
                if let Some(layer) = c.layer_mut(id) {
                    layer.visible = false;
                }
            });
        }),
    ));
    items.push((tr("Quitar", "Remove").into(), action(super::sources::remove)));
    menu(items)
}

pub fn rebuild(app: &Rc<App>) {
    let (empty, aspect) = {
        let collection = app.collection.borrow();
        (collection.sources.is_empty(), collection.video.aspect())
    };
    app.canvas.prompt.set_visible(empty);
    app.canvas.frame.set_ratio(aspect as f32);
    let selected = app.canvas.selected.get();
    let exists = selected.is_some_and(|id| {
        app.collection
            .borrow()
            .scene()
            .layers
            .iter()
            .any(|l| l.source == id)
    });
    if selected.is_some() && !exists {
        app.canvas.select(None);
    }
}

/// Follow the current canvas, and stop converting frames nobody sees.
pub fn refresh(app: &Rc<App>) {
    let view = &app.canvas;
    let current = app.studio(|s| s.canvas()).flatten();
    if current != view.reading.get() {
        view.reading.set(None);
        view.gate.take();
        view.shown.take();
        if current.is_none() {
            view.picture.set_paintable(gdk::Paintable::NONE);
        }
        if let Some((canvas, preview)) = app.studio(|s| s.preview()).flatten() {
            let (sender, receiver) = async_channel::bounded::<gst::Sample>(1);
            preview.sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        // A busy interface skips frames. The canvas never waits.
                        let _ = sender.try_send(sample);
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            let weak = Rc::downgrade(app);
            glib::spawn_future_local(async move {
                while let Ok(sample) = receiver.recv().await {
                    let Some(app) = weak.upgrade() else { return };
                    show(&app, canvas, &sample);
                }
            });
            view.reading.set(Some(canvas));
            view.gate.replace(Some(preview.gate));
        }
    }
    if let Some(gate) = &*view.gate.borrow() {
        let minimized = app
            .window
            .surface()
            .and_then(|surface| surface.downcast::<gdk::Toplevel>().ok())
            .is_some_and(|top| top.state().contains(gdk::ToplevelState::MINIMIZED));
        let hidden = minimized || !view.picture.is_mapped();
        if gate.property::<bool>("drop") != hidden {
            gate.set_property("drop", hidden);
        }
    }
}

fn show(app: &App, canvas: u64, sample: &gst::Sample) {
    if app.canvas.reading.get() != Some(canvas) {
        return;
    }
    let Some(frame) = Frame::read(sample) else { return };
    // A still scene uploads nothing to the GPU.
    if app.canvas.shown.borrow().as_ref() == Some(&frame) {
        return;
    }
    app.canvas.picture.set_paintable(Some(&frame.texture()));
    app.canvas.shown.replace(Some(frame));
}
