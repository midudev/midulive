//! Keeps the devices, the canvas and the overlays in step with the scenes.
//! The interface only describes what it wants and reads what there is.
use crate::{
    config::Destination,
    feed::{Feed, Phase, Shape},
    graph::Preview,
    overlay::{self, Overlays},
    program::{Command, Program, Snapshot},
    scene::{Collection, Kind, Source, Video},
    stage::{Look, Stage, Timebase},
};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};

const MIC: &str = "microphone";
const SYSTEM: &str = "system-audio";

struct Visual {
    source: Source,
    body: Body,
}

enum Body {
    Feed(Feed),
    /// Text or a transparent picture, with its natural size.
    Overlay((u32, u32)),
    Broken(String),
}

#[derive(Default)]
struct Sources {
    visuals: HashMap<u64, Visual>,
    sounds: HashMap<&'static str, (Option<String>, Feed)>,
    error: Option<String>,
    /// Changes whenever the canvas is a new one, with another preview.
    canvas: u64,
}

#[derive(Default)]
struct Wanted {
    collection: Option<Collection>,
    restart: Vec<u64>,
    quit: bool,
}

pub struct Studio {
    stage: Arc<Mutex<Option<Arc<Stage>>>>,
    sources: Arc<Mutex<Sources>>,
    wanted: Arc<Mutex<Wanted>>,
    wake: Sender<()>,
    program: Option<Arc<Program>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Studio {
    pub fn start() -> Result<Self> {
        let stage: Arc<Mutex<Option<Arc<Stage>>>> = Arc::default();
        let changing: Arc<Mutex<()>> = Arc::default();
        let program = Arc::new(Program::start(stage.clone(), changing.clone())?);
        let (wake, woken) = crossbeam_channel::bounded(1);
        let manager = Manager {
            stage: stage.clone(),
            changing,
            sources: Arc::default(),
            wanted: Arc::default(),
            outputs: program.shared.clone(),
            time: Timebase::start(),
            overlays: Overlays::default(),
        };
        let (sources, wanted) = (manager.sources.clone(), manager.wanted.clone());
        let thread = std::thread::Builder::new()
            .name("midulive-studio".into())
            .spawn(move || manager.run(&woken))?;
        Ok(Self {
            stage,
            sources,
            wanted,
            wake,
            program: Some(program),
            thread: Some(thread),
        })
    }

    /// Only the latest description matters. Intermediate ones are skipped.
    pub fn update(&self, collection: &Collection) {
        self.wanted.lock().collection = Some(collection.clone());
        let _ = self.wake.try_send(());
    }

    /// Open a source again, asking for permission if it needs one.
    pub fn restart(&self, id: u64) {
        self.wanted.lock().restart.push(id);
        let _ = self.wake.try_send(());
    }

    fn program(&self) -> &Program {
        self.program
            .as_ref()
            .expect("the program lives as long as the studio")
    }

    pub fn stream(&self, destinations: Vec<Destination>) {
        self.program().send(Command::Stream(destinations));
    }

    pub fn stop_stream(&self) {
        self.program().send(Command::StopStream);
    }

    pub fn record(&self, directory: String) {
        self.program().send(Command::Record(directory));
    }

    pub fn stop_record(&self) {
        self.program().send(Command::StopRecord);
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.program().snapshot();
        if snapshot.error.is_none() {
            snapshot.error = self.sources.lock().error.clone();
        }
        if snapshot.error.is_none() {
            let stage = self.stage.lock().clone();
            snapshot.error = stage.and_then(|stage| stage.error());
        }
        snapshot
    }

    /// The preview and a number that changes when it has to be read again.
    pub fn preview(&self) -> Option<(u64, Preview)> {
        // Both change together while the sources are locked.
        let (number, stage) = {
            let sources = self.sources.lock();
            (sources.canvas, self.stage.lock().clone()?)
        };
        Some((number, stage.preview().ok()?))
    }

    pub fn canvas(&self) -> Option<u64> {
        let sources = self.sources.lock();
        self.stage.lock().is_some().then_some(sources.canvas)
    }

    pub fn size(&self, id: u64) -> Option<(u32, u32)> {
        match &self.sources.lock().visuals.get(&id)?.body {
            Body::Feed(feed) => feed.port.size(),
            Body::Overlay(size) => Some(*size),
            Body::Broken(_) => None,
        }
    }

    pub fn phase(&self, id: u64) -> Option<Phase> {
        Some(match &self.sources.lock().visuals.get(&id)?.body {
            Body::Feed(feed) => feed.phase(),
            Body::Overlay(_) => Phase::Running,
            Body::Broken(error) => Phase::Ended(error.clone()),
        })
    }

    /// Portal grants to save, so the next session does not ask again.
    pub fn tokens(&self) -> Vec<(u64, Option<String>)> {
        self.sources
            .lock()
            .visuals
            .iter()
            .filter_map(|(id, v)| match &v.body {
                Body::Feed(feed) if v.source.kind == Kind::Screen && feed.phase() == Phase::Running => {
                    Some((*id, feed.token()))
                }
                _ => None,
            })
            .collect()
    }

    fn sound<T>(&self, mic: bool, read: impl FnOnce(&Feed) -> T) -> Option<T> {
        let sources = self.sources.lock();
        sources
            .sounds
            .get(if mic { MIC } else { SYSTEM })
            .map(|(_, feed)| read(feed))
    }

    pub fn peak(&self, mic: bool) -> f32 {
        self.sound(mic, |feed| feed.port.take_peak()).unwrap_or(0.)
    }

    pub fn sound_phase(&self, mic: bool) -> Option<Phase> {
        self.sound(mic, Feed::phase)
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        // Close files and connections first, while the canvas still runs.
        self.program.take();
        self.wanted.lock().quit = true;
        let _ = self.wake.try_send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Manager {
    stage: Arc<Mutex<Option<Arc<Stage>>>>,
    /// Held while the canvas is replaced.
    changing: Arc<Mutex<()>>,
    sources: Arc<Mutex<Sources>>,
    wanted: Arc<Mutex<Wanted>>,
    /// Only to read. Ending the program belongs to the studio.
    outputs: Arc<Mutex<Snapshot>>,
    time: Timebase,
    overlays: Overlays,
}

fn same_canvas(a: &Video, b: &Video) -> bool {
    a.size() == b.size() && a.fps == b.fps
}

impl Manager {
    fn run(mut self, woken: &Receiver<()>) {
        let mut last: Option<Collection> = None;
        while woken.recv().is_ok() {
            let wanted = std::mem::take(&mut *self.wanted.lock());
            if wanted.quit {
                break;
            }
            for id in wanted.restart {
                self.forget(id);
            }
            if wanted.collection.is_some() {
                last = wanted.collection;
            }
            if let Some(collection) = &last
                && let Err(error) = self.apply(collection)
            {
                log::error!("Studio: {error:#}");
                self.sources.lock().error = Some(format!("{error:#}"));
            }
        }
        let sources = std::mem::take(&mut *self.sources.lock());
        self.stage.lock().take();
        drop(sources);
    }

    fn active(&self) -> bool {
        self.outputs.lock().active()
    }

    fn forget(&self, id: u64) {
        let stage = self.stage.lock().clone();
        let removed = self.sources.lock().visuals.remove(&id);
        if let (Some(stage), Some(_)) = (stage, removed) {
            stage.remove_picture(id);
        }
    }

    fn stage(&self, c: &Collection) -> Result<Option<Arc<Stage>>> {
        let video = c.effective_video();
        let _changing = self.changing.lock();
        let current = self.stage.lock().clone();
        let active = self.active();
        let needed = active || !c.sources.is_empty() || c.mic.enabled || c.system.enabled;
        if !needed {
            let unused = self.stage.lock().take();
            drop((current, unused));
            return Ok(None);
        }
        if let Some(stage) = current
            && (active || (same_canvas(&stage.video(), &video) && stage.error().is_none()))
        {
            if !active {
                stage.configure(&video);
            }
            return Ok(Some(stage));
        }
        // Devices keep running and hand their last frame to the new canvas.
        let stage = Arc::new(Stage::new(&video)?);
        stage.play()?;
        let mut sources = self.sources.lock();
        for (id, visual) in &sources.visuals {
            if let Body::Feed(feed) = &visual.body {
                stage.add_picture(*id, &feed.port)?;
            }
        }
        for (name, (_, feed)) in &sources.sounds {
            let input = if *name == MIC { &c.mic } else { &c.system };
            stage.add_sound(name, &feed.port, input.gain())?;
        }
        sources.canvas += 1;
        let old = self.stage.lock().replace(stage.clone());
        let shape = Shape::of(&video);
        let small: Vec<u64> = sources
            .visuals
            .iter()
            .filter(|(_, v)| matches!(&v.body, Body::Feed(feed) if !feed.reshape(shape)))
            .map(|(id, _)| *id)
            .collect();
        drop(sources);
        drop(old);
        // Opened again right after this, for the new size.
        for id in small {
            self.forget(id);
        }
        Ok(Some(stage))
    }

    fn visual(&self, source: &Source, video: &Video) -> Body {
        let overlay = match &source.kind {
            Kind::Text { text, .. } => Some(overlay::text_size(text)),
            Kind::Image { path } => match overlay::is_transparent(path) {
                Ok(true) => Some(overlay::image_size(path)),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            },
            _ => None,
        };
        let body = match overlay {
            Some(size) => size.map(Body::Overlay),
            None => Feed::video(source, &self.time, Shape::of(video)).map(Body::Feed),
        };
        body.unwrap_or_else(|error| Body::Broken(format!("{error:#}")))
    }

    fn apply(&mut self, c: &Collection) -> Result<()> {
        // Devices that are no longer used go first. A replacement for one of
        // them may need to open the same hardware.
        let stale: Vec<u64> = self
            .sources
            .lock()
            .visuals
            .iter()
            .filter(|(id, v)| c.source(**id).is_none_or(|s| s.kind != v.source.kind))
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.forget(id);
        }
        let Some(stage) = self.stage(c)? else {
            self.sources.lock().error = None;
            return Ok(());
        };
        for source in &c.sources {
            if self.sources.lock().visuals.contains_key(&source.id) {
                continue;
            }
            let body = self.visual(source, &stage.video());
            if let Body::Feed(feed) = &body {
                stage.add_picture(source.id, &feed.port)?;
            }
            let visual = Visual {
                source: source.clone(),
                body,
            };
            self.sources.lock().visuals.insert(source.id, visual);
        }
        for (name, input, monitor) in [(MIC, &c.mic, false), (SYSTEM, &c.system, true)] {
            let mut sources = self.sources.lock();
            let changed = sources
                .sounds
                .get(name)
                .is_some_and(|(device, _)| !input.enabled || *device != input.device);
            if changed && let Some((_, feed)) = sources.sounds.remove(name) {
                stage.remove_sound(name, &feed.port);
            }
            if !input.enabled {
                continue;
            }
            if let Some((_, feed)) = sources.sounds.get(name) {
                feed.set_voice(input.voice);
                stage.set_gain(name, input.gain());
            } else {
                let feed = Feed::sound(input, monitor, &self.time)?;
                stage.add_sound(name, &feed.port, input.gain())?;
                sources.sounds.insert(name, (input.device.clone(), feed));
            }
        }
        self.show(c, &stage)
    }

    fn show(&mut self, c: &Collection, stage: &Stage) -> Result<()> {
        let (w, h) = stage.video().size();
        let mut look = Look::default();
        let mut drawn = Vec::new();
        {
            let sources = self.sources.lock();
            for layer in c.scene().layers.iter().filter(|l| l.visible) {
                match sources
                    .visuals
                    .get(&layer.source)
                    .map(|v| (&v.source.kind, &v.body))
                {
                    Some((_, Body::Feed(_))) => look.layers.push((layer.source, layer.rect)),
                    Some((kind, Body::Overlay((iw, ih)))) => {
                        let aspect = f64::from(*iw) / f64::from(*ih);
                        let rect = layer.rect.fitted(aspect, f64::from(w) / f64::from(h));
                        drawn.push((layer.source, kind.clone(), rect.pixels(w, h)));
                    }
                    _ => {}
                }
            }
        }
        let (overlay, error) = self.overlays.compose(&drawn);
        look.overlay = overlay;
        stage.show(look);
        self.sources.lock().error = error.map(|e| format!("{e:#}"));
        Ok(())
    }
}
