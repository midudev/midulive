//! Fuente de navegador: una página web (WKWebView) en una ventana fuera de
//! pantalla cuya imagen se toma a los fps de la fuente: tal y como la tiene
//! compuesta macOS si se puede (ver `live`) o, si no, con instantáneas.
//!
//! Sólo existe mientras alguna escena que se ve la usa (la sesión de captura se
//! crea y se suelta como las demás) y sólo se toman imágenes mientras algo
//! consume frames: el preview está visible o hay emisión o grabación.
//! WebKit sólo se puede usar en el hilo principal: todo lo que toca la página
//! pasa por la cola principal de GCD.

mod live;

use self::live::{Blocks, Trust, Verdict, Way};
use super::capture::FrameSlot;
use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
use crate::config::BrowserSource;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_core_graphics::CGImage;
use objc2_core_video::kCVPixelFormatType_32BGRA;
use platform::web::{LiveView, WebPage};
use std::cell::RefCell;
use std::collections::HashMap;
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Una instantánea que no termina en este tiempo: la página está colgada.
const SNAPSHOT_STUCK: Duration = Duration::from_secs(5);
/// Segundos seguidos de instantáneas fallidas (el proceso de la página murió:
/// WebKit no lo relanza solo) tras los que se rehace la página.
const FAILING_SECS: u64 = 3;
/// Entre dos reaperturas de la misma página; si tras rehacerla sigue sin
/// dibujarse, cada vez se espera el doble (hasta `RECREATE_MAX`).
const RECREATE_EVERY: Duration = Duration::from_secs(10);
const RECREATE_MAX: Duration = Duration::from_secs(300);

/// Sin noticias de la página durante este tiempo se le pregunta si responde.
const PING_AFTER: Duration = Duration::from_secs(2);

/// Cada cuánto se mira si la pantalla está encendida y sin bloquear.
const SCREEN_CHECK: Duration = Duration::from_secs(1);

/// Con la página quieta, cada cuánto se comprueba con otra imagen que lo está.
const RECHECK: Duration = Duration::from_secs(1);
/// Tras un cambio se siguen pidiendo todas durante este tiempo: puede empezar
/// una animación que las capas no enseñan.
const SETTLE: Duration = Duration::from_millis(100);
/// La imagen cambió y las capas no: se piden todas durante este tiempo, el doble
/// cada vez que vuelve a pasar (hasta `DISTRUST_MAX`).
const DISTRUST: Duration = Duration::from_secs(10);
const DISTRUST_MAX: Duration = Duration::from_secs(300);

/// Decide si hace falta otra imagen. Lo que WebKit tiene pintado está en sus
/// capas, y ver si han cambiado apenas cuesta (ver `WebPage::look`); repintar la
/// página para una instantánea, aunque esté quieta, casi medio vatio a 1080p.
///
/// Sólo se ahorran imágenes mientras las capas expliquen todos los cambios de
/// la imagen. Si una cambia sin ellas (p. ej. WebKit no las actualiza con las
/// pantallas dormidas), se vuelve a pedir una en cada vuelta.
#[derive(Default)]
struct PaintWatch {
    /// Huella de las capas al pedir la última imagen.
    print: Option<u64>,
    taken_at: Option<Instant>,
    /// Último cambio, de las capas o de la imagen.
    changed_at: Option<Instant>,
    /// Último cambio de las capas (o de cuando no se sabe si cambian).
    explained_at: Option<Instant>,
    /// La imagen ha cambiado y las capas, de momento, no.
    unexplained: bool,
    distrust: Duration,
    distrust_until: Option<Instant>,
}

impl PaintWatch {
    /// `print`: huella actual de las capas; `None` si no se puede saber.
    fn wants_image(&mut self, print: Option<u64>, now: Instant) -> bool {
        let since = |at: Option<Instant>| at.map_or(Duration::MAX, |at| now.saturating_duration_since(at));
        if print.is_none() || print != self.print {
            (self.changed_at, self.explained_at) = (Some(now), Some(now));
            self.unexplained = false;
        } else if since(self.changed_at) >= SETTLE && self.distrust_until.is_none_or(|until| now >= until) {
            if std::mem::take(&mut self.unexplained) {
                self.suspect(now);
            } else if since(self.taken_at) < RECHECK {
                return false;
            }
        }
        (self.print, self.taken_at) = (print, Some(now));
        true
    }

    /// Las capas no lo cuentan todo: durante un tiempo se piden todas.
    fn suspect(&mut self, now: Instant) {
        if self.distrust.is_zero() {
            log::info!("Una fuente de navegador cambia sin que cambien sus capas: se mira en cada vuelta");
        }
        self.distrust = (self.distrust * 2).clamp(DISTRUST, DISTRUST_MAX);
        self.distrust_until = Some(now + self.distrust);
    }

    /// Ha terminado la imagen pedida; `changed`: es otra.
    fn finished(&mut self, changed: bool, now: Instant) {
        if changed {
            self.changed_at = Some(now);
            // Puede que las capas cambien enseguida: la página se pintó antes de
            // que WebKit las actualizara (se decide en `wants_image`). O que acaben
            // de cambiar: la imagen viva puede tardar una vuelta en enseñarlo.
            self.unexplained |= self.explained_at.is_none_or(|at| now.saturating_duration_since(at) >= SETTLE);
        }
    }

    /// La última imagen no vale: hace falta otra aunque las capas sigan igual.
    fn forget(&mut self) {
        self.print = None;
    }
}

