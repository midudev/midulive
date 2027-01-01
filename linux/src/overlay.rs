//! Text and transparent pictures. They are drawn once, at their exact size,
//! and blended over each NV12 frame touching only their own box.
use crate::scene::{Kind, Pixels};
use anyhow::{Context, Result, ensure};
use gst_video::{
    VideoFormat, VideoFrameFlags, VideoMeta, VideoOverlayComposition, VideoOverlayFormatFlags,
    VideoOverlayRectangle,
};
use gtk::{cairo, gdk_pixbuf::Pixbuf, pango};
use std::{collections::HashMap, path::Path};

const MAX_IMAGE: i32 = 16_384;
/// Text is laid out at this height and then scaled to its box.
const FONT: f64 = 100.;
const PADDING: f64 = 28.;
/// The only RGB layout the blender accepts: native-endian ARGB, like cairo.
const ARGB: VideoFormat = if cfg!(target_endian = "little") {
    VideoFormat::Bgra
} else {
    VideoFormat::Argb
};

#[derive(PartialEq)]
struct Key {
    kind: Kind,
    width: i32,
    height: i32,
}

struct Drawn {
    key: Key,
    pixels: gst::Buffer,
    format: VideoOverlayFormatFlags,
}

#[derive(Default)]
pub struct Overlays(HashMap<u64, Drawn>);

pub fn image_size(path: &Path) -> Result<(u32, u32)> {
    let (_, w, h) = Pixbuf::file_info(path).context("Unknown image format")?;
    ensure!(
        (1..=MAX_IMAGE).contains(&w) && (1..=MAX_IMAGE).contains(&h),
        "Image too large"
    );
    Ok((w as u32, h as u32))
}

/// Opaque pictures go through the mixer, so they can also be a background.
pub fn is_transparent(path: &Path) -> Result<bool> {
    image_size(path)?;
    let image = Pixbuf::from_file(path)?;
    if !image.has_alpha() {
        return Ok(false);
    }
    let (width, channels) = (image.width() as usize, image.n_channels() as usize);
    Ok(image
        .read_pixel_bytes()
        .chunks(image.rowstride() as usize)
        .any(|row| {
            row.chunks_exact(channels)
                .take(width)
                .any(|pixel| pixel[channels - 1] != 255)
        }))
}

fn layout(text: &str) -> Result<(pango::Layout, f64, f64)> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1)?;
    let layout = pangocairo::functions::create_layout(&cairo::Context::new(&surface)?);
    let mut font = pango::FontDescription::new();
    font.set_family("Inter, Cantarell, Noto Sans, sans-serif");
    font.set_weight(pango::Weight::Bold);
    font.set_absolute_size(FONT * f64::from(pango::SCALE));
    layout.set_font_description(Some(&font));
    layout.set_text(if text.trim().is_empty() { " " } else { text });
    let (w, h) = layout.pixel_size();
    Ok((layout, f64::from(w) + PADDING * 2., f64::from(h) + PADDING))
}

pub fn text_size(text: &str) -> Result<(u32, u32)> {
    let (_, w, h) = layout(text)?;
    Ok((w.ceil() as u32, h.ceil() as u32))
}

fn buffer(data: Vec<u8>, format: VideoFormat, width: i32, height: i32) -> Result<gst::Buffer> {
    let mut buffer = gst::Buffer::from_mut_slice(data);
    VideoMeta::add(
        buffer.get_mut().context("Shared overlay")?,
        VideoFrameFlags::empty(),
        format,
        width as u32,
        height as u32,
    )?;
    Ok(buffer)
}

