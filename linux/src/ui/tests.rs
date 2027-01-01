//! Real widgets on an isolated display, with synthetic sources.
use super::*;
use crate::{
    scene::Kind,
    settings::Encoder,
    twitch::chat::ChatEvent,
    updates::{Phase, Release},
};

fn advance(app: &App, what: &str, ready: &dyn Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "Timed out waiting for {what}. {}",
            app.status.text()
        );
        glib::MainContext::default().iteration(false);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "Use an isolated Xvfb display"]
fn gtk_preview_stop_and_close_recording() -> Result<()> {
    crate::init()?;
    gtk::init()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("config/studio.json");
    let application = gtk::Application::builder()
        .application_id("dev.midu.Midulive.Test")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(gio::Cancellable::NONE)?;
    let open = Holder::default();
    activate(&application, &open, Some(path.clone()))?;
    // As in the real program, nothing else keeps the studio alive.
    let app = Rc::downgrade(open.borrow().as_ref().unwrap());
    let app = app.upgrade().context("The studio closed itself")?;
    assert!(app.studio(Studio::canvas).flatten().is_none() && !app.record.is_sensitive());

    // A key never follows its destination to another server, nor to the disk.
    app.destinations
        .fill(0, "rtmps://one.example.com/live", "private-key");
    assert_eq!(app.destinations.key(0), "private-key");
    app.destinations.fill(0, "rtmps://two.example.com/live", "");
    assert!(app.destinations.key(0).is_empty());
    app.destinations
        .fill(0, "rtmps://two.example.com/live", "private-key");

    app.restructure(|c| {
        c.video.height = 720;
        c.video.fps = 30;
        c.video.encoder = Encoder::Cpu;
    });
    sources::add(&app, "Test", Kind::Test);
    let text = Kind::Text {
        text: "Midulive".into(),
        color: 0xff_ffff,
        backdrop: true,
    };
    sources::add(&app, "Title", text);
    advance(&app, "the preview", &|| app.canvas.has_picture());
    assert_eq!(app.collection.borrow().scene().layers.len(), 2);
    assert!(app.record.is_sensitive());

    // Moderation reaches messages that are already on screen.
    for (id, login, text) in [("1", "ana", "hola"), ("2", "troll", "spam"), ("3", "ana", "<b>")] {
        app.chat.apply(ChatEvent::Message(chat::message(id, login, text)));
    }
    assert_eq!(app.chat.texts(), ["ana  hola", "troll  spam", "ana  <b>"]);
    app.chat.apply(ChatEvent::Clear(Some("troll".into())));
    app.chat.apply(ChatEvent::Delete("3".into()));
    assert_eq!(app.chat.texts(), ["ana  hola"]);

    // A new version waits until nothing is being recorded.
    let offer = |phase| {
        let mut updater = app.update.updater.borrow_mut();
        updater.release = Some(Release::sample("9.0.0"));
        updater.phase = phase;
        drop(updater);
        update::changed(&app);
    };
    assert!(!app.update.button.is_visible());
    offer(Phase::Available);
    assert!(app.update.button.is_visible());
    assert!(app.update.button.label().unwrap().contains("9.0.0"));
    offer(Phase::Failed("No space left".into()));
    assert!(app.status.text().contains("No space left"));
    crate::update::pretend_installable();
    offer(Phase::Ready(()));
    assert!(app.update.button.is_sensitive());

    app.studio(|s| s.record(dir.path().to_str().unwrap().to_owned()));
    app.message.take();
    advance(&app, "the recording", &|| {
        app.status.text().contains(Encoder::Cpu.plugin())
    });
    assert!(!app.update.button.is_sensitive());
    // The size cannot change now. It does as soon as the recording ends.
    let canvas = app.studio(Studio::canvas).flatten();
    app.restructure(|c| c.video.fps = 60);
    app.studio(Studio::stop_record);
    advance(&app, "the recording to end", &|| !app.active());
    advance(&app, "the new canvas", &|| {
        let now = app.studio(Studio::canvas).flatten();
        now.is_some() && now != canvas
    });
    app.studio(|s| s.record(dir.path().to_str().unwrap().to_owned()));
    advance(&app, "the second recording", &|| {
        app.status.text().contains(Encoder::Cpu.plugin())
    });
    // Edit in the middle of a recording, then close the window.
    app.restructure(|c| {
        c.add_scene("Second");
    });
    app.window.close();
    advance(&app, "the window to close", &|| !app.window.is_visible());
    assert!(app.studio.borrow().is_none());
    let files: Vec<_> = std::fs::read_dir(dir.path())?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "mp4"))
        .collect();
    assert_eq!(files.len(), 2);
    for file in files {
        assert!(std::fs::read(file)?.windows(4).any(|s| s == b"moov"));
    }
    let saved = std::fs::read_to_string(&path)?;
    assert!(saved.contains("Midulive") && saved.contains("Second"));
    assert!(!saved.contains("private-key") && !saved.contains("example.com"));
    Ok(())
}
