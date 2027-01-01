//! Microphone and system audio: device, level, volume and mute.
use super::{App, heading, icon_button};
use crate::{
    devices::{self, Device},
    feed::Phase,
    i18n::tr,
    scene::{Collection, Input},
};
use gtk::{
    Orientation::{Horizontal, Vertical},
    glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

struct Strip {
    mic: bool,
    enabled: gtk::CheckButton,
    device: gtk::DropDown,
    devices: RefCell<Vec<Device>>,
    /// Waiting for the audio server.
    listing: Cell<bool>,
    mute: gtk::Button,
    volume: gtk::Scale,
    level: gtk::LevelBar,
    warning: gtk::Label,
    body: gtk::Box,
    peak: Cell<f64>,
}

pub struct Mixer {
    pub root: gtk::Box,
    strips: [Strip; 2],
    voice: gtk::CheckButton,
    /// Set while the widgets follow the settings instead of the person.
    filling: Cell<bool>,
}

/// −60 to 0 dB on a linear bar.
fn bar(peak: f32) -> f64 {
    (f64::from(peak.max(1e-6).log10() * 20. + 60.) / 60.).clamp(0., 1.)
}

impl Strip {
    fn new(mic: bool, parent: &gtk::Box) -> Self {
        let top = gtk::Box::new(Horizontal, 6);
        let enabled = gtk::CheckButton::with_label(if mic {
            tr("Micrófono", "Microphone")
        } else {
            tr("Sonido del sistema", "System audio")
        });
        enabled.set_hexpand(true);
        let mute = icon_button("audio-volume-high-symbolic", tr("Silenciar", "Mute"));
        top.append(&enabled);
        top.append(&mute);
        parent.append(&top);
        let body = gtk::Box::new(Vertical, 4);
        let device = gtk::DropDown::from_strings(&[tr("Predeterminado", "Default")]);
        let volume = gtk::Scale::with_range(Horizontal, 0., 1.5, 0.01);
        volume.set_draw_value(false);
        volume.add_mark(1., gtk::PositionType::Bottom, None);
        volume.set_tooltip_text(Some(tr("Volumen", "Volume")));
        let level = gtk::LevelBar::new();
        level.add_offset_value(gtk::LEVEL_BAR_OFFSET_LOW, 0.7);
        level.add_offset_value(gtk::LEVEL_BAR_OFFSET_HIGH, 0.9);
        level.add_offset_value(gtk::LEVEL_BAR_OFFSET_FULL, 1.);
        let warning = super::muted("");
        warning.add_css_class("warning");
        for widget in [
            level.upcast_ref::<gtk::Widget>(),
            volume.upcast_ref(),
            device.upcast_ref(),
            warning.upcast_ref(),
        ] {
            body.append(widget);
        }
        parent.append(&body);
        Self {
            mic,
            enabled,
            device,
            devices: RefCell::default(),
            listing: Cell::new(false),
            mute,
            volume,
            level,
            warning,
            body,
            peak: Cell::new(0.),
        }
    }

    fn input<'a>(&self, c: &'a mut Collection) -> &'a mut Input {
        if self.mic { &mut c.mic } else { &mut c.system }
    }

    fn fill(&self, mut devices: Vec<Device>, selected: Option<&str>) {
        // Keep a device that is unplugged now, so it is used when it returns.
        if let Some(id) = selected
            && !devices.iter().any(|d| d.id == id)
        {
            devices.push(Device {
                id: id.to_owned(),
                name: format!("{id} ({})", tr("desconectado", "disconnected")),
            });
        }
        let mut names = vec![tr("Predeterminado", "Default")];
        names.extend(devices.iter().map(|d| d.name.as_str()));
        self.device.set_model(Some(&gtk::StringList::new(&names)));
        let index = selected
            .and_then(|id| devices.iter().position(|d| d.id == id))
            .map_or(0, |i| i as u32 + 1);
        self.device.set_selected(index);
        self.devices.replace(devices);
    }
}

impl Mixer {
    pub fn new() -> Self {
        let root = gtk::Box::new(Vertical, 6);
        root.set_width_request(290);
        root.set_hexpand(false);
        root.append(&heading("AUDIO"));
        let list = gtk::Box::new(Vertical, 6);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&list));
        root.append(&scroll);
        let strips = [Strip::new(true, &list), Strip::new(false, &list)];
        let voice = gtk::CheckButton::with_label(tr("Realzar la voz", "Enhance voice"));
        voice.set_tooltip_text(Some(tr(
            "Quita golpes de aire y suaviza los gritos",
            "Removes air bursts and softens shouts",
        )));
        strips[0].body.append(&voice);
        Self {
            root,
            strips,
            voice,
            filling: Cell::new(false),
        }
    }
}

