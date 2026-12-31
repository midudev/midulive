//! Fuente «Texto en movimiento»: una línea que recorre su caja sin parar.
//!
//! El texto se rasteriza una sola vez, fuera del hilo de composición, y la GPU sólo
//! desplaza la imagen. Una textura no puede pasar de 16384 px de ancho: las líneas
//! largas se guardan partidas en filas y se vuelven a unir al dibujarlas.

use super::*;
use crate::config::Ticker;
use dispatch2::{DispatchQoS, GlobalQueueIdentifier};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::Instant;

/// Ancho de cada fila de la imagen.
const ROW: usize = 4096;
/// Alto máximo de la imagen (128 MB). El texto que no quepa se corta.
const MAX_HEIGHT: usize = 8192;
/// Espacio entre una repetición del texto y la siguiente, en tamaños de letra.
const GAP: f32 = 2.0;

/// Una fuente «Texto en movimiento» en un lienzo.
#[derive(Default)]
pub struct Marquee {
    line: Option<(Rc<Raster>, Rows)>,
    /// La imagen que se está preparando; mientras tanto sigue la anterior.
    job: Option<Receiver<Option<(PixelBuffer, Rows)>>>,
    /// Texto, tamaño y color de la última imagen pedida.
    asked: Option<(String, f32, u32)>,
    /// Lo avanzado hacia la izquierda, en píxeles de lienzo.
    offset: f64,
    clock: Option<Instant>,
}

/// Cómo está repartida la línea en su imagen, de arriba abajo.
#[derive(Clone, Copy)]
struct Rows {
    /// Tamaño de la línea entera.
    width: f32,
    height: f32,
    /// Ancho de cada fila (la última puede ocupar menos) y lo que baja la siguiente.
    row: f32,
    stride: f32,
}

impl Marquee {
    /// Avanza hasta `clock` y añade las capas del texto: centrado a lo alto en la caja
    /// de `source`, siempre a su tamaño, y recortado a los lados de ella.
    pub fn draw(&mut self, source: &Source, style: &Ticker, clock: Instant, layers: &mut Vec<Layer>) {
        self.prepare(style);
        let elapsed = self.clock.replace(clock).map_or(0.0, |last| clock.saturating_duration_since(last).as_secs_f64());
        let step = elapsed * style.speed as f64;
        self.offset += if style.rightward { -step } else { step };
        let Some((image, rows)) = self.line.as_ref().filter(|_| style.is_moving()) else { return };

        // La caja, en píxeles enteros: quieto en vertical, el texto no se difumina.
        let (left, right) = (source.x.round(), (source.x + source.w).round());
        let y = (source.y + (source.h - rows.height) / 2.0).round();
        let period = rows.width + style.size * GAP;
        self.offset = self.offset.rem_euclid(period as f64);

        let (iw, ih) = (image.buffer.width() as f32, image.buffer.height() as f32);
        let mut start = left - self.offset as f32;
        while start < right {
            let (mut done, mut top) = (0.0, 0.0);
            while done < rows.width {
                let width = rows.row.min(rows.width - done);
                let x = start + done;
                let (from, to) = (x.max(left), (x + width).min(right));
                if to > from {
                    let content = LayerContent::Frame(LayerFrame::Raster(image.clone()));
                    layers.push(Layer {
                        // El recorte desplaza también las UV para no estirar el texto.
                        region: [(from - x) / iw, top / ih, (to - x) / iw, (top + rows.height) / ih],
                        ..Layer::at(content, from, y, to - from, rows.height, source.opacity)
                    });
                }
                done += width;
                top += rows.stride;
            }
            start += period;
        }
    }

    /// Recoge la imagen que se estuviera preparando y pide otra si ha cambiado el texto.
    fn prepare(&mut self, style: &Ticker) {
        match self.job.as_ref().map(Receiver::try_recv) {
            Some(Ok(line)) => {
                self.line = line.map(|(buffer, rows)| (Rc::new(Raster { buffer, texture: Default::default() }), rows));
                self.job = None;
            }
            Some(Err(TryRecvError::Disconnected)) => self.job = None,
            Some(Err(TryRecvError::Empty)) => return,
            None => {}
        }
        if self.asked.as_ref().is_some_and(|(text, size, rgb)| *text == style.text && *size == style.size && *rgb == style.rgb) {
            return;
        }
        let (text, size, rgb) = (style.text.clone(), style.size, style.rgb);
        self.asked = Some((text.clone(), size, rgb));
        let (tx, rx) = sync_channel(1);
        self.job = Some(rx);
        DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::Utility)).exec_async(move || {
            let _ = tx.send(objc2::rc::autoreleasepool(|_| rasterize(&text, size, rgb, ROW)));
        });
    }
}

