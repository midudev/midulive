//! GTK runs on the main thread. All device negotiation, encoding, network and
//! file finalisation stay on the media thread. No timers run in an idle studio.
use crate::{
    graph::Preview,
    i18n::tr,
    session::{self, Report, Status},
    settings::{Encoder, Settings, Source, destination, directory},
};
use anyhow::{Context, Result, ensure};
use gtk::{
    Align,
    Orientation::{Horizontal, Vertical},
    gdk, gio, glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub fn run() -> Result<()> {
    let app = gtk::Application::builder()
        .application_id("dev.midu.Midulive")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
            return;
        }
        studio(app);
    });
    let result = app.run_with_args(&["midulive"]);
    ensure!(result == glib::ExitCode::SUCCESS, "GTK exited with {result:?}");
    Ok(())
}

fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.);
    label.add_css_class("section");
    label
}

fn toggle(text: &str) -> gtk::CheckButton {
    gtk::CheckButton::with_label(text)
}

fn button(text: &str) -> gtk::Button {
    let button = gtk::Button::with_label(text);
    button.add_css_class("control");
    button
}

struct DestinationRow {
    enabled: gtk::CheckButton,
    server: gtk::Entry,
    key: gtk::PasswordEntry,
}

impl DestinationRow {
    fn new(parent: &gtk::Box, label: &str, url: &str) -> Self {
        let enabled = toggle(label);
        let server = gtk::Entry::builder()
            .text(url)
            .placeholder_text("rtmps://…")
            .max_length(2048)
            .build();
        let key = gtk::PasswordEntry::builder()
            .placeholder_text(tr("Clave de emisión", "Stream key"))
            .show_peek_icon(true)
            .build();
        if let Some(text) = key.delegate().and_then(|d| d.downcast::<gtk::Text>().ok()) {
            text.set_max_length(crate::endpoint::MAX_KEY as i32);
        }
        let details = gtk::Box::new(Vertical, 6);
        details.append(&server);
        details.append(&key);
        details.set_sensitive(false);
        parent.append(&enabled);
        parent.append(&details);
        let clear = key.clone();
        server.connect_changed(move |_| clear.set_text(""));
        let clear = key.clone();
        enabled.connect_toggled(move |check| {
            details.set_sensitive(check.is_active());
            if !check.is_active() {
                clear.set_text("");
            }
        });
        Self { enabled, server, key }
    }
}

struct Studio {
    window: glib::WeakRef<gtk::ApplicationWindow>,
    controls: [gtk::Box; 2],
    source: gtk::DropDown,
    overlay: gtk::CheckButton,
    mic: gtk::CheckButton,
    system: gtk::CheckButton,
    quality: gtk::DropDown,
    codec: gtk::DropDown,
    bitrate: gtk::SpinButton,
    destinations: [DestinationRow; 3],
    plain: gtk::CheckButton,
    record: gtk::CheckButton,
    picture: gtk::Picture,
    prompt: gtk::Box,
    status: gtk::Label,
    start: gtk::Button,
    preview: gtk::Button,
    active: RefCell<Option<Arc<AtomicBool>>>,
    closing: Cell<bool>,
}

impl Studio {
    fn settings(&self, preview: bool) -> Result<Settings> {
        let source = match self.source.selected() {
            0 => Source::Portal,
            1 => Source::X11,
            2 => Source::Camera,
            _ => Source::Test,
        };
        let mut settings = Settings {
            source,
            overlay: self.overlay.is_active(),
            mic: !preview && self.mic.is_active(),
            system: !preview && self.system.is_active(),
            height: if self.quality.selected() < 2 { 1080 } else { 720 },
            fps: if self.quality.selected().is_multiple_of(2) {
                60
            } else {
                30
            },
            encoder: match self.codec.selected() {
                1 => Encoder::Cpu,
                2 => Encoder::Va,
                3 => Encoder::Nvidia,
                _ => Encoder::Auto,
            },
            kbps: self.bitrate.value_as_int() as u32,
            ..Default::default()
        };
        if !preview {
            if self.record.is_active() {
                settings.directory = Some(directory(false)?);
            }
            for row in &self.destinations {
                if row.enabled.is_active() {
                    settings.destinations.push(destination(
                        &row.server.text(),
                        &row.key.text(),
                        self.plain.is_active(),
                    )?);
                }
            }
            ensure!(
                settings.recording_or_live(),
                "{}",
                tr(
                    "Activa la grabación o un destino",
                    "Enable recording or a destination"
                )
            );
        }
        settings.validate()?;
        Ok(settings)
    }

