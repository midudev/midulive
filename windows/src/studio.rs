//! The native UI and DXGI never wait on one another. Only the render thread
//! owns the immediate context and capture objects.
use crate::{
    capture::{Camera, Screen, Target},
    config::Destination,
    engine::{output::DestState, recorder::Recording},
    gpu::{Gpu, Layer},
    i18n::tr,
    mf::{Apartment, Format},
    session::{BLOCK, Session},
    sound::Mixer,
};
use anyhow::{Context, Result, bail, ensure};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use std::{
    path::PathBuf,
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, HWND},
    Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod},
    System::{
        Power::*,
        Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW},
    },
};

#[derive(Clone, Default)]
pub struct Scene {
    pub screen: Option<Target>,
    pub camera: Option<String>,
    pub corner: usize,
    pub cursor: bool,
    pub volumes: [u32; 2],
}
pub enum Command {
    Scene(Scene),
    Record(String),
    Stream(Vec<Destination>),
    StopRecord,
    StopStream,
    Stop,
}
#[derive(Default)]
pub struct Status {
    /// Only a response to an output command may unlock the start/stop buttons.
    pub acknowledged: bool,
    pub ready: bool,
    pub live: bool,
    pub rec: bool,
    pub summary: String,
    pub levels: [f32; 2],
    pub destinations: [String; 3],
}
pub enum Event {
    Status(Status),
    AudioLost(usize, String),
    Notice(String),
    Saved(PathBuf),
    End,
}
pub struct Studio {
    tx: Sender<Command>,
    pub rx: Receiver<Event>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Studio {
    pub fn start(preview: HWND, format: Format, scene: Scene, software: bool) -> Result<Self> {
        let handle = preview.0 as usize;
        let (tx, commands) = crossbeam_channel::unbounded();
        let (events, rx) = crossbeam_channel::unbounded();
        let thread = thread::Builder::new()
            .name("midulive-d3d11".into())
            .spawn(move || {
                if let Err(e) = run(handle, format, scene, software, commands, &events) {
                    let _ = events.send(Event::Notice(format!("{e:#}")));
                }
                let _ = events.send(Event::End);
            })?;
        Ok(Self {
            tx,
            rx,
            thread: Some(thread),
        })
    }
    pub fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.send(Command::Stop);
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) struct Clock {
    capture: Option<HANDLE>,
    timer: bool,
    execution: EXECUTION_STATE,
}
impl Clock {
    pub(crate) fn new() -> Self {
        // Ask the multimedia scheduler to protect media deadlines only while
        // recording or streaming. Some server installations disable MMCSS.
        unsafe {
            Self {
                capture: AvSetMmThreadCharacteristicsW(windows::core::w!("Capture"), &mut 0).ok(),
                timer: timeBeginPeriod(1) == TIMERR_NOERROR,
                execution: SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED),
            }
        }
    }

    pub fn scheduled(&self) -> bool {
        self.capture.is_some()
    }
}
impl Drop for Clock {
    fn drop(&mut self) {
        unsafe {
            if let Some(handle) = self.capture {
                let _ = AvRevertMmThreadCharacteristics(handle);
            }
            if self.execution.0 != 0 {
                SetThreadExecutionState(self.execution | ES_CONTINUOUS);
            }
            if self.timer {
                timeEndPeriod(1);
            }
        }
    }
}

#[derive(Default)]
struct Sources {
    current: Scene,
    display: Option<Screen>,
    webcam: Option<Camera>,
    primary: Option<Layer>,
    overlay: Option<Layer>,
    sound: Mixer,
}
impl Sources {
    fn change(&mut self, gpu: &Gpu, scene: Scene, events: &Sender<Event>) -> Result<()> {
        ensure!(
            scene.screen.is_some() || scene.camera.is_some(),
            "{}",
            tr("Elige una fuente de vídeo", "Select a video source")
        );
        let screen_changed = self.current.screen != scene.screen || self.current.cursor != scene.cursor;
        let camera_changed = self.current.camera != scene.camera;
        let display = if screen_changed {
            scene
                .screen
                .map(|s| Screen::start(gpu, s, scene.cursor))
                .transpose()
                .context("Windows Graphics Capture")?
        } else {
            None
        };
        let webcam = if camera_changed {
            scene
                .camera
                .as_deref()
                .map(|link| Camera::start(link, gpu))
                .transpose()
                .context(tr("Cámara", "Camera"))?
        } else {
            None
        };
        for (i, error) in self.sound.configure(scene.volumes) {
            events.send(Event::AudioLost(i, error.to_string()))?;
        }
        if screen_changed {
            self.display = display;
            self.primary = None;
        }
        if camera_changed {
            self.webcam = webcam;
            self.overlay = None;
        }
        self.current = scene;
        Ok(())
    }
    fn ready(&self) -> bool {
        (self.primary.is_some() || self.overlay.is_some())
            && (self.display.is_none() || self.primary.is_some())
            && (self.webcam.is_none() || self.overlay.is_some())
    }
    fn update(&mut self, gpu: &Gpu, force: bool) -> Result<()> {
        let mut dirty = force;
        if let Some(screen) = &mut self.display {
            dirty |= screen.update(gpu, &mut self.primary)?;
        }
        let reuse_background = !dirty && self.primary.is_some() && self.overlay.is_some();
        if let Some(camera) = &self.webcam
            && camera.update(gpu, &mut self.overlay)?
        {
            if reuse_background && let Some(layer) = &self.overlay {
                return gpu.refresh_overlay(layer, self.current.corner);
            }
            dirty = true;
        }
        if dirty {
            gpu.compose(self.primary.as_ref(), self.overlay.as_ref(), self.current.corner)?;
        } else {
            gpu.present()?;
        }
        Ok(())
    }
}