/// Qué imagen se pide en cada vuelta y qué se aprende de ella.
#[derive(Default)]
struct Watch {
    paint: PaintWatch,
    trust: Trust,
    /// La última imagen publicada es la viva, y no una instantánea.
    live: bool,
}

impl Watch {
    /// Cómo hacer la siguiente imagen; `None` si la página no ha cambiado.
    /// `live`: se puede usar la viva.
    fn next(&mut self, print: Option<u64>, live: bool, now: Instant) -> Option<Way> {
        self.paint.wants_image(print, now).then(|| if live { self.trust.way(now) } else { Way::Snapshot })
    }

    /// Se ha publicado una instantánea.
    fn snapshot_done(&mut self, changed: bool, now: Instant) {
        self.published(false, changed, now);
    }

    /// Se ha publicado la imagen viva.
    fn live_done(&mut self, changed: bool, now: Instant) {
        if changed {
            self.trust.changed(now);
        }
        self.published(true, changed, now);
    }

    /// La viva y la instantánea de una misma página no salen idénticas: al pasar
    /// de una a otra la imagen cambia aunque no cambie la página.
    fn published(&mut self, live: bool, changed: bool, now: Instant) {
        let switched = std::mem::replace(&mut self.live, live) != live;
        self.paint.finished(changed && !switched, now);
    }

    /// No ha salido la imagen viva.
    fn live_failed(&mut self, now: Instant) {
        let verdict = self.trust.doubt(None, now);
        self.judged(verdict, false, now);
    }

    /// Compara la imagen viva con una instantánea (ver `Trust::check`).
    fn check(&mut self, shot: Blocks, live: &Blocks, changed: bool, comparable: bool, now: Instant) -> Verdict {
        let verdict = self.trust.check(shot, live, changed, comparable, now);
        self.judged(verdict, changed, now);
        verdict
    }

    fn judged(&mut self, verdict: Verdict, changed: bool, now: Instant) {
        match verdict {
            Verdict::Good => return self.published(true, changed, now),
            Verdict::Doubtful => {}
            // Sale de las mismas capas que la huella: tampoco es de fiar.
            Verdict::Bad => self.paint.suspect(now),
        }
        // Otra imagen en la vuelta siguiente, aunque las capas sigan igual.
        self.paint.forget();
    }
}

/// Si la página sigue respondiendo. La imagen viva no lo dice: macOS mueve las
/// animaciones de CSS por su cuenta aunque la página se haya colgado.
struct Pulse {
    /// Respuestas ya contadas (ver `PageHealth::answers`).
    answers: u64,
    heard_at: Instant,
    asked: bool,
}

impl Pulse {
    fn new(now: Instant) -> Self {
        Self { answers: 0, heard_at: now, asked: false }
    }

    /// ¿Hay que preguntarle ahora?
    fn wants_ping(&mut self, answers: u64, now: Instant) -> bool {
        if answers != self.answers {
            *self = Self { answers, ..Self::new(now) };
        }
        !self.asked && now.saturating_duration_since(self.heard_at) >= PING_AFTER && !std::mem::replace(&mut self.asked, true)
    }

    /// La página está dormida: su silencio no cuenta.
    fn asleep(&mut self, now: Instant) {
        (self.heard_at, self.asked) = (now, false);
    }

    fn lost(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard_at) >= PING_AFTER + SNAPSHOT_STUCK
    }
}

/// Lo que comparten la página vigente (en el hilo principal) y su reloj.
/// Cada apertura crea su propio `PageHealth` y marca `alive = false` al cerrarla:
/// así un callback rezagado de una página colgada nunca pisa la nueva.
struct PageHealth {
    alive: AtomicBool,
    /// Hay una imagen en curso en esta instancia.
    busy: AtomicBool,
    /// Imágenes fallidas seguidas.
    failures: AtomicU32,
    /// El proceso `WebContent` murió (lo avisa `WKNavigationDelegate`).
    crashed: AtomicBool,
    /// Veces que la página ha contestado: instantáneas y `ping`.
    answers: AtomicU64,
    /// La pantalla está encendida y sin bloquear. Si no, WebKit puede no
    /// actualizar las capas y sólo valen las instantáneas.
    on_screen: AtomicBool,
    counts: Arc<Counts>,
}

/// Imágenes que salieron bien, sumando todas las aperturas de la página.
#[derive(Default)]
struct Counts {
    drawn: AtomicU64,
    /// De ellas, instantáneas.
    snapshots: AtomicU64,
}

impl PageHealth {
    fn new(counts: Arc<Counts>) -> Arc<Self> {
        Arc::new(Self {
            alive: AtomicBool::new(true),
            busy: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            crashed: AtomicBool::new(false),
            answers: AtomicU64::new(0),
            on_screen: AtomicBool::new(platform::cg::session_on_screen()),
            counts,
        })
    }
}

/// Página cargada. Vive en el hilo principal.
struct Page {
    web: WebPage,
    painter: Arc<Painter>,
}

/// Comprobación pendiente de su instantánea.
struct Check {
    view: LiveView,
    /// Con `Way::Trial` se publica la instantánea, y no la viva.
    trial: bool,
    /// Las dos deberían parecerse (ver `Look`).
    comparable: bool,
}

/// Convierte las imágenes de una página en frames de su fuente.
struct Painter {
    slot: Arc<FrameSlot>,
    pool: Option<BufferPool>,
    size: (usize, usize),
    health: Arc<PageHealth>,
    terminated: OnceLock<Arc<AtomicBool>>,
    watch: Mutex<Watch>,
    /// Último frame publicado.
    last: Mutex<Option<PixelBuffer>>,
    check: Mutex<Option<Check>>,
}

