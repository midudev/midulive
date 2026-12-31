//! La página tal y como la tiene compuesta macOS (`LiveView`), en lugar de una
//! instantánea. Para cada instantánea WebKit repinta la página entera: animada,
//! gasta unas diez veces más, no llega a 60 por segundo y no enseña lo que
//! anima el sistema (los fundidos de CSS salen de golpe).
//!
//! La función que la dibuja es privada, así que no se da nada por hecho: antes
//! de usarla se prueba con una página de colores conocidos (`find_out`) y, cada
//! vez que una página deja de cambiar, su imagen se comprueba con una
//! instantánea (`Trust`). Ante la duda se vuelve a las instantáneas.

use super::in_background;
use crate::engine::sys::{BufferPool, ColorMatrix, PixelBuffer};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_core_video::kCVPixelFormatType_32BGRA;
use platform::web::{LiveView, WebPage};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// Una imagen que no cambia se comprueba, como mucho, con esta frecuencia.
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// Dudas seguidas que hacen falta para dejar de usarla: la página puede cambiar
/// justo entre las dos imágenes que se comparan.
const DOUBTS: u32 = 2;
/// Lo que se está sin usarla cuando no vale; el doble cada vez, hasta `WAIT_MAX`.
const WAIT: Duration = Duration::from_secs(10);
const WAIT_MAX: Duration = Duration::from_secs(300);
/// Al despertar la página o la pantalla, WebKit tarda en volver a pintar las capas.
const AFTER_WAKING: Duration = Duration::from_millis(500);

/// Cómo se hace la siguiente imagen de una página.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// Una instantánea.
    Snapshot,
    Live,
    /// La viva, y una instantánea para comprobarla.
    Check,
    /// Una instantánea, y la viva para ver si ya vuelve a valer.
    Trial,
}

/// Si la imagen viva de una página vale.
#[derive(Default)]
pub struct Trust {
    /// Último cambio de la imagen viva.
    changed_at: Option<Instant>,
    /// Última vez que se pidió comprobarla.
    checked_at: Option<Instant>,
    /// Instantánea hecha desde que la imagen viva no cambia.
    reference: Option<Blocks>,
    /// La imagen viva la última vez que no se parecía a la instantánea.
    unlike: Option<Blocks>,
    doubts: u32,
    wait: Duration,
    /// Hasta entonces, sólo instantáneas.
    until: Option<Instant>,
    /// Dejó de valer: antes de volver no puede ser la misma imagen de entonces
    /// (`stuck`), que estaría congelada, y tiene que parecerse a una instantánea.
    failed: bool,
    stuck: Option<Blocks>,
}

impl Trust {
    pub fn way(&mut self, now: Instant) -> Way {
        let long_ago = |at: Option<Instant>| at.is_none_or(|at| now.saturating_duration_since(at) >= CHECK_EVERY);
        if self.until.is_some_and(|until| now < until) {
            Way::Snapshot
        } else if self.failed {
            Way::Trial
        } else if long_ago(self.changed_at) && long_ago(self.checked_at) {
            self.checked_at = Some(now);
            Way::Check
        } else {
            Way::Live
        }
    }

    /// La página o la pantalla están dormidas.
    pub fn asleep(&mut self, now: Instant) {
        self.start_over();
        self.until = self.until.max(Some(now + AFTER_WAKING));
    }

    /// La imagen viva es otra.
    pub fn changed(&mut self, now: Instant) {
        self.start_over();
        self.changed_at = Some(now);
    }

    fn start_over(&mut self) {
        (self.changed_at, self.checked_at, self.reference, self.unlike, self.doubts) = (None, None, None, None, 0);
    }

    /// No se parecen, pero quizá sólo porque la página se mueve y la viva se toma
    /// algo después. En ese caso también cambia de una vez a la siguiente.
    fn moves(&mut self, live: &Blocks) -> bool {
        self.unlike.replace(live.clone()).is_some_and(|before| before != *live)
    }

    /// Compara la imagen viva con una instantánea. `changed`: la viva es otra
    /// que la anterior. `comparable`: las dos deberían parecerse (ver `Look`).
    pub fn check(&mut self, shot: Blocks, live: &Blocks, changed: bool, comparable: bool, now: Instant) -> Verdict {
        let unlike = comparable && !shot.alike(live);
        if unlike && !self.moves(live) {
            return self.doubt(Some(live), now);
        }
        if changed || unlike {
            self.changed(now);
            return Verdict::Good;
        }
        // Si la página cambia y la imagen viva no, se ha quedado congelada.
        if self.reference.as_ref().is_some_and(|reference| *reference != shot) {
            return self.doubt(Some(live), now);
        }
        self.reference.get_or_insert(shot);
        (self.unlike, self.doubts) = (None, 0);
        Verdict::Good
    }

