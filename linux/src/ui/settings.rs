//! Picture quality. The size of a running broadcast cannot change.
use super::{App, heading, muted};
use crate::{i18n::tr, program::Snapshot, settings::Encoder};
use gtk::{
    Orientation::{Horizontal, Vertical},
    prelude::*,
};
use std::{cell::Cell, rc::Rc};

const QUALITIES: [(u32, u32); 4] = [(1080, 60), (1080, 30), (720, 60), (720, 30)];
const ENCODERS: [Encoder; 4] = [Encoder::Auto, Encoder::Nvidia, Encoder::Va, Encoder::Cpu];

pub struct Panel {
    pub button: gtk::MenuButton,
    content: gtk::Box,
    quality: gtk::DropDown,
    shape: gtk::DropDown,
    encoder: gtk::DropDown,
    bitrate: gtk::SpinButton,
    adaptive: gtk::CheckButton,
    limited: gtk::Label,
    filling: Cell<bool>,
}

impl Panel {
    pub fn new() -> Self {
        let button = gtk::MenuButton::new();
        button.add_css_class("control");
        let content = gtk::Box::new(Vertical, 10);
        content.set_width_request(260);
        content.append(&heading(tr("VÍDEO", "VIDEO")));
        let names = QUALITIES.map(|(height, fps)| format!("{height}p · {fps} fps"));
        let quality = gtk::DropDown::from_strings(&names.each_ref().map(String::as_str));
        let shape = gtk::DropDown::from_strings(&[
            tr("Horizontal 16:9", "Landscape 16:9"),
            tr("Vertical 9:16", "Vertical 9:16"),
        ]);
        let encoder = gtk::DropDown::from_strings(&[
            tr("H.264 automático", "H.264 auto"),
            "NVIDIA · NVENC",
            "AMD / Intel · VA-API",
            "CPU",
        ]);
        let bitrate = gtk::SpinButton::with_range(500., 30_000., 500.);
        bitrate.set_numeric(true);
        bitrate.set_hexpand(true);
        let rate = gtk::Box::new(Horizontal, 8);
        rate.append(&bitrate);
        rate.append(&gtk::Label::new(Some("kbps")));
        let adaptive = gtk::CheckButton::with_label(tr(
            "Bajar el bitrate si la red se satura",
            "Lower the bitrate on a congested network",
        ));
        let limited = muted("");
        for widget in [
            quality.upcast_ref::<gtk::Widget>(),
            shape.upcast_ref(),
            encoder.upcast_ref(),
            rate.upcast_ref(),
            adaptive.upcast_ref(),
            limited.upcast_ref(),
        ] {
            content.append(widget);
        }
        let popover = gtk::Popover::new();
        popover.set_child(Some(&content));
        button.set_popover(Some(&popover));
        Self {
            button,
            content,
            quality,
            shape,
            encoder,
            bitrate,
            adaptive,
            limited,
            filling: Cell::new(false),
        }
    }
}

fn apply(app: &Rc<App>) {
    let panel = &app.settings;
    if panel.filling.get() {
        return;
    }
    let (height, fps) = QUALITIES[(panel.quality.selected() as usize).min(3)];
    let mut video = app.video();
    video.height = height;
    video.fps = fps;
    video.vertical = panel.shape.selected() == 1;
    video.encoder = ENCODERS[(panel.encoder.selected() as usize).min(3)];
    video.kbps = panel.bitrate.value_as_int() as u32;
    video.adaptive = panel.adaptive.is_active();
    if video != app.video() {
        app.restructure(|c| c.video = video);
    }
}

pub fn connect(app: &Rc<App>) {
    let panel = &app.settings;
    for list in [&panel.quality, &panel.shape, &panel.encoder] {
        let weak = Rc::downgrade(app);
        list.connect_selected_notify(move |_| {
            if let Some(app) = weak.upgrade() {
                apply(&app);
            }
        });
    }
    panel.bitrate.connect_value_changed(app.on(apply));
    panel.adaptive.connect_toggled(app.on(apply));
}

pub fn rebuild(app: &Rc<App>) {
    let panel = &app.settings;
    let (video, effective) = {
        let c = app.collection.borrow();
        (c.video.clone(), c.effective_video())
    };
    panel.filling.set(true);
    let quality = QUALITIES.iter().position(|q| *q == (video.height, video.fps));
    panel.quality.set_selected(quality.unwrap_or(0) as u32);
    panel.shape.set_selected(u32::from(video.vertical));
    let encoder = ENCODERS.iter().position(|e| *e == video.encoder);
    panel.encoder.set_selected(encoder.unwrap_or(0) as u32);
    panel.bitrate.set_value(f64::from(video.kbps));
    panel.adaptive.set_active(video.adaptive);
    panel.filling.set(false);
    let (w, h) = video.size();
    panel.button.set_label(&format!("{w}×{h} · {} fps", video.fps));
    panel.limited.set_visible(effective.kbps < video.kbps);
    panel.limited.set_text(&format!(
        "{} {} kbps",
        tr(
            "Tus destinos admiten como máximo",
            "Your destinations accept at most"
        ),
        effective.kbps
    ));
}

pub fn refresh(app: &Rc<App>, snapshot: &Snapshot) {
    app.settings.content.set_sensitive(!snapshot.active());
}