/// Dibujar y comparar imágenes, fuera del hilo principal (el de la interfaz).
fn in_background(work: impl FnOnce() + Send + 'static) {
    DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::UserInitiated))
        .exec_async(move || objc2::rc::autoreleasepool(|_| work()));
}

impl Painter {
    fn alive(&self) -> bool {
        self.health.alive.load(Ordering::Acquire)
    }

    fn idle(&self) {
        self.health.busy.store(false, Ordering::Release);
    }

    /// El proceso de la página ha muerto: el reloj la vuelve a abrir.
    fn terminated(&self) -> bool {
        let terminated = self.terminated.get().is_some_and(|t| t.load(Ordering::Acquire));
        if terminated {
            self.health.crashed.store(true, Ordering::Release);
        }
        terminated
    }

    fn succeeded(&self, snapshot: bool) {
        self.health.failures.store(0, Ordering::Relaxed);
        self.health.counts.drawn.fetch_add(1, Ordering::Relaxed);
        self.health.counts.snapshots.fetch_add(u64::from(snapshot), Ordering::Relaxed);
    }

    fn is_new(&self, frame: &PixelBuffer) -> bool {
        !self.last.lock().as_ref().is_some_and(|previous| same_pixels(previous, frame, self.size))
    }

    /// Publica `frame` si no es igual que el anterior. Una página quieta da la
    /// misma imagen: el compositor no recompone ni repinta el preview por ella.
    fn publish(&self, frame: PixelBuffer) -> bool {
        let changed = self.is_new(&frame);
        if changed {
            self.show(frame);
        }
        changed
    }

    fn show(&self, frame: PixelBuffer) {
        if self.alive() {
            let mut last = self.last.lock();
            *last = Some(frame.clone());
            self.slot.publish(frame);
        }
    }

    /// Toma la imagen viva.
    fn take_live(self: &Arc<Self>, view: LiveView) {
        let this = self.clone();
        in_background(move || {
            if this.alive() {
                match this.pool.as_ref().and_then(|pool| live::draw(view, pool)) {
                    Some(frame) => {
                        this.succeeded(false);
                        let changed = this.publish(frame);
                        this.watch.lock().live_done(changed, Instant::now());
                    }
                    None => this.watch.lock().live_failed(Instant::now()),
                }
            }
            this.idle();
        });
    }

    /// Llega una instantánea (en el hilo principal), o `None` si ha fallado.
    fn snapshot_ready(self: &Arc<Self>, image: Option<Retained<CGImage>>) {
        if !self.alive() {
            return;
        }
        self.health.answers.fetch_add(1, Ordering::Release);
        let check = self.check.lock().take();
        if self.terminated() || self.pool.is_none() {
            self.idle();
            return;
        }
        let Some(image) = image else {
            self.health.failures.fetch_add(1, Ordering::Relaxed);
            self.watch.lock().paint.forget();
            self.idle();
            return;
        };
        self.succeeded(true);
        let this = self.clone();
        in_background(move || {
            let pool = this.pool.as_ref().filter(|_| this.alive());
            match pool.and_then(|pool| Some((pool, draw(&image, pool)?))) {
                Some((pool, shot)) => match check {
                    Some(check) => this.compare(shot, check, pool),
                    None => {
                        let changed = this.publish(shot);
                        this.watch.lock().snapshot_done(changed, Instant::now());
                    }
                },
                None => this.watch.lock().paint.forget(),
            }
            this.idle();
        });
    }

    /// Compara la instantánea con la imagen viva, y publica la que toque.
    fn compare(&self, shot: PixelBuffer, check: Check, pool: &BufferPool) {
        let live = live::draw(check.view, pool);
        let blocks = |frame: &PixelBuffer| Blocks::of(frame, self.size);
        if check.trial {
            if let Some(seen) = blocks(&shot) {
                let live = live.as_ref().and_then(blocks);
                self.watch.lock().trust.tried(&seen, live.as_ref(), check.comparable, Instant::now());
            }
            let changed = self.publish(shot);
            self.watch.lock().snapshot_done(changed, Instant::now());
            return;
        }
        let Some((live, seen)) = live.and_then(|live| blocks(&live).map(|seen| (live, seen))) else {
            return self.watch.lock().live_failed(Instant::now());
        };
        let Some(expected) = blocks(&shot) else { return };
        let changed = self.is_new(&live);
        let verdict = self.watch.lock().check(expected, &seen, changed, check.comparable, Instant::now());
        match verdict {
            Verdict::Good if changed => self.show(live),
            Verdict::Good | Verdict::Doubtful => {}
            Verdict::Bad => drop(self.publish(shot)),
        }
    }
}

thread_local! {
    /// Páginas abiertas, por id. Sólo se toca desde el hilo principal.
    static PAGES: RefCell<HashMap<u64, Page>> = RefCell::new(HashMap::new());
}

/// Sesión de captura de una página. Al soltarla se cierra la página.
pub struct BrowserCapture {
    id: u64,
    stop: Arc<AtomicBool>,
}

/// El primer cambio observado restablece la cadencia completa. No se
/// sobrepasan los fps configurados, incluso si son inferiores a 15.
fn snapshot_stride(fps: u64, still: Duration) -> u64 {
    let floor = match still.as_secs() {
        0 => return 1,
        1..=2 => 30,
        _ => 15,
    };
    (fps / floor).max(1)
}