/// `text` en una línea, partida en filas de `row` píxeles.
fn rasterize(text: &str, size: f32, rgb: u32, row: usize) -> Option<(PixelBuffer, Rows)> {
    // La misma letra que la fuente «Texto».
    let font = LineFont::system(size.clamp(4.0, 2000.0) as f64, true, None)?;
    // Un salto de línea pegado de otra parte no puede partirla.
    let line = Line::new(&text.split_whitespace().collect::<Vec<_>>().join(" "), &font, rgb)?;
    if line.width < 1.0 || line.height < 1.0 {
        return None;
    }
    // Múltiplo de 16: al reducir la imagen por bloques (en un preview pequeño) no
    // se mezclan dos filas.
    let stride = (line.height as usize).next_multiple_of(16);
    let count = (line.width.ceil() as usize).div_ceil(row).min((MAX_HEIGHT / stride).max(1));
    let width = (line.width.ceil() as usize).min(count * row);
    let (w, h) = (width.min(row), count * stride);
    let ctx = bgra_context(w, h)?;
    CGContext::set_should_smooth_fonts(Some(&ctx), false);
    CGContext::set_allows_font_smoothing(Some(&ctx), false);
    for i in 0..count {
        // CoreGraphics cuenta desde abajo.
        let top = (h - i * stride) as f64;
        CGContext::save_g_state(Some(&ctx));
        let area = CGRect::new(CGPoint::new(0.0, top - stride as f64), CGSize::new(w as f64, stride as f64));
        CGContext::clip_to_rect(Some(&ctx), area);
        line.draw(&ctx, CGPoint::new(-((i * row) as f64), top - line.height));
        CGContext::restore_g_state(Some(&ctx));
    }
    let image = CGBitmapContextCreateImage(Some(&ctx))?;
    let mut buffer = BufferPool::new(w as u32, h as u32, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709)?.next_mut()?;
    let rows = Rows { width: width as f32, height: line.height as f32, row: row as f32, stride: stride as f32 };
    buffer.draw_image(&image, &*platform::cg::srgb()?).then(|| (buffer.into_shared(), rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Texto ya rasterizado, listo para dibujar.
    fn marquee(style: &Ticker) -> Marquee {
        let mut marquee = Marquee::default();
        for _ in 0..500 {
            marquee.prepare(style);
            if marquee.job.is_none() {
                return marquee;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no se ha rasterizado");
    }

    fn source(style: &Ticker, rect: crate::config::Rect) -> Source {
        let mut source = Source::new("Texto", SourceKind::Ticker(style.clone()), (1920, 1080));
        source.set_rect(rect);
        source
    }

    fn draw(marquee: &mut Marquee, source: &Source, style: &Ticker, clock: Instant) -> Vec<Layer> {
        let mut layers = Vec::new();
        marquee.draw(source, style, clock, &mut layers);
        layers
    }

    #[test]
    fn advances_at_its_speed_and_loops() {
        objc2::rc::autoreleasepool(|_| {
            let style = Ticker { text: "Hola".into(), size: 40.0, speed: 100.0, ..Ticker::default() };
            let source = source(&style, (100.0, 200.0, 1000.0, 60.0));
            let mut marquee = marquee(&style);
            let start = Instant::now();
            let first = draw(&mut marquee, &source, &style, start);
            let width = marquee.line.as_ref().unwrap().1.width;
            let period = width + style.size * GAP;
            assert_eq!(first[0].x, 100.0, "empieza en el borde de la caja");
            assert_eq!(first.len(), (1000.0 / period).ceil() as usize, "se repite hasta llenarla");
            assert_eq!(first[1].x - first[0].x, period);

            // Medio segundo: 50 px a la izquierda.
            let later = draw(&mut marquee, &source, &style, start + Duration::from_millis(500));
            assert!((later[1].x - (first[1].x - 50.0)).abs() < 0.01, "{}", later[1].x);
            // Tras una vuelta completa vuelve al mismo sitio.
            let lap = Duration::from_secs_f64(period as f64 / 100.0);
            let looped = draw(&mut marquee, &source, &style, start + Duration::from_millis(500) + lap);
            assert!((looped[1].x - later[1].x).abs() < 0.01);

            // Hacia la derecha deshace el camino, sin saltos.
            let back = Ticker { rightward: true, ..style.clone() };
            let reversed = draw(&mut marquee, &source, &back, start + Duration::from_millis(1000) + lap);
            assert!((reversed[0].x - 100.0).abs() < 0.01 || (reversed[0].x - (100.0 + period)).abs() < 0.01, "{}", reversed[0].x);
        });
    }

    #[test]
    fn keeps_its_size_and_never_leaves_the_sides_of_its_box() {
        objc2::rc::autoreleasepool(|_| {
            let style = Ticker { text: "Un mensaje bastante más largo que su caja".into(), size: 60.0, ..Ticker::default() };
            // Aunque la caja sea más baja que la letra: si no, cambiar su tamaño no se notaría.
            let source = source(&style, (300.0, 500.0, 400.0, 30.0));
            let mut marquee = marquee(&style);
            let start = Instant::now();
            let height = marquee.line.as_ref().unwrap().1.height;
            assert!(height > 60.0);
            for i in 0..200 {
                let layers = draw(&mut marquee, &source, &style, start + Duration::from_millis(i * 37));
                for layer in &layers {
                    assert!(layer.x >= 300.0 && layer.x + layer.w <= 700.0 && layer.w > 0.0, "{} {}", layer.x, layer.w);
                    assert_eq!((layer.h, layer.y), (height, (515.0 - height / 2.0).round()));
                    assert!(layer.region.iter().all(|v| (0.0..=1.0001).contains(v)), "{:?}", layer.region);
                }
            }
        });
    }

    #[test]
    fn blank_text_draws_nothing_and_does_not_move() {
        objc2::rc::autoreleasepool(|_| {
            let style = Ticker { text: "  ".into(), ..Ticker::default() };
            assert!(!style.is_moving());
            let source = source(&style, (0.0, 0.0, 800.0, 60.0));
            assert!(draw(&mut marquee(&style), &source, &style, Instant::now()).is_empty());
        });
    }

    /// Partida en filas sale igual, píxel a píxel, que en una sola.
    #[test]
    fn long_lines_join_their_rows() {
        objc2::rc::autoreleasepool(|_| {
            let text = "Un texto que no cabe en una fila · ".repeat(6);
            let (whole, one) = rasterize(&text, 32.0, 0xFFCC00, 16384).unwrap();
            let (split, many) = rasterize(&text, 32.0, 0xFFCC00, 512).unwrap();
            assert_eq!(one.width, many.width);
            let count = (many.width / 512.0).ceil() as usize;
            assert!(count > 3);
            assert_eq!((split.width(), split.height()), (512, count * many.stride as usize));
            let (whole, split) = (whole.lock_read().unwrap(), split.lock_read().unwrap());
            let (whole, split) = (whole.plane(0).unwrap(), split.plane(0).unwrap());
            let mut ink = 0;
            for y in 0..one.height as usize {
                let expected = whole.row(y, one.width as usize * 4);
                let joined: Vec<u8> =
                    (0..count).flat_map(|i| split.row(y + i * many.stride as usize, 512 * 4).to_vec()).take(expected.len()).collect();
                assert!(joined == expected, "fila {y}");
                ink += expected.iter().filter(|v| **v > 0).count();
            }
            assert!(ink > 1000);
        });
    }

    #[test]
    fn huge_texts_stay_within_the_texture_limits() {
        objc2::rc::autoreleasepool(|_| {
            let (buffer, rows) = rasterize(&"MIDU ".repeat(4000), 200.0, 0xFFFFFF, ROW).unwrap();
            assert!(buffer.width() <= ROW && buffer.height() <= MAX_HEIGHT);
            assert_eq!(rows.width, (buffer.height() as f32 / rows.stride) * rows.row);
        });
    }
}