fn snapshot(s: &Session, status: &mut Status, skipped: u64) {
    let elapsed = s.started.elapsed().as_secs();
    let codec = if s.accelerated() { "GPU" } else { "CPU" };
    let fps = (s.encoded as f64 / s.started.elapsed().as_secs_f64().max(0.001)).round() as u32;
    status.summary = format!(
        "{:02}:{:02}:{:02}    ·    H.264 {codec}    ·    {fps} fps    ·    {skipped} {}",
        elapsed / 3600,
        elapsed / 60 % 60,
        elapsed % 60,
        tr("omitidos", "skipped")
    );
    if let Some((recorder, _)) = &s.outputs.file {
        status.rec = true;
        status.summary.push_str(&format!(
            "    ·    REC {:.1} MB",
            recorder.bytes.load(Ordering::Relaxed) as f64 / 1e6
        ));
    }
    if let Some(live) = &s.outputs.live {
        status.live = true;
        for dest in live.statuses() {
            if let Some(slot) = status.destinations.get_mut(dest.id as usize - 1) {
                *slot = match dest.state() {
                    DestState::Connecting => tr("Conectando…", "Connecting…").into(),
                    DestState::Live => format!(
                        "LIVE  {} kbps  ·  ↓{}",
                        dest.kbps.load(Ordering::Relaxed),
                        dest.dropped_frames.load(Ordering::Relaxed)
                    ),
                    DestState::Reconnecting { attempt, .. } => {
                        trf!("Reconectando ({attempt})", "Reconnecting ({attempt})")
                    }
                    DestState::Failed(_) => tr("Error de conexión", "Connection failed").into(),
                    DestState::Stopped => String::new(),
                };
            }
        }
    }
}

fn report(events: &Sender<Event>, result: Result<Option<Recording>>) {
    match result {
        Ok(Some(file)) => {
            let _ = events.send(Event::Saved(file.path));
        }
        Ok(None) => {}
        Err(e) => {
            let _ = events.send(Event::Notice(format!("{e:#}")));
        }
    }
}