impl BrowserCapture {
    /// `active`: hay alguien consumiendo frames (preview visible o emisión).
    pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let counts = Arc::new(Counts::default());
        let mut health = PageHealth::new(counts.clone());
        let (first_source, first_slot, first_health, first_stop) =
            (source.clone(), slot.clone(), health.clone(), stop.clone());
        DispatchQueue::main().exec_async(move || {
            if !first_stop.load(Ordering::Relaxed) {
                open_page(id, &first_source, first_slot, first_health);
            }
        });

        let fps = source.fps.clamp(1, 60) as u64;
        let interval = Duration::from_nanos(1_000_000_000 / fps);
        let stop_ticker = stop.clone();
        let page_source = source.clone();
        let spawned = std::thread::Builder::new().name("midulive-browser".into()).spawn(move || {
            let mut next = Instant::now();
            let mut awake = true;
            let (mut generation, mut changed_at) = (slot.generation(), next);
            let mut requested_at = Instant::now();
            let mut pulse = Pulse::new(requested_at);
            let mut screen_at = Instant::now();
            let mut recreated_at: Option<Instant> = None;
            let (mut recreate_wait, mut drawn_then) = (RECREATE_EVERY, 0);
            let profile = super::frame_timings_enabled();
            let (mut rate_since, mut rate_before) = (Instant::now(), [0, 0, slot.generation()]);
            while !stop_ticker.load(Ordering::Relaxed) {
                next += interval;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
                // Sin consumidores (ventana oculta y sin emisión) la página se duerme.
                let consuming = active.load(Ordering::Relaxed);
                if consuming != awake {
                    awake = consuming;
                    changed_at = Instant::now();
                    DispatchQueue::main().exec_async(move || set_page_awake(id, consuming));
                }
                let now = Instant::now();
                if !consuming {
                    // La espera de una instantánea sólo cuenta mientras se piden.
                    requested_at = now;
                    pulse.asleep(now);
                    continue;
                }
                if now.saturating_duration_since(screen_at) >= SCREEN_CHECK {
                    screen_at = now;
                    health.on_screen.store(platform::cg::session_on_screen(), Ordering::Relaxed);
                }
                if pulse.wants_ping(health.answers.load(Ordering::Acquire), now) {
                    let health = health.clone();
                    DispatchQueue::main().exec_async(move || ping(id, &health));
                }
                // Una página colgada no termina su instantánea ni contesta; una cuyo
                // proceso `WebContent` murió lo avisa al momento o acumula fallos. Se rehace.
                let crashed = health.crashed.load(Ordering::Acquire);
                let stuck = pulse.lost(now)
                    || (health.busy.load(Ordering::Acquire)
                        && now.saturating_duration_since(requested_at) >= SNAPSHOT_STUCK);
                let failing = u64::from(health.failures.load(Ordering::Relaxed)) >= FAILING_SECS * fps;
                let cooldown = if crashed { Duration::from_secs(2) } else { recreate_wait };
                if (crashed || stuck || failing)
                    && recreated_at.is_none_or(|t| now.saturating_duration_since(t) >= cooldown)
                {
                    let drawn_now = counts.drawn.load(Ordering::Relaxed);
                    recreate_wait = if recreated_at.is_some() && drawn_now == drawn_then {
                        (recreate_wait * 2).min(RECREATE_MAX)
                    } else {
                        RECREATE_EVERY
                    };
                    drawn_then = drawn_now;
                    recreated_at = Some(now);
                    requested_at = now;
                    pulse = Pulse::new(now);
                    let why = if crashed {
                        "cerró su proceso web"
                    } else if stuck {
                        "no responde"
                    } else {
                        "dejó de dibujarse"
                    };
                    log::warn!("La fuente de navegador de {} {why}: se vuelve a abrir", host_of(&page_source.url));
                    health.alive.store(false, Ordering::Release);
                    let fresh = PageHealth::new(counts.clone());
                    health = fresh.clone();
                    let (source, slot, stop) = (page_source.clone(), slot.clone(), stop_ticker.clone());
                    DispatchQueue::main().exec_async(move || {
                        if stop.load(Ordering::Relaxed) {
                            close_page(id);
                            return;
                        }
                        close_page(id);
                        open_page(id, &source, slot, fresh);
                    });
                    continue;
                }
                if profile && now.saturating_duration_since(rate_since) >= Duration::from_secs(5) {
                    let totals = [
                        counts.drawn.load(Ordering::Relaxed),
                        counts.snapshots.load(Ordering::Relaxed),
                        slot.generation(),
                    ];
                    let secs = now.saturating_duration_since(rate_since).as_secs_f64();
                    let [drawn, snapshots, shown] =
                        std::array::from_fn(|i| totals[i].saturating_sub(rate_before[i]) as f64 / secs);
                    log::info!(
                        "navegador {}: {drawn:.1} imágenes/s ({snapshots:.1} instantáneas), {shown:.1} distintas (pedidas a {fps})",
                        host_of(&page_source.url),
                    );
                    (rate_since, rate_before) = (now, totals);
                }
                if page_source.adaptive_fps {
                    let current = slot.generation();
                    if current != generation || health.failures.load(Ordering::Relaxed) != 0 {
                        (generation, changed_at) = (current, now);
                    }
                    let stride = snapshot_stride(fps, now.saturating_duration_since(changed_at));
                    if stride > 1 && now.saturating_duration_since(requested_at) + interval / 4 < interval * stride as u32 {
                        continue;
                    }
                }
                // Una imagen en curso como mucho; sin consumidores, ninguna.
                if health.busy.swap(true, Ordering::AcqRel) {
                    continue;
                }
                requested_at = now;
                let health = health.clone();
                DispatchQueue::main().exec_async(move || take_image(id, &health));
            }
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo crear el hilo de la fuente de navegador: {e}");
        }
        Self { id, stop }
    }
}