    fn set_status(&self, text: &str) {
        self.status.set_text(text);
        self.status.set_tooltip_text(Some(text));
    }

    fn refresh(&self) {
        let busy = self.active.borrow().is_some();
        for panel in &self.controls {
            panel.set_sensitive(!busy);
        }
        self.preview.set_sensitive(!busy);
        let live = self.destinations.iter().any(|d| d.enabled.is_active());
        let record = self.record.is_active();
        self.start.set_sensitive(busy || live || record);
        self.start.set_label(if busy {
            tr("Detener", "Stop")
        } else if live && record {
            tr("Emitir y grabar", "Go live & record")
        } else if live {
            tr("Iniciar emisión", "Go live")
        } else {
            tr("Grabar MP4", "Record MP4")
        });
        if busy {
            self.start.add_css_class("stop");
        } else {
            self.start.remove_css_class("stop");
        }
    }

    fn stop(&self) {
        if let Some(stop) = self.active.borrow().as_ref() {
            stop.store(true, Ordering::Release);
            self.set_status(tr("Finalizando…", "Finishing…"));
            self.start.set_sensitive(false);
        }
    }

    fn request(self: &Rc<Self>, preview: bool) {
        if self.active.borrow().is_some() {
            self.stop();
            return;
        }
        let s = match self.settings(preview) {
            Ok(settings) => settings,
            Err(error) => {
                self.set_status(&error.to_string());
                return;
            }
        };
        if s.destinations.is_empty() {
            self.begin(s);
            return;
        }
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let hosts = s
            .destinations
            .iter()
            .map(|d| {
                let security = if d.server.starts_with("rtmps://") {
                    "RTMPS"
                } else {
                    tr("RTMP sin cifrar", "Unencrypted RTMP")
                };
                format!("{security} · {}", d.name)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let dialog = gtk::MessageDialog::builder()
            .transient_for(&window)
            .modal(true)
            .buttons(gtk::ButtonsType::Cancel)
            .text(tr("¿Empezar el directo?", "Start broadcasting?"))
            .secondary_text(hosts)
            .build();
        dialog.add_button(tr("Emitir", "Go live"), gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let this = self.clone();
        let settings = RefCell::new(Some(s));
        dialog.connect_response(move |dialog, response| {
            let s = settings.take();
            dialog.close();
            if response == gtk::ResponseType::Accept
                && let Some(s) = s
            {
                this.begin(s);
            }
        });
        dialog.present();
    }

    fn begin(self: &Rc<Self>, s: Settings) {
        if self.active.borrow().is_some() {
            return;
        }
        let standalone = !s.recording_or_live();
        let publish = !s.destinations.is_empty();
        let (updates, status) = crossbeam_channel::bounded::<Status>(1);
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("midulive-media".into())
            .spawn(move || {
                let result = session::run(
                    s,
                    flag,
                    |s| {
                        let _ = updates.try_send(s);
                    },
                    Some(sender),
                );
                // The encoder and conversion threads can leave large free
                // regions in glibc arenas. Return them once, off the GTK
                // thread, only after this media session has ended.
                #[cfg(target_env = "gnu")]
                unsafe {
                    unsafe extern "C" {
                        fn malloc_trim(pad: usize) -> std::ffi::c_int;
                    }
                    malloc_trim(0);
                }
                result
            });
        let mut worker = match thread {
            Ok(handle) => Some(handle),
            Err(error) => {
                self.set_status(&error.to_string());
                return;
            }
        };
        if publish {
            for row in &self.destinations {
                row.key.set_text("");
            }
        }
        self.active.replace(Some(stop.clone()));
        self.refresh();
        self.set_status(tr("Preparando la captura…", "Starting capture…"));
        let this = self.clone();
        let mut preview: Option<Preview> = None;
        let mut displayed = None;
        let mut paused = false;
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if worker.as_ref().is_some_and(|thread| thread.is_finished()) {
                let report = worker
                    .take()
                    .unwrap()
                    .join()
                    .map_err(|_| anyhow::anyhow!("Media worker stopped"))
                    .and_then(|r| r);
                this.finish(report);
                return glib::ControlFlow::Break;
            }
            if stop.load(Ordering::Acquire) {
                return glib::ControlFlow::Continue;
            }
            if let Ok(update) = status.try_recv() {
                this.set_status(&update.line());
            }
            if let Ok(view) = receiver.try_recv() {
                preview = Some(view);
            }
            if let Some(preview) = &preview {
                let hidden = !this.picture.is_mapped()
                    || this
                        .window
                        .upgrade()
                        .and_then(|w| w.surface())
                        .and_then(|surface| surface.downcast::<gdk::Toplevel>().ok())
                        .is_some_and(|top| top.state().contains(gdk::ToplevelState::MINIMIZED));
                if hidden != paused {
                    preview.gate.set_property("drop", hidden);
                    paused = hidden;
                }
                if !hidden
                    && let Some(sample) = preview.sink.try_pull_sample(gst::ClockTime::ZERO)
                    && let Some(frame) = PreviewFrame::read(sample)
                    && (!standalone || displayed.as_ref() != Some(&frame))
                {
                    // Skip duplicate uploads for a standalone preview. Avoid
                    // the pixel comparison during recording and streaming.
                    let texture = frame.texture();
                    this.picture.set_paintable(Some(&texture));
                    this.prompt.set_visible(false);
                    displayed = standalone.then_some(frame);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn finish(&self, report: Result<Report>) {
        self.active.take();
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.prompt.set_visible(true);
        self.refresh();
        match report {
            Ok(report) => self.set_status(&report.summary()),
            Err(error) => self.set_status(&format!("{error:#}")),
        }
        if self.closing.get()
            && let Some(window) = self.window.upgrade()
        {
            window.close();
        }
    }
}

// Hold the small GStreamer buffer alive through GBytes. GTK never maps a
// full-resolution capture, and the media worker does not wait for the UI.
#[derive(PartialEq, Eq)]
struct PreviewFrame {
    stride: usize,
    bytes: glib::Bytes,
}

impl PreviewFrame {
    fn read(sample: gst::Sample) -> Option<Self> {
        let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
        if (info.width(), info.height(), info.format()) != (640, 360, gst_video::VideoFormat::Rgba) {
            return None;
        }
        let buffer = sample.buffer_owned()?;
        let (offset, stride) = if let Some(meta) = buffer.meta::<gst_video::VideoMeta>() {
            (*meta.offset().first()?, *meta.stride().first()?)
        } else {
            (info.offset()[0], info.stride()[0])
        };
        let stride: usize = stride.try_into().ok()?;
        if offset != 0 || stride < 640 * 4 || buffer.size() < stride.checked_mul(360)? {
            return None;
        }
        let bytes = glib::Bytes::from_owned(buffer.into_mapped_buffer_readable().ok()?);
        Some(Self { stride, bytes })
    }

    fn texture(&self) -> gdk::MemoryTexture {
        gdk::MemoryTexture::new(640, 360, gdk::MemoryFormat::R8g8b8a8, &self.bytes, self.stride)
    }
}

#[test]
fn unchanged_preview_is_skipped_but_the_last_pixel_still_matters() -> Result<()> {
    gst::init()?;
    let caps = gst_video::VideoInfo::builder(gst_video::VideoFormat::Rgba, 640, 360)
        .build()?
        .to_caps()?;
    let frame = |length, value| {
        let mut pixels = vec![0u8; length];
        pixels[length - 4] = value;
        let buffer = gst::Buffer::from_mut_slice(pixels);
        PreviewFrame::read(gst::Sample::builder().caps(&caps).buffer(&buffer).build())
    };
    const SIZE: usize = 640 * 360 * 4;
    let first = frame(SIZE, 0).unwrap();
    assert!(first == frame(SIZE, 0).unwrap());
    assert!(first != frame(SIZE, 1).unwrap());
    assert!(frame(SIZE - 1, 0).is_none());
    Ok(())
}

fn studio(app: &gtk::Application) -> Rc<Studio> {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Midulive · Linux ALPHA")
        .default_width(1120)
        .default_height(720)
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
    let root = gtk::Box::new(Vertical, 16);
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
    header.append(&brand);
    header.append(&alpha);
    header.append(&spacer);
    header.append(&recordings);
    root.append(&header);

    let body = gtk::Box::new(Horizontal, 20);
    let left = gtk::Box::new(Vertical, 16);
    let right = gtk::Box::new(Vertical, 10);
    right.add_css_class("panel");
    right.set_width_request(286);
    left.set_hexpand(true);
    body.set_vexpand(true);
    body.append(&left);
    body.append(&right);
    root.append(&body);

    let scene = gtk::Overlay::new();
    scene.add_css_class("canvas");
    let picture = gtk::Picture::new();
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk::ContentFit::Contain);
    scene.set_child(Some(&picture));
    let prompt = gtk::Box::new(Vertical, 14);
    prompt.set_halign(Align::Center);
    prompt.set_valign(Align::Center);
    let icon = glib::Bytes::from_static(include_bytes!("../../docs/icon.png"));
    if let Ok(texture) = gdk::Texture::from_bytes(&icon) {
        let image = gtk::Image::from_paintable(Some(&texture));
        image.set_pixel_size(74);
        prompt.append(&image);
    }
    prompt.append(&gtk::Label::new(Some(tr(
        "Elige una fuente y abre la vista previa",
        "Select a source and open video preview",
    ))));
    scene.add_overlay(&prompt);
    let frame = gtk::AspectFrame::new(0.5, 0.5, 16. / 9., false);
    frame.set_child(Some(&scene));
    frame.set_size_request(480, 270);
    frame.set_vexpand(true);
    left.append(&frame);

    let options = gtk::Box::new(Horizontal, 20);
    let sources = gtk::Box::new(Vertical, 9);
    sources.set_hexpand(true);
    let audio = gtk::Box::new(Vertical, 9);
    let output = gtk::Box::new(Vertical, 7);
    output.set_hexpand(true);
    left.append(&options);
    options.append(&sources);
    options.append(&audio);
    options.append(&output);

    sources.append(&heading(tr("FUENTES", "SOURCES")));
    let source = gtk::DropDown::from_strings(&[
        tr("Pantalla o ventana", "Screen or window"),
        tr("Escritorio X11", "X11 desktop"),
        tr("Cámara", "Camera"),
        tr("Señal de prueba", "Test pattern"),
    ]);
    let overlay = toggle(tr("Cámara superpuesta", "Camera overlay"));
    sources.append(&source);
    sources.append(&overlay);
    let check = overlay.clone();
    source.connect_selected_notify(move |s| {
        let supported = s.selected() < 2;
        if !supported {
            check.set_active(false);
        }
        check.set_sensitive(supported);
    });

    audio.append(&heading("AUDIO"));
    let mic = toggle(tr("Micrófono", "Microphone"));
    let system = toggle(tr("Sonido del sistema", "System audio"));
    audio.append(&mic);
    audio.append(&system);
    let sound = gtk::Label::new(Some("AAC  ·  48 kHz"));
    sound.add_css_class("muted");
    sound.set_xalign(0.);
    audio.append(&sound);

    output.append(&heading(tr("SALIDA", "OUTPUT")));
    let quality = gtk::DropDown::from_strings(&[
        "1080p  ·  60 fps",
        "1080p  ·  30 fps",
        "720p  ·  60 fps",
        "720p  ·  30 fps",
    ]);
    let codec = gtk::DropDown::from_strings(&[
        tr("H.264 automático", "H.264 auto"),
        "CPU · x264",
        "VA-API",
        "NVIDIA",
    ]);
    let rate = gtk::Box::new(Horizontal, 8);
    let bitrate = gtk::SpinButton::with_range(500., 30000., 500.);
    bitrate.set_value(6000.);
    bitrate.set_numeric(true);
    bitrate.set_hexpand(true);
    rate.append(&bitrate);
    rate.append(&gtk::Label::new(Some("kbps")));
    output.append(&quality);
    output.append(&codec);
    output.append(&rate);

    right.append(&heading(tr("DESTINOS", "DESTINATIONS")));
    let destinations = [
        DestinationRow::new(&right, "YouTube", "rtmps://a.rtmps.youtube.com/live2"),
        DestinationRow::new(&right, "Twitch", "rtmps://live.twitch.tv/app"),
        DestinationRow::new(&right, tr("Servidor personalizado", "Custom server"), ""),
    ];
    let plain = toggle(tr("Permitir RTMP sin cifrar", "Allow unencrypted RTMP"));
    right.append(&plain);
    let note = gtk::Label::new(Some(tr(
        "Las claves se usan solo en esta sesión.",
        "Keys are used for this session only.",
    )));
    note.set_xalign(0.);
    note.set_wrap(true);
    note.add_css_class("muted");
    right.append(&note);
    let bottom = gtk::Box::new(Vertical, 0);
    bottom.set_vexpand(true);
    right.append(&bottom);
    right.append(&gtk::Separator::new(Horizontal));
    let record = toggle(tr("Guardar grabación MP4", "Save MP4 recording"));
    record.set_active(true);
    right.append(&record);

    let footer = gtk::Box::new(Horizontal, 12);
    let status = gtk::Label::new(None);
    status.set_xalign(0.);
    status.set_hexpand(true);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_width_chars(16);
    let preview = button(tr("Vista previa", "Video preview"));
    let start = button("");
    start.add_css_class("primary");
    start.set_width_request(164);
    footer.append(&status);
    footer.append(&preview);
    footer.append(&start);
    root.append(&footer);

    let state = Rc::new(Studio {
        window: window.downgrade(),
        controls: [options, right],
        source,
        overlay,
        mic,
        system,
        quality,
        codec,
        bitrate,
        destinations,
        plain,
        record,
        picture,
        prompt,
        status,
        preview,
        start,
        active: RefCell::new(None),
        closing: Cell::new(false),
    });
    state.set_status(tr("Listo · Sin capturar", "Ready · Capture off"));
    state.refresh();
    for check in state
        .destinations
        .iter()
        .map(|d| &d.enabled)
        .chain([&state.record])
    {
        let weak = Rc::downgrade(&state);
        check.connect_toggled(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh();
            }
        });
    }
    for (button, preview) in [(&state.start, false), (&state.preview, true)] {
        let weak = Rc::downgrade(&state);
        button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.request(preview);
            }
        });
    }
    let weak = Rc::downgrade(&state);
    recordings.connect_clicked(move |_| {
        if let Some(this) = weak.upgrade()
            && let Err(error) = open_recordings()
        {
            this.set_status(&error.to_string());
        }
    });
    let owner = state.clone();
    window.connect_close_request(move |_| {
        if state.active.borrow().is_some() {
            state.closing.set(true);
            state.stop();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.present();
    owner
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

#[test]
#[ignore = "Use an isolated Xvfb display"]
fn gtk_preview_stop_and_close_recording() -> Result<()> {
    use std::time::Instant;
    crate::init()?;
    gtk::init()?;
    let app = gtk::Application::builder()
        .application_id("dev.midu.Midulive.Test")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(gio::Cancellable::NONE)?;
    let view = studio(&app);
    let advance_until = |ready: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(8), "{}", view.status.text());
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let dest = &view.destinations[0];
    dest.enabled.set_active(true);
    dest.key.set_text("local-test");
    dest.server.set_text("rtmps://example.com/live");
    assert!(dest.key.text().is_empty());
    dest.enabled.set_active(false);

    view.source.set_selected(3);
    view.preview.emit_clicked();
    advance_until(&|| view.picture.paintable().is_some());
    assert!(!view.controls[0].is_sensitive());
    assert_eq!(view.picture.paintable().unwrap().intrinsic_width(), 640);
    view.start.emit_clicked();
    advance_until(&|| view.active.borrow().is_none());
    assert!(view.controls[0].is_sensitive() && view.picture.paintable().is_none());

    let dir = tempfile::tempdir()?;
    let mut settings = view.settings(false)?;
    settings.directory = Some(dir.path().to_str().unwrap().to_owned());
    settings.encoder = Encoder::Cpu;
    view.begin(settings);
    advance_until(&|| view.status.text().contains("x264enc"));
    let window = view.window.upgrade().unwrap();
    window.close();
    advance_until(&|| view.active.borrow().is_none());
    assert!(view.status.text().ends_with(".mp4"), "{}", view.status.text());
    assert!(!window.is_visible());
    let file = std::fs::read_dir(dir.path())?.next().unwrap()?.path();
    let data = std::fs::read(file)?;
    assert!(data.windows(4).any(|s| s == b"moov"));
    Ok(())
}