fn draw(key: &Key) -> Result<(gst::Buffer, VideoOverlayFormatFlags)> {
    let (width, height) = (key.width, key.height);
    match &key.kind {
        Kind::Text {
            text,
            color,
            backdrop,
        } => {
            let (layout, w, h) = layout(text)?;
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)?;
            {
                let ctx = cairo::Context::new(&surface)?;
                ctx.scale(f64::from(width) / w, f64::from(height) / h);
                if *backdrop {
                    let radius = h.min(w) * 0.16;
                    for (x, y, from) in [
                        (w - radius, radius, -0.5),
                        (w - radius, h - radius, 0.),
                        (radius, h - radius, 0.5),
                        (radius, radius, 1.),
                    ] {
                        use std::f64::consts::PI;
                        ctx.arc(x, y, radius, from * PI, (from + 0.5) * PI);
                    }
                    ctx.close_path();
                    ctx.set_source_rgba(0.04, 0.04, 0.07, 0.78);
                    ctx.fill()?;
                }
                let channel = |shift: u32| f64::from(color >> shift & 255) / 255.;
                ctx.move_to(PADDING, PADDING / 2.);
                ctx.set_source_rgb(channel(16), channel(8), channel(0));
                pangocairo::functions::show_layout(&ctx, &layout);
            }
            surface.flush();
            // Native-endian ARGB with 4 bytes per pixel has no row padding.
            ensure!(surface.stride() == width * 4, "Unexpected text surface");
            let data = surface.data()?.to_vec();
            Ok((
                buffer(data, ARGB, width, height)?,
                VideoOverlayFormatFlags::PREMULTIPLIED_ALPHA,
            ))
        }
        Kind::Image { path } => {
            let image = Pixbuf::from_file_at_scale(path, width, height, false)?;
            let image = if image.has_alpha() {
                image
            } else {
                image.add_alpha(false, 0, 0, 0)?
            };
            let row = width as usize * 4;
            let mut data = Vec::with_capacity(row * height as usize);
            for line in image.read_pixel_bytes().chunks(image.rowstride() as usize) {
                data.extend_from_slice(line.get(..row).context("Short image row")?);
            }
            for [r, g, b, a] in data.as_chunks_mut().0 {
                let argb = u32::from_be_bytes([*a, *r, *g, *b]);
                [*r, *g, *b, *a] = argb.to_ne_bytes();
            }
            Ok((
                buffer(data, ARGB, width, height)?,
                VideoOverlayFormatFlags::empty(),
            ))
        }
        _ => anyhow::bail!("Not an overlay"),
    }
}

impl Overlays {
    /// Layers from the back to the front. Only draws what changed. One that
    /// cannot be drawn is left out, and the first problem is returned too.
    pub fn compose(
        &mut self,
        layers: &[(u64, Kind, Pixels)],
    ) -> (Option<VideoOverlayComposition>, Option<anyhow::Error>) {
        let mut problem = None;
        self.0
            .retain(|id, _| layers.iter().any(|(layer, ..)| layer == id));
        let mut boxes = Vec::with_capacity(layers.len());
        for (id, kind, at) in layers {
            // A box may be enlarged past the canvas. Bound what is drawn and
            // let the blender scale the rest.
            let shrink = (4096. / f64::from(at.w.max(at.h))).min(1.);
            let key = Key {
                kind: kind.clone(),
                width: ((f64::from(at.w) * shrink) as i32).max(1),
                height: ((f64::from(at.h) * shrink) as i32).max(1),
            };
            if self.0.get(id).is_none_or(|drawn| drawn.key != key) {
                match draw(&key) {
                    Ok((pixels, format)) => {
                        self.0.insert(*id, Drawn { key, pixels, format });
                    }
                    Err(error) => {
                        self.0.remove(id);
                        problem.get_or_insert(error);
                        continue;
                    }
                }
            }
            let drawn = &self.0[id];
            boxes.push(VideoOverlayRectangle::new_raw(
                &drawn.pixels,
                at.x,
                at.y,
                at.w as u32,
                at.h as u32,
                drawn.format,
            ));
        }
        if boxes.is_empty() {
            return (None, problem);
        }
        match VideoOverlayComposition::new(boxes.iter()) {
            Ok(composition) => (Some(composition), problem),
            Err(error) => (None, Some(error.into())),
        }
    }
}

#[test]
fn a_missing_picture_does_not_take_the_others_with_it() -> Result<()> {
    gst::init()?;
    let at = Pixels {
        x: 0,
        y: 0,
        w: 200,
        h: 60,
    };
    let text = |text: &str| Kind::Text {
        text: text.into(),
        color: 0xff_ffff,
        backdrop: true,
    };
    let gone = Kind::Image {
        path: "/nonexistent/logo.png".into(),
    };
    let mut overlays = Overlays::default();
    let (shown, problem) = overlays.compose(&[(1, text("a"), at), (2, gone, at), (3, text("b"), at)]);
    assert_eq!(shown.context("Nothing was drawn")?.n_rectangles(), 2);
    assert!(problem.is_some());
    let (shown, problem) = overlays.compose(&[(1, text("a"), at)]);
    assert!(shown.is_some() && problem.is_none());
    Ok(())
}