impl Drop for BrowserCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let id = self.id;
        DispatchQueue::main().exec_async(move || close_page(id));
    }
}

/// Sólo el servidor de una URL: las de los overlays llevan su clave en la ruta
/// o en los parámetros, y el registro no debe guardarla.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)) { host } else { "" }
}

/// JavaScript que añade `css` a la página como hoja de estilos.
fn css_script(css: &str) -> String {
    let literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{var s=document.createElement('style');s.textContent={literal};\
         (document.head||document.documentElement).appendChild(s);}})();"
    )
}

fn open_page(id: u64, source: &BrowserSource, slot: Arc<FrameSlot>, health: Arc<PageHealth>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(url) = source.resolved_url() else { return };
    let (w, h) = (source.width.clamp(16, 4096) as f64, source.height.clamp(16, 4096) as f64);
    let size = (w as usize, h as usize);
    let script = (!source.css.trim().is_empty()).then(|| css_script(&source.css));
    let painter = Arc::new(Painter {
        slot,
        pool: BufferPool::new(size.0 as u32, size.1 as u32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709),
        size,
        health,
        terminated: OnceLock::new(),
        watch: Mutex::default(),
        last: Mutex::default(),
        check: Mutex::default(),
    });
    // WebKit conserva el bloque hasta terminar la instantánea, incluso si se cierra la página.
    let snapshots = painter.clone();
    let web = WebPage::open(mtm, (w, h), script.as_deref(), move |image| snapshots.snapshot_ready(image));
    let _ = painter.terminated.set(web.terminated_flag());
    if !web.load(&url) {
        log::warn!("URL no válida en una fuente de navegador");
    }
    PAGES.with(|pages| pages.borrow_mut().insert(id, Page { web, painter }));
}

fn set_page_awake(id: u64, awake: bool) {
    PAGES.with(|pages| {
        if let Some(page) = pages.borrow().get(&id) {
            page.web.set_awake(awake);
            let mut watch = page.painter.watch.lock();
            watch.paint.forget();
            watch.trust.asleep(Instant::now());
        }
    });
}

fn close_page(id: u64) {
    let removed = PAGES.with(|pages| pages.borrow_mut().remove(&id));
    if let Some(page) = removed {
        page.painter.health.alive.store(false, Ordering::Release);
        page.web.close();
    }
}

/// Pregunta a la página si responde (ver `Pulse`).
fn ping(id: u64, health: &Arc<PageHealth>) {
    PAGES.with(|pages| {
        if let Some(page) = pages.borrow().get(&id).filter(|page| Arc::ptr_eq(&page.painter.health, health)) {
            let health = health.clone();
            page.web.ping(move || _ = health.answers.fetch_add(1, Ordering::Release));
        }
    });
}

/// Toma otra imagen de la página si puede haber cambiado desde la última.
fn take_image(id: u64, health: &Arc<PageHealth>) {
    PAGES.with(|pages| {
        let pages = pages.borrow();
        // La página puede ser ya otra que la que lo pidió.
        let current = |page: &&Page| Arc::ptr_eq(&page.painter.health, health) && !page.painter.terminated();
        let Some(Page { web, painter }) = pages.get(&id).filter(current) else {
            health.busy.store(false, Ordering::Release);
            return;
        };
        let (look, now) = (web.look(), Instant::now());
        let on_screen = health.on_screen.load(Ordering::Relaxed);
        if on_screen
            && look.live.is_some()
            && let Some(mtm) = MainThreadMarker::new()
        {
            live::find_out(mtm);
        }
        let view = look.live.filter(|_| on_screen && live::supported());
        let mut watch = painter.watch.lock();
        if !on_screen {
            watch.trust.asleep(now);
        }
        let way = watch.next(look.print, view.is_some(), now);
        drop(watch);
        match (way, view) {
            (None, _) => painter.idle(),
            (Some(Way::Live), Some(view)) => painter.take_live(view),
            (Some(way), view) => {
                *painter.check.lock() = view
                    .filter(|_| way != Way::Snapshot)
                    .map(|view| Check { view, trial: way == Way::Trial, comparable: look.comparable });
                web.snapshot();
            }
        }
    });
}

/// Vuelca la instantánea en un buffer BGRA premultiplicado con IOSurface.
fn draw(cg: &CGImage, pool: &BufferPool) -> Option<PixelBuffer> {
    let mut buffer = pool.next_mut()?;
    // WebKit entrega sRGB: en un contexto sRGB se copia sin convertir el color
    // (con DeviceRGB, CoreGraphics convertía cada píxel para dar lo mismo).
    // Copia (sin mezclar): la instantánea cubre todo el buffer, así que no
    // hace falta borrar antes lo que quedara del frame anterior del pool.
    let color_space = platform::cg::srgb()?;
    buffer.draw_image(cg, &color_space).then(|| buffer.into_shared())
}