    /// Algo no cuadra en la imagen viva (`None`: no se ha podido dibujar).
    pub fn doubt(&mut self, live: Option<&Blocks>, now: Instant) -> Verdict {
        self.doubts += 1;
        self.checked_at = None;
        if self.doubts < DOUBTS {
            return Verdict::Doubtful;
        }
        if self.wait.is_zero() {
            log::info!("La imagen viva de una fuente de navegador no vale: se usan instantáneas");
        }
        self.reject(live, now);
        Verdict::Bad
    }

    fn reject(&mut self, live: Option<&Blocks>, now: Instant) {
        self.start_over();
        self.wait = (self.wait * 2).clamp(WAIT, WAIT_MAX);
        (self.until, self.failed, self.stuck) = (Some(now + self.wait), true, live.cloned());
    }

    /// Resultado de `Way::Trial`.
    pub fn tried(&mut self, shot: &Blocks, live: Option<&Blocks>, comparable: bool, now: Instant) {
        let first = self.unlike.is_none();
        match live.filter(|live| Some(*live) != self.stuck.as_ref()) {
            Some(live) if !comparable || shot.alike(live) || self.moves(live) => {
                (self.failed, self.stuck, self.unlike) = (false, None, None);
            }
            // Se vuelve a probar en la siguiente, por si se mueve.
            Some(_) if first => {}
            _ => self.reject(live, now),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Good,
    /// Hay que volver a comprobarla ya.
    Doubtful,
    Bad,
}

/// Lado de los cuadros, en píxeles.
const SIDE: usize = 8;
/// Por debajo de esto no se ve nada, ni se nota la diferencia.
const FAINT: u8 = 12;

/// Color medio (BGRA) de cada cuadro de la imagen.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Blocks(Vec<[u8; 4]>);

impl Blocks {
    pub fn of(frame: &PixelBuffer, (w, h): (usize, usize)) -> Option<Self> {
        let lock = frame.lock_read()?;
        let plane = lock.plane(0).filter(|plane| plane.stride >= w * 4)?;
        let mut blocks = Vec::with_capacity(w.div_ceil(SIDE) * h.div_ceil(SIDE));
        // Primero se suman las filas de cada franja: el compilador lo hace con SIMD y
        // cuesta varias veces menos que ir cuadro a cuadro.
        let mut columns = vec![0u16; w * 4];
        for top in (0..h).step_by(SIDE) {
            let rows = top..(top + SIDE).min(h);
            let height = rows.len();
            columns.fill(0);
            for y in rows {
                for (sum, value) in columns.iter_mut().zip(plane.row(y, w * 4)) {
                    *sum += u16::from(*value);
                }
            }
            blocks.extend(columns.chunks(SIDE * 4).map(|block| {
                let mut sums = [0u32; 4];
                for pixel in block.as_chunks::<4>().0 {
                    for (sum, value) in sums.iter_mut().zip(pixel) {
                        *sum += u32::from(*value);
                    }
                }
                let pixels = (block.len() / 4 * height) as u32;
                sums.map(|sum| (sum / pixels) as u8)
            }));
        }
        Some(Self(blocks))
    }

    /// Coinciden, más o menos, en al menos la mitad de lo que se ve. Más no se
    /// puede pedir: las instantáneas no llevan los cristales (`backdrop-filter`)
    /// y las sombras y los desenfoques no salen exactamente iguales.
    fn alike(&self, other: &Self) -> bool {
        let (mut seen, mut equal) = (0usize, 0usize);
        for (a, b) in self.0.iter().zip(&other.0) {
            let most = a.iter().chain(b).fold(0, |most, value| most.max(*value));
            if most > FAINT {
                let apart = a.iter().zip(b).fold(0, |apart, (a, b)| apart.max(a.abs_diff(*b)));
                seen += 1;
                equal += usize::from(apart <= FAINT.max(most / 3));
            }
        }
        self.0.len() == other.0.len() && equal * 2 >= seen
    }
}

/// Dibuja la imagen viva en un buffer del pool. `None` si no sale.
pub fn draw(view: LiveView, pool: &BufferPool) -> Option<PixelBuffer> {
    let mut buffer = pool.next_mut()?;
    view.draw(&mut buffer).then(|| buffer.into_shared())
}

const UNKNOWN: u8 = 0;
const TESTING: u8 = 1;
const WORKS: u8 = 2;
const FAILS: u8 = 3;
/// Si la imagen viva sale bien en este Mac con este macOS.
static SUPPORT: AtomicU8 = AtomicU8::new(UNKNOWN);

pub fn supported() -> bool {
    SUPPORT.load(Ordering::Relaxed) == WORKS
}

/// Una capa normal, una medio transparente y otra aparte: posición, color
/// exacto y transparencia. Abajo a la derecha no hay nada.
const TEST_PAGE: &str = "<body style='margin:0'><style>div{position:absolute;width:32px;height:32px}</style>\
    <div style='background:rgb(255,0,0)'></div>\
    <div style='left:32px;background:rgb(0,200,0);opacity:.5;will-change:opacity'></div>\
    <div style='top:32px;background:rgb(0,64,255);will-change:transform'></div>";
const TEST_SIDE: usize = 64;
/// BGRA premultiplicado: arriba a la izquierda y a la derecha, y lo mismo abajo.
const TEST_COLORS: [[u8; 4]; 4] = [[0, 0, 255, 255], [0, 100, 0, 128], [255, 64, 0, 255], [0; 4]];
const TEST_EVERY: Duration = Duration::from_millis(50);
/// Lo que se espera a que la página de prueba salga bien.
const TEST_FOR: Duration = Duration::from_secs(10);

fn passes_test(blocks: &Blocks) -> bool {
    let columns = TEST_SIDE / SIDE;
    blocks.0.len() == columns * columns
        && blocks.0.iter().enumerate().all(|(ix, block)| {
            let (right, below) = (ix % columns >= columns / 2, ix / columns >= columns / 2);
            let expected = TEST_COLORS[usize::from(below) * 2 + usize::from(right)];
            block.iter().zip(expected).all(|(value, expected)| value.abs_diff(expected) <= 3)
        })
}

thread_local! {
    /// La página de prueba, mientras dura. Sólo en el hilo principal.
    static TEST: RefCell<Option<WebPage>> = const { RefCell::new(None) };
}

/// La primera vez, averigua si la imagen viva sale bien en este Mac. Mientras
/// tanto `supported` es falso.
pub fn find_out(mtm: MainThreadMarker) {
    if SUPPORT.compare_exchange(UNKNOWN, TESTING, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let side = TEST_SIDE as u32;
    // Para descartarla al diagnosticar un problema (ver docs/DEVELOPMENT.md).
    let allowed = std::env::var_os("MIDULIVE_BROWSER_SNAPSHOTS").is_none();
    let pool = allowed.then(|| BufferPool::new(side, side, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709));
    let Some(pool) = pool.flatten() else {
        SUPPORT.store(FAILS, Ordering::Relaxed);
        return;
    };
    let web = WebPage::open(mtm, (TEST_SIDE as f64, TEST_SIDE as f64), None, |_| {});
    web.load(&format!("data:text/html,{}", crate::twitch::http::encode(TEST_PAGE)));
    TEST.with(|test| *test.borrow_mut() = Some(web));
    look_at_test(Arc::new(pool), Instant::now());
}

fn look_at_test(pool: Arc<BufferPool>, since: Instant) {
    let view = TEST.with(|test| test.borrow().as_ref().and_then(|web| web.look().live));
    in_background(move || {
        let blocks = view.and_then(|view| Blocks::of(&draw(view, &pool)?, (TEST_SIDE, TEST_SIDE)));
        let result = if blocks.as_ref().is_some_and(passes_test) {
            log::info!("Fuentes de navegador: imagen viva comprobada en {} ms", since.elapsed().as_millis());
            WORKS
        } else if since.elapsed() < TEST_FOR {
            if let Ok(next) = DispatchTime::try_from(TEST_EVERY) {
                let _ = DispatchQueue::main().after(next, move || look_at_test(pool, since));
            }
            return;
        } else if platform::cg::session_on_screen() {
            log::info!("Fuentes de navegador: la imagen viva no sale bien en este Mac; se usan instantáneas ({blocks:?})");
            FAILS
        } else {
            // Con la pantalla apagada o bloqueada no se puede saber.
            UNKNOWN
        };
        SUPPORT.store(result, Ordering::Relaxed);
        DispatchQueue::main().exec_async(|| drop(TEST.with(|test| test.borrow_mut().take())));
    });
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Una imagen de 80×80 con ese tono en la mitad de arriba.
    pub fn picture(shade: u8) -> Blocks {
        Blocks((0..100).map(|ix| [if ix < 50 { shade } else { 0 }; 4]).collect())
    }

    fn frame((w, h): (usize, usize), pixel: impl Fn(usize, usize) -> [u8; 4]) -> PixelBuffer {
        let pool = BufferPool::new(w as u32, h as u32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap();
        let mut buffer = pool.next_mut().unwrap();
        {
            let mut lock = buffer.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            for y in 0..h {
                for x in 0..w {
                    plane.data[y * plane.stride + x * 4..][..4].copy_from_slice(&pixel(x, y));
                }
            }
        }
        buffer.into_shared()
    }

    #[test]
    fn blocks_average_every_pixel_once() {
        // 20×12: la última columna y la última fila de cuadros van a medias.
        let blocks = Blocks::of(&frame((20, 12), |x, y| [x as u8, y as u8, if x < 4 { 200 } else { 0 }, 255]), (20, 12));
        assert_eq!(blocks.unwrap().0, [
            [3, 3, 100, 255], [11, 3, 0, 255], [17, 3, 0, 255],
            [3, 9, 100, 255], [11, 9, 0, 255], [17, 9, 0, 255],
        ]);
    }

    #[test]
    fn pictures_are_alike_despite_shadows_but_not_if_something_is_missing() {
        let text = picture(200);
        assert!(text.alike(&text));
        assert!(picture(120).alike(&picture(90)), "una sombra algo distinta");
        assert!(!text.alike(&picture(0)), "en blanco");
        assert!(!picture(14).alike(&picture(0)), "en blanco, y era muy tenue");
        assert!(picture(8).alike(&picture(0)), "no se ve ninguna");
        let upside_down = Blocks(text.0.iter().rev().copied().collect());
        assert!(!text.alike(&upside_down), "del revés");
        assert!(!text.alike(&Blocks(Vec::new())), "de otro tamaño");
        // La cuarta parte es de otro color (un cristal que la instantánea no lleva).
        let mut glass = text.clone();
        glass.0[..12].fill([20, 200, 20, 200]);
        assert!(text.alike(&glass));
    }

    #[test]
    fn the_test_page_must_have_its_exact_colors_in_place() {
        let page = |change: fn([u8; 4]) -> [u8; 4], flip: bool| {
            let blocks = (0..64).map(|ix| {
                let (x, y) = (ix % 8, if flip { 7 - ix / 8 } else { ix / 8 });
                change(TEST_COLORS[usize::from(y >= 4) * 2 + usize::from(x >= 4)])
            });
            Blocks(blocks.collect())
        };
        assert!(passes_test(&page(|c| c, false)));
        assert!(passes_test(&page(|c| c.map(|v| v.saturating_sub(1)), false)), "redondeo");
        assert!(!passes_test(&page(|c| c, true)), "del revés");
        assert!(!passes_test(&page(|_| [0; 4], false)), "en blanco");
        // El rojo de sRGB en el espacio de una pantalla P3.
        assert!(!passes_test(&page(|c| if c == [0, 0, 255, 255] { [35, 51, 234, 255] } else { c }, false)), "otro color");
        assert!(!passes_test(&Blocks(vec![[0; 4]; 32])));
    }

    #[test]
    fn a_failure_is_retried_later_and_later() {
        let mut now = Instant::now();
        let mut trust = Trust::default();
        let mut waits = Vec::new();
        for _ in 0..7 {
            while trust.way(now) == Way::Snapshot {
                now += Duration::from_secs(1);
            }
            let start = now;
            if trust.way(now) != Way::Trial {
                assert_eq!(trust.doubt(None, now), Verdict::Doubtful);
                assert_eq!(trust.doubt(None, now), Verdict::Bad);
            } else {
                trust.tried(&picture(200), None, true, now);
            }
            while trust.way(now) == Way::Snapshot {
                now += Duration::from_secs(1);
            }
            waits.push((now - start).as_secs());
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300]);
        // Vuelve a usarse en cuanto se parece.
        trust.tried(&picture(200), Some(&picture(0)), true, now);
        assert_eq!(trust.way(now), Way::Trial, "no se parecen: quizá se mueve");
        trust.tried(&picture(200), Some(&picture(0)), true, now);
        assert_eq!(trust.way(now), Way::Snapshot, "no se mueve");
        now += WAIT_MAX;
        trust.tried(&picture(12), Some(&picture(0)), true, now);
        assert_eq!(trust.way(now), Way::Snapshot, "se parece, pero es la misma de antes");
        now += WAIT_MAX;
        trust.tried(&picture(200), Some(&picture(0)), false, now);
        assert_eq!(trust.way(now), Way::Snapshot, "no tienen que parecerse, pero es la misma");
        now += WAIT_MAX;
        trust.tried(&picture(200), Some(&picture(190)), true, now);
        assert_eq!(trust.way(now), Way::Check);
        assert_eq!(trust.way(now), Way::Live);
    }

    #[test]
    fn after_waking_only_snapshots_are_used_for_a_while() {
        let mut now = Instant::now();
        let mut trust = Trust::default();
        for _ in 0..90 {
            trust.asleep(now);
            assert_eq!(trust.way(now), Way::Snapshot);
            now += Duration::from_millis(33);
        }
        let woke = now;
        while trust.way(now) == Way::Snapshot {
            now += Duration::from_millis(33);
        }
        assert!((400..=600).contains(&(now - woke).as_millis()));
    }
}
