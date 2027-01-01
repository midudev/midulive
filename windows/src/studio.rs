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
use anyhow::{Context, Result, ensure};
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
    /// Why a destination is not connected.
    pub problem: String,
}
pub enum Event {
    Status(Status),
    AudioLost(usize, String),
    /// The display or window (0) or the camera (1) stopped working. The rest
    /// of the scene and the outputs continue without it.
    VideoLost(usize, String),
    Notice(String),
    Saved(PathBuf),
    /// The worker has finished, with the reason if something failed.
    End(Option<String>),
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
                let result = run(handle, format, scene, software, commands, &events);
                let _ = events.send(Event::End(result.err().map(|e| format!("{e:#}"))));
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
                // With the display off or locked, Windows captures nothing.
                execution: SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED),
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
    fn is_empty(&self) -> bool {
        self.display.is_none() && self.webcam.is_none()
    }
    /// A source that was opened and has not given any frame yet.
    fn waiting(&self) -> Option<usize> {
        if self.display.is_some() && self.primary.is_none() {
            Some(0)
        } else if self.webcam.is_some() && self.overlay.is_none() {
            Some(1)
        } else {
            None
        }
    }
    fn remove(&mut self, source: usize) {
        if source == 0 {
            (self.display, self.primary, self.current.screen) = (None, None, None);
        } else {
            (self.webcam, self.overlay, self.current.camera) = (None, None, None);
        }
    }
    /// Draw the next frame. A source that fails leaves the scene.
    fn update(&mut self, gpu: &Gpu, force: bool) -> Result<Vec<(usize, anyhow::Error)>> {
        let mut dirty = force;
        let mut lost = Vec::new();
        if let Some(screen) = &mut self.display {
            match screen.update(gpu, &mut self.primary) {
                Ok(changed) => dirty |= changed,
                Err(error) => lost.push((0, error)),
            }
        }
        let reuse_background = !dirty && lost.is_empty() && self.primary.is_some() && self.overlay.is_some();
        if let Some(camera) = &self.webcam {
            match camera.update(gpu, &mut self.overlay) {
                Ok(true) => {
                    if reuse_background && let Some(layer) = &self.overlay {
                        gpu.refresh_overlay(layer, self.current.corner)?;
                        return Ok(lost);
                    }
                    dirty = true;
                }
                Ok(false) => {}
                Err(error) => lost.push((1, error)),
            }
        }
        for (source, _) in &lost {
            self.remove(*source);
            dirty = true;
        }
        if dirty {
            gpu.compose(self.primary.as_ref(), self.overlay.as_ref(), self.current.corner)?;
        } else {
            gpu.present()?;
        }
        Ok(lost)
    }
}

/// Without outputs, a preview that runs out of sources ends with the reason.
/// A broadcast or a recording goes on with what is left, even if it is only
/// the sound, until the user picks another source.
fn report_lost(
    events: &Sender<Event>,
    sources: &Sources,
    active: bool,
    lost: Vec<(usize, anyhow::Error)>,
) -> Result<()> {
    for (source, error) in lost {
        log::warn!("Video source {source} lost: {error:#}");
        if !active && sources.is_empty() {
            return Err(error);
        }
        events.send(Event::VideoLost(source, format!("{error:#}")))?;
    }
    Ok(())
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
            let state = dest.state();
            if let DestState::Failed(error) | DestState::Reconnecting { error, .. } = &state {
                status.problem = format!("{} · {error}", dest.name);
            }
            if let Some(slot) = status.destinations.get_mut(dest.id as usize - 1) {
                *slot = match state {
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
    ensure!(
        scene.screen.is_some() || scene.camera.is_some(),
        "{}",
        tr("Elige una fuente de vídeo", "Select a video source")
    );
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
    let mut last_loop = Instant::now();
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
                    // Never keep broadcasting a different window from the one shown
                    // in the selector. During an output only a lost source can be
                    // chosen again, so a failure leaves that selector empty.
                    let source = usize::from(sources.current.screen == scene.screen);
                    ensure!(
                        session.is_some() || scene.screen.is_some() || scene.camera.is_some(),
                        "{}",
                        tr("Elige una fuente de vídeo", "Select a video source")
                    );
                    if let Err(error) = sources.change(&gpu, scene, events) {
                        if session.is_none() {
                            return Err(error);
                        }
                        sources.remove(source);
                        report_lost(events, &sources, true, vec![(source, error)])?;
                    }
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
            if let Some(source) = sources.waiting()
                && source_change.elapsed() > Duration::from_secs(10)
            {
                let error = anyhow::anyhow!(tr(
                    "No llegan imágenes. Comprueba los permisos y la fuente.",
                    "No frames received. Check permissions and the source."
                ));
                if session.is_none() {
                    return Err(error);
                }
                sources.remove(source);
                dirty = true;
                report_lost(events, &sources, true, vec![(source, error)])?;
            }
            // Opening a device or a suspended computer stop this loop. That time
            // does not count against the encoder.
            if last_loop.elapsed() > Duration::from_secs(1) {
                progress = Instant::now();
            }
            last_loop = Instant::now();
            let mut lost = Vec::new();
            if let Some(s) = &mut session {
                let elapsed = s.started.elapsed().as_nanos();
                let index = (elapsed * u128::from(format.fps) / 1_000_000_000) as u64;
                let encoding = if index >= next {
                    let index = crate::session::scheduled_tick(index, next, format.fps);
                    let ready = s.video_ready();
                    retry = !matches!(ready, Ok(true));
                    if retry {
                        ready.map(|_| ())
                    } else {
                        lost = sources.update(&gpu, dirty)?;
                        dirty = false;
                        s.video(&gpu, index).map(|sent| {
                            retry = !sent;
                            if sent {
                                skipped += index - next;
                                next = index + 1;
                            }
                        })
                    }
                } else {
                    Ok(())
                };
                if s.encoded != last_encoded {
                    last_encoded = s.encoded;
                    progress = Instant::now();
                }
                let patience = Duration::from_secs(if s.accelerated() { 3 } else { 5 });
                let encoding = encoding.and_then(|()| {
                    ensure!(
                        progress.elapsed() < patience,
                        "{}",
                        tr(
                            "El codificador H.264 no responde",
                            "The H.264 encoder does not respond"
                        )
                    );
                    Ok(())
                });
                if let Err(error) = encoding {
                    log::error!("H.264: {error:#}");
                    if !s.accelerated() {
                        return Err(error);
                    }
                    // Report the original failure if the CPU cannot continue either.
                    if let Err(second) = s.continue_on_cpu(&gpu) {
                        log::error!("H.264 on the CPU: {second:#}");
                        return Err(error);
                    }
                    progress = Instant::now();
                    events.send(Event::Notice(
                        tr(
                            "Ha fallado el codificador de la GPU. Se sigue con la CPU.",
                            "The GPU encoder failed. Continuing on the CPU.",
                        )
                        .into(),
                    ))?;
                }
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
                lost = sources.update(&gpu, dirty)?;
                dirty = false;
                last_preview = Instant::now();
            }
            report_lost(events, &sources, session.is_some(), lost)?;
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