/// ¿Los dos buffers (BGRA del mismo pool) tienen los mismos píxeles?
fn same_pixels(a: &PixelBuffer, b: &PixelBuffer, (w, h): (usize, usize)) -> bool {
    if a == b {
        return true;
    }
    let (Some(lock_a), Some(lock_b)) = (a.lock_read(), b.lock_read()) else { return false };
    let (Some(pa), Some(pb)) = (lock_a.plane(0), lock_b.plane(0)) else { return false };
    let row = w * 4;
    pa.stride >= row
        && pb.stride >= row
        && (0..h).all(|y| {
            let (ra, rb) = (pa.row(y, row), pb.row(y, row));
            ra.len() == row && ra == rb
        })
}

#[cfg(test)]
mod tests {
    use super::live::tests::picture;
    use super::{DISTRUST, DISTRUST_MAX, Duration, Instant, PaintWatch, Pulse, RECHECK, Verdict, Watch, Way, css_script, host_of};

    /// Página simulada a 30 fps: `tick` hace lo que el reloj y el hilo principal.
    struct Page {
        watch: PaintWatch,
        now: Instant,
        shown: u32,
        taken: u32,
    }

    impl Page {
        fn new() -> Self {
            Self { watch: PaintWatch::default(), now: Instant::now(), shown: 0, taken: 0 }
        }

        /// Una vuelta con las capas en `print` y la página enseñando `image`.
        /// Devuelve si lo publicado está al día.
        fn tick(&mut self, print: Option<u64>, image: u32) -> bool {
            self.now += Duration::from_millis(33);
            if self.watch.wants_image(print, self.now) {
                self.taken += 1;
                self.watch.finished(image != self.shown, self.now);
                self.shown = image;
            }
            self.shown == image
        }

        /// Instantáneas en `secs` segundos con todo quieto.
        fn idle(&mut self, print: Option<u64>, image: u32, secs: u32) -> u32 {
            let before = self.taken;
            for _ in 0..secs * 30 {
                self.tick(print, image);
            }
            self.taken - before
        }
    }

    #[test]
    fn a_still_page_is_only_rechecked() {
        let mut page = Page::new();
        assert!(page.tick(Some(1), 1));
        page.idle(Some(1), 1, 1);
        let checks = page.idle(Some(1), 1, 20);
        assert!((15..=20).contains(&checks), "{checks} instantáneas en 20 s");
        // Sin huella (animación, vídeo, capas desconocidas) se piden todas.
        assert_eq!(page.idle(None, 1, 2), 60);
    }

    #[test]
    fn every_change_shown_by_the_layers_is_published_at_once() {
        let mut page = Page::new();
        page.idle(Some(1), 1, 3);
        for change in 2..40 {
            assert!(page.tick(Some(change.into()), change), "cambio {change}");
            page.idle(Some(change.into()), change, change % 3);
        }
        assert!(page.watch.distrust.is_zero(), "las capas lo explican todo");
        // Un reloj: el cambio y unas pocas más para ver si sigue algo.
        let before = page.taken;
        for second in 100..110 {
            page.idle(Some(second.into()), second, 1);
        }
        let per_second = (page.taken - before) / 10;
        assert!((2..=5).contains(&per_second), "{per_second} por segundo");
    }

    /// La página puede pintarse justo antes de que WebKit actualice sus capas.
    #[test]
    fn a_change_that_reaches_the_layers_late_is_not_suspicious() {
        let mut page = Page::new();
        page.idle(Some(1), 1, 1);
        while !page.tick(Some(1), 2) {}
        page.tick(Some(2), 2);
        page.idle(Some(2), 2, 5);
        assert!(page.watch.distrust.is_zero());
    }

    #[test]
    fn changes_hidden_from_the_layers_bring_back_every_snapshot() {
        let mut page = Page::new();
        page.idle(Some(1), 1, 2);
        // La primera se ve en la comprobación siguiente.
        let start = page.now;
        while !page.tick(Some(1), 2) {}
        assert!(page.now - start <= RECHECK + Duration::from_millis(67));
        // Desde ahí, al momento y durante todo el tiempo que siga pasando.
        for second in 0..2 * DISTRUST_MAX.as_secs() as u32 {
            for _ in 0..30 {
                assert!(page.tick(Some(1), 3 + second), "segundo {second}");
            }
        }
        assert_eq!(page.watch.distrust, DISTRUST_MAX);
        // Cuando las capas vuelven a contarlo todo, se vuelve a ahorrar.
        page.idle(Some(2), 9, DISTRUST_MAX.as_secs() as u32 + 1);
        assert!(page.idle(Some(2), 9, 10) <= 11);
    }

    /// Una animación que no está en las capas se ve entera si empieza con un
    /// cambio que sí lo está (lo normal: aparece algo y se mueve).
    #[test]
    fn a_hidden_animation_after_a_visible_change_is_not_frozen() {
        let mut page = Page::new();
        page.idle(Some(1), 1, 3);
        for step in 0..60 {
            assert!(page.tick(Some(2), 10 + step), "paso {step}");
        }
        page.idle(Some(2), 69, 1);
        assert_eq!(page.watch.distrust, DISTRUST);
    }

    #[test]
    fn a_failed_snapshot_is_asked_again() {
        let mut page = Page::new();
        page.idle(Some(1), 1, 3);
        page.watch.forget();
        assert!(page.watch.wants_image(Some(1), page.now));
    }

    /// Página a 30 fps con la imagen viva disponible. Las imágenes son tonos.
    struct LivePage {
        watch: Watch,
        now: Instant,
        /// El tono publicado y si es la viva, que nunca sale idéntica a la instantánea.
        shown: (u8, bool),
        snapshots: u32,
        /// Vueltas en las que lo publicado no era lo que enseña la página.
        wrong: u32,
    }