fn run(
    handle: usize,
    format: Format,
    scene: Scene,
    software: bool,
    commands: Receiver<Command>,
    events: &Sender<Event>,
) -> Result<()> {
    let _com = Apartment::new()?;
    let gpu = Gpu::new(format, Some(HWND(handle as _)), false).context("Direct3D 11")?;
    let mut sources = Sources::default();
    sources.change(&gpu, scene, events)?;
    let mut session: Option<Session> = None;
    let mut dirty = true;
    let mut next = 0u64;
    let mut retry = false;
    let mut skipped = 0u64;
    let mut last_encoded = 0;
    let mut progress = Instant::now();
    let mut last_status = Instant::now();
    let mut last_preview = Instant::now();
    let mut source_change = Instant::now();
    let mut pending: Vec<Recording> = Vec::new();
    let result = (|| -> Result<()> {
        loop {
            let mut acknowledged = false;
            let wait = match &session {
                None if dirty => Duration::ZERO,
                None => Duration::from_millis(32).saturating_sub(last_preview.elapsed()),
                Some(s) => {
                    crate::session::wait_time(s.started.elapsed(), next, format.fps, s.audio_samples, retry)
                }
            };
            match commands.recv_timeout(wait) {
                Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Command::Scene(scene)) => {
                    // If the selected source cannot be opened, end capture. Never keep
                    // broadcasting a different window from the one shown in the selector.
                    sources.change(&gpu, scene, events)?;
                    source_change = Instant::now();
                    dirty = true;
                }
                Ok(cmd) => {
                    let action = (|| -> Result<()> {
                        if matches!(cmd, Command::Record(_) | Command::Stream(_)) {
                            ensure!(
                                sources.ready(),
                                "{}",
                                tr("Espera a la vista previa", "Wait for the preview")
                            );
                            if session.is_none() {
                                session = Some(Session::new(&gpu, software)?);
                                next = 0;
                                retry = false;
                                skipped = 0;
                                last_encoded = 0;
                                progress = Instant::now();
                                sources.sound.reset();
                            }
                        }
                        let Some(s) = session.as_mut() else { return Ok(()) };
                        match cmd {
                            Command::Record(dir) => s.outputs.record(&dir)?,
                            Command::Stream(dests) => s.outputs.publish(&dests)?,
                            Command::StopRecord if s.outputs.live.is_some() => {
                                s.flush_submitted()?;
                                if let Some(file) = s.detach_file() {
                                    pending.push(file);
                                }
                            }
                            Command::StopRecord => report(events, session.take().unwrap().finish()),
                            Command::StopStream if s.outputs.file.is_some() => {
                                s.flush_submitted()?;
                                s.outputs.stop_stream();
                            }
                            Command::StopStream => report(events, session.take().unwrap().finish()),
                            _ => {}
                        }
                        Ok(())
                    })();
                    if let Err(e) = action {
                        events.send(Event::Notice(format!("{e:#}")))?;
                    }
                    acknowledged = true;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if session
                .as_ref()
                .is_some_and(|s| s.outputs.live.is_none() && s.outputs.file.is_none())
            {
                let empty = session.take().unwrap();
                if empty.frames != 0 {
                    report(events, empty.finish());
                }
            }
            for (i, error) in sources.sound.poll() {
                events.send(Event::AudioLost(i, error.to_string()))?;
            }
            if !sources.ready() && source_change.elapsed() > Duration::from_secs(10) {
                bail!(
                    "{}",
                    tr(
                        "No llegan imágenes. Comprueba los permisos y la fuente.",
                        "No frames received. Check permissions and the source."
                    )
                );
            }
            if let Some(s) = &mut session {
                let elapsed = s.started.elapsed().as_nanos();
                let index = (elapsed * u128::from(format.fps) / 1_000_000_000) as u64;
                if index >= next {
                    let index = crate::session::scheduled_tick(index, next, format.fps);
                    retry = !s.video_ready()?;
                    if !retry {
                        sources.update(&gpu, dirty)?;
                        dirty = false;
                        s.video(&gpu, index)?;
                        skipped += index - next;
                        next = index + 1;
                    }
                }
                if s.encoded != last_encoded {
                    last_encoded = s.encoded;
                    progress = Instant::now();
                }
                ensure!(
                    progress.elapsed() < Duration::from_secs(5),
                    "H.264 timeout. Try CPU mode."
                );
                let audio_due = (elapsed * 48_000 / 1_000_000_000) as u64;
                // A suspended machine must not enqueue minutes of stale audio on resume.
                if audio_due.saturating_sub(s.audio_samples) > 48_000 {
                    s.audio_samples = audio_due - BLOCK as u64;
                    sources.sound.reset();
                }
                while s.audio_samples + BLOCK as u64 <= audio_due {
                    s.audio(&sources.sound.pcm())?;
                }
                if let Some(error) = s.outputs.file.as_ref().and_then(|(_, r)| r.error()) {
                    s.outputs.close_file();
                    events.send(Event::Notice(error))?;
                }
            } else if dirty || last_preview.elapsed() >= Duration::from_millis(32) {
                sources.update(&gpu, dirty)?;
                dirty = false;
                last_preview = Instant::now();
            }
            // A modal dialog can block the UI for an arbitrary period. Keep
            // only one periodic update pending without dropping command replies.
            if acknowledged || (events.is_empty() && last_status.elapsed() >= Duration::from_millis(200)) {
                let mut status = Status {
                    acknowledged,
                    ready: sources.ready(),
                    levels: sources.sound.levels(),
                    ..Default::default()
                };
                if let Some(s) = &session {
                    snapshot(s, &mut status, skipped);
                }
                events.send(Event::Status(status))?;
                last_status = Instant::now();
                pending.retain(|file| {
                    let mut done = std::pin::pin!(file.wait());
                    use std::task::{Context, Poll, Waker};
                    if let Poll::Ready(result) = done.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                        report(
                            events,
                            result.map(|_| Some(file.clone())).map_err(anyhow::Error::msg),
                        );
                        false
                    } else {
                        true
                    }
                });
            }
        }
        Ok(())
    })();
    // Close camera, microphone and desktop immediately on stop or a lost
    // source. Finishing queued media and network writes can take longer.
    drop(sources);
    if let Some(s) = session.take() {
        report(events, s.finish());
    }
    for file in pending {
        report(
            events,
            match file.error() {
                Some(e) => Err(anyhow::anyhow!(e)),
                None => Ok(Some(file)),
            },
        );
    }
    result
}