/// The audio server may be busy, or may have to start first.
fn list(app: &Rc<App>, index: usize) {
    let strip = &app.mixer.strips[index];
    if strip.listing.replace(true) {
        return;
    }
    let mic = strip.mic;
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(if mic {
            devices::microphones()
        } else {
            devices::speakers()
        });
    });
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        let devices = receiver.recv().await.unwrap_or_default();
        let Some(app) = weak.upgrade() else { return };
        let strip = &app.mixer.strips[index];
        strip.listing.set(false);
        let selected = strip.input(&mut app.collection.borrow_mut()).device.clone();
        app.mixer.filling.set(true);
        strip.fill(devices, selected.as_deref());
        app.mixer.filling.set(false);
    });
}

pub fn connect(app: &Rc<App>) {
    for index in 0..2 {
        let strip = &app.mixer.strips[index];
        strip.enabled.connect_toggled(app.on(move |app| {
            if !app.mixer.filling.get() {
                let strip = &app.mixer.strips[index];
                let on = strip.enabled.is_active();
                app.restructure(|c| strip.input(c).enabled = on);
            }
        }));
        strip.mute.connect_clicked(app.on(move |app| {
            let strip = &app.mixer.strips[index];
            app.restructure(|c| {
                let input = strip.input(c);
                input.muted = !input.muted;
            });
        }));
        strip.volume.connect_value_changed(app.on(move |app| {
            if !app.mixer.filling.get() {
                let strip = &app.mixer.strips[index];
                let volume = strip.volume.value();
                app.change(|c| strip.input(c).volume = volume);
            }
        }));
        let weak = Rc::downgrade(app);
        strip.device.connect_selected_notify(move |_| {
            let Some(app) = weak.upgrade() else { return };
            if app.mixer.filling.get() {
                return;
            }
            let strip = &app.mixer.strips[index];
            let device = (strip.device.selected() as usize)
                .checked_sub(1)
                .and_then(|i| strip.devices.borrow().get(i).map(|d| d.id.clone()));
            app.change(|c| strip.input(c).device = device);
        });
    }
    app.mixer.voice.connect_toggled(app.on(|app| {
        if !app.mixer.filling.get() {
            let on = app.mixer.voice.is_active();
            app.change(|c| c.mic.voice = on);
        }
    }));
}

pub fn rebuild(app: &Rc<App>) {
    let mixer = &app.mixer;
    mixer.filling.set(true);
    let collection = app.collection.borrow();
    let inputs = [&collection.mic, &collection.system];
    for (index, (strip, input)) in mixer.strips.iter().zip(inputs).enumerate() {
        // Asking for devices wakes the audio server. Only when they are needed.
        if input.enabled && !strip.body.is_visible() || input.enabled && strip.devices.borrow().is_empty() {
            list(app, index);
        }
        strip.enabled.set_active(input.enabled);
        strip.body.set_visible(input.enabled);
        strip.mute.set_visible(input.enabled);
        strip.mute.set_icon_name(if input.muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        });
        if input.muted {
            strip.mute.add_css_class("warning");
        } else {
            strip.mute.remove_css_class("warning");
        }
        strip.volume.set_value(input.volume);
    }
    mixer.voice.set_active(collection.mic.voice);
    mixer.filling.set(false);
}

pub fn refresh(app: &Rc<App>) {
    let collection = app.collection.borrow();
    for (strip, input) in app.mixer.strips.iter().zip([&collection.mic, &collection.system]) {
        if !input.enabled {
            continue;
        }
        let peak = app.studio(|s| s.peak(strip.mic)).unwrap_or(0.);
        let now = bar(peak * input.gain() as f32);
        // Rise at once and fall slowly, so short peaks can be seen.
        let level = now.max(strip.peak.get() - 0.05);
        if (level - strip.peak.get()).abs() > 0.002 {
            strip.level.set_value(level);
        }
        strip.peak.set(level);
        let problem = match app.studio(|s| s.sound_phase(strip.mic)).flatten() {
            Some(Phase::Retrying(error) | Phase::Ended(error)) => error,
            _ => String::new(),
        };
        strip.warning.set_visible(!problem.is_empty());
        if strip.warning.text() != problem {
            strip.warning.set_text(&problem);
        }
    }
}

#[test]
fn the_meter_covers_sixty_decibels() {
    assert_eq!(bar(0.), 0.);
    assert_eq!(bar(1.), 1.);
    assert!((bar(0.1) - 2. / 3.).abs() < 1e-5);
}