    impl LivePage {
        fn new() -> Self {
            Self { watch: Watch::default(), now: Instant::now(), shown: (0, false), snapshots: 0, wrong: 0 }
        }

        fn show(&mut self, shade: u8, live: bool) -> bool {
            std::mem::replace(&mut self.shown, (shade, live)) != (shade, live)
        }

        /// Una vuelta, como `take_image` y `Painter`: la página enseña `page` y
        /// macOS tiene compuesto `live` (`None`: no dibuja nada).
        fn tick(&mut self, print: Option<u64>, page: u8, live: Option<u8>) {
            self.now += Duration::from_millis(33);
            let (way, now) = (self.watch.next(print, true, self.now), self.now);
            self.snapshots += u32::from(way.is_some_and(|way| way != Way::Live));
            match (way, live) {
                (None, _) => {}
                (Some(Way::Snapshot | Way::Trial), _) => {
                    if way == Some(Way::Trial) {
                        self.watch.trust.tried(&picture(page), live.map(picture).as_ref(), print.is_some(), now);
                    }
                    let changed = self.show(page, false);
                    self.watch.snapshot_done(changed, now);
                }
                (Some(_), None) => self.watch.live_failed(now),
                (Some(Way::Live), Some(live)) => {
                    let changed = self.show(live, true);
                    self.watch.live_done(changed, now);
                }
                (Some(Way::Check), Some(live)) => {
                    let changed = (live, true) != self.shown;
                    match self.watch.check(picture(page), &picture(live), changed, print.is_some(), now) {
                        Verdict::Good => drop(self.show(live, true)),
                        Verdict::Doubtful => {}
                        Verdict::Bad => drop(self.show(page, false)),
                    }
                }
            }
            self.wrong += u32::from(self.shown.0 != page);
        }

        /// `secs` segundos con lo que dé `page` en cada vuelta: huella, página y
        /// lo compuesto. Devuelve (vueltas mal, instantáneas).
        fn run(&mut self, secs: u32, page: impl Fn(u32) -> (Option<u64>, u8, Option<u8>)) -> (u32, u32) {
            (self.wrong, self.snapshots) = (0, 0);
            for turn in 0..secs * 30 {
                let (print, page, live) = page(turn);
                self.tick(print, page, live);
            }
            (self.wrong, self.snapshots)
        }
    }

    #[test]
    fn a_healthy_live_image_needs_no_snapshots_while_it_moves() {
        let mut page = LivePage::new();
        // Animada: una para empezar y ninguna más, sin perder un solo cambio.
        let moving = |turn: u32| (None, 50 + (turn % 100) as u8, Some(50 + (turn % 100) as u8));
        assert_eq!(page.run(60, moving), (0, 1));
        // Quieta, o animada sin que se note: una por segundo para comprobarla.
        for print in [Some(1), None] {
            let (wrong, snapshots) = page.run(20, |_| (print, 90, Some(90)));
            assert_eq!(wrong, 0);
            assert!((18..=20).contains(&snapshots), "{snapshots} en 20 s");
        }
        // Un reloj, y un cambio que macOS compone una vuelta después que WebKit.
        let clock = |turn: u32| (Some(u64::from(turn / 30)), 100 + (turn / 30) as u8, Some(100 + (turn / 30) as u8));
        assert_eq!(page.run(60, clock).0, 0);
        let late = |turn: u32| (Some(500 + u64::from(turn / 40)), 100 + (turn / 40) as u8, Some(100 + (turn.saturating_sub(1) / 40) as u8));
        let (wrong, _) = page.run(60, late);
        assert!(wrong <= 60 * 30 / 40, "{wrong} vueltas tarde");
        assert!(page.watch.paint.distrust.is_zero(), "la huella lo explica todo");
        assert_eq!(page.watch.next(None, true, page.now), Some(Way::Live), "sigue valiendo");
    }

    /// Pasar de las instantáneas a la viva, o al revés, cambia la imagen sin que
    /// cambie la página: no es motivo para mirarla en cada vuelta.
    #[test]
    fn switching_ways_on_a_still_page_is_not_suspicious() {
        let mut page = LivePage::new();
        let still = |_: u32| (Some(1), 90, Some(90));
        for turn in 0..6 {
            // La pantalla se apaga o se bloquea un rato.
            for _ in 0..60 {
                page.watch.trust.asleep(page.now);
                page.tick(Some(1), 90, Some(90));
            }
            assert_eq!(page.shown, (90, false), "vez {turn}");
            let (wrong, snapshots) = page.run(5, still);
            assert_eq!((page.shown, wrong), ((90, true), 0), "vez {turn}");
            assert!(snapshots <= 6, "vez {turn}: {snapshots} en 5 s");
            assert!(page.watch.paint.distrust.is_zero(), "vez {turn}");
        }
    }

    /// Lo mismo que se vería si macOS dejara de actualizar las capas, no
    /// dibujara nada o las dibujara vacías: enseguida se vuelve a las
    /// instantáneas y ya no se nota.
    #[test]
    fn a_broken_live_image_is_replaced_by_snapshots() {
        let shade = |turn: u32| 100 + (turn / 15 % 100) as u8;
        type Broken = fn(u32, u8) -> (Option<u64>, Option<u8>);
        let broken: [(&str, Broken, u32); 5] = [
            ("congelada", |_, _| (Some(1), Some(100)), 40),
            ("congelada y animada", |_, _| (None, Some(100)), 40),
            ("no dibuja", |_, _| (Some(1), None), 40),
            ("no dibuja y animada", |_, _| (None, None), 3),
            ("vacía", |turn, _| (Some(u64::from(turn / 15)), Some(0)), 40),
        ];
        // Vacía desde el principio: no llega a publicarse.
        assert_eq!(LivePage::new().run(20, |_| (Some(1), 200, Some(0))).0, 1);
        for (what, live, most) in broken {
            let mut page = LivePage::new();
            page.run(5, |_| (Some(1), 100, Some(100)));
            let (wrong, _) = page.run(9, |turn| {
                let (print, live) = live(turn, shade(turn));
                (print, shade(turn), live)
            });
            assert!(wrong <= most, "{what}: {wrong} vueltas mal al principio");
            // En una hora sólo se vuelve a probar de vez en cuando, y nunca se publica.
            let (wrong, _) = page.run(3600, |turn| {
                let (print, live) = live(turn, shade(turn));
                (print, shade(turn), live)
            });
            assert_eq!(wrong, 0, "{what}: después");
            // Cuando vuelve a valer, se usa otra vez.
            page.run(301, |turn| (None, shade(turn), Some(shade(turn))));
            let (wrong, snapshots) = page.run(20, |turn| (None, shade(turn), Some(shade(turn))));
            assert!(wrong == 0 && snapshots <= 1, "{what}: {wrong} mal y {snapshots} instantáneas al recuperarse");
        }
    }

    /// La imagen viva se toma algo después que la instantánea. Si la página se mueve
    /// deprisa (más aún en un Mac lento) no se parecen, y no por eso está mal.
    #[test]
    fn a_page_that_moves_fast_is_not_a_failure() {
        let shade = |turn: u32| [40, 120, 200][turn as usize % 3];
        let moving = |turn: u32| (Some(u64::from(turn)), shade(turn), Some(shade(turn + 1)));
        let mut page = LivePage::new();
        let (_, snapshots) = page.run(60, moving);
        assert!(snapshots <= 2, "{snapshots} instantáneas al empezar");
        // También vuelve a usarse así después de un fallo.
        page.run(5, |_| (Some(1), 200, Some(0)));
        assert!(page.watch.trust.way(page.now) == Way::Snapshot, "en blanco no vale");
        page.run(30, moving);
        let (_, snapshots) = page.run(60, moving);
        assert_eq!(snapshots, 0);
    }

    /// La instantánea no lleva los fundidos de CSS: que las dos no se parezcan
    /// en plena animación no es motivo para dejar la buena.
    #[test]
    fn a_fade_missing_from_the_snapshots_is_not_a_failure() {
        let mut page = LivePage::new();
        for turn in 0..60 * 30u32 {
            // Un fundido cada 4 s que se queda 2 s apagado del todo.
            let live = 200u8.saturating_sub((turn % 120 * 4).min(200) as u8);
            page.tick(None, 200, Some(live));
            assert_eq!(page.shown, (live, true), "vuelta {turn}");
        }
    }

    /// Una página colgada con una animación de CSS sigue dando imágenes vivas.
    #[test]
    fn a_page_that_stops_answering_is_noticed_behind_its_animations() {
        let mut now = Instant::now();
        let mut pulse = Pulse::new(now);
        // Contesta a cada pregunta una vuelta después. Devuelve cuántas hubo.
        let mut run = |secs: u32, answers: bool, awake: bool| {
            let (mut total, mut pending, mut pings) = (pulse.answers, false, 0);
            for turn in 0..secs * 30 {
                now += Duration::from_millis(33);
                if !awake {
                    pulse.asleep(now);
                    continue;
                }
                total += u64::from(answers && std::mem::take(&mut pending));
                if pulse.wants_ping(total, now) {
                    (pending, pings) = (true, pings + 1);
                }
                if pulse.lost(now) {
                    return Err(turn / 30);
                }
            }
            Ok(pings)
        };
        assert!((28..=30).contains(&run(60, true, true).unwrap()), "una cada 2 s");
        // Dormida no contesta, y al despertar tiene tiempo de hacerlo.
        assert_eq!(run(1, false, true), Ok(0));
        assert_eq!(run(600, false, false), Ok(0));
        assert_eq!(run(6, true, true), Ok(2));
        // Colgada: se nota en unos segundos, con una sola pregunta.
        assert!(matches!(run(60, false, true), Err(4..=7)));
    }

    #[test]
    fn logs_never_keep_an_overlay_key() {
        assert_eq!(host_of("https://streamlabs.com/alert-box/v3/SECRET?x=1"), "streamlabs.com");
        assert_eq!(host_of("https://a:secret@overlay.test/a"), "overlay.test");
        assert_eq!(host_of("file:///Users/me/chat.html"), "");
        assert_eq!(host_of("localhost:3000/overlay#k"), "localhost:3000");
    }

    #[test]
    fn css_is_escaped_as_a_js_string() {
        let js = css_script("body { content: \"</style>\" }\n");
        assert!(js.contains(r#"s.textContent="body { content: \"</style>\" }\n""#), "{js}");
    }
}


#[test]
fn idle_browser_preserves_low_rates_and_returns_to_full_speed_on_change() {
    assert_eq!(snapshot_stride(60, Duration::from_secs(4)), 4);
    assert_eq!(snapshot_stride(60, Duration::from_secs(2)), 2);
    assert_eq!(snapshot_stride(30, Duration::from_secs(4)), 2);
    assert_eq!(snapshot_stride(10, Duration::from_secs(4)), 1);
    assert_eq!(snapshot_stride(60, Duration::ZERO), 1);
}
