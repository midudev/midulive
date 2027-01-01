//! Sources, scenes and their geometry. Nothing here knows GStreamer or GTK.
use crate::{
    config::{Destination, Platform},
    engine::flv::StreamInfo,
    settings::Encoder,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_SOURCES: usize = 16;
pub const MAX_SCENES: usize = 12;
pub const MAX_DESTINATIONS: usize = 3;
const MAX_TEXT: usize = 500;
/// Smallest side of a layer, as a fraction of the canvas.
const MIN_SIDE: f64 = 0.04;
/// A long line of text can be much thinner than that.
const THINNEST: f64 = 0.0001;
const MAX_SIDE: f64 = 8.;
/// Distance at which a dragged edge sticks to the canvas or its center.
const SNAP: f64 = 0.012;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    /// Screen or window chosen in the desktop portal.
    Screen,
    X11,
    Camera {
        device: String,
    },
    Image {
        path: PathBuf,
    },
    Text {
        text: String,
        color: u32,
        backdrop: bool,
    },
    Test,
    #[cfg(test)]
    Noise,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub id: u64,
    pub name: String,
    pub kind: Kind,
    /// Lets the portal restore the same surface without asking again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// A box in fractions of the canvas, so a scene survives a resolution change.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Self; 4] = [Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight];

    fn left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    fn top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }

    pub fn of(self, r: Rect) -> (f64, f64) {
        (
            if self.left() { r.x } else { r.x + r.w },
            if self.top() { r.y } else { r.y + r.h },
        )
    }
}

impl Rect {
    pub const FULL: Self = Self {
        x: 0.,
        y: 0.,
        w: 1.,
        h: 1.,
    };

    pub fn is_valid(&self) -> bool {
        [self.x, self.y, self.w, self.h].iter().all(|v| v.is_finite())
            && (THINNEST..=MAX_SIDE).contains(&self.w)
            && (THINNEST..=MAX_SIDE).contains(&self.h)
            && self.x.abs() <= MAX_SIDE
            && self.y.abs() <= MAX_SIDE
    }

    /// Shrink around the center, if needed, to what can be saved and drawn.
    pub fn bounded(self) -> Self {
        let scale = (MAX_SIDE / self.w.max(self.h)).min(1.);
        let (w, h) = (self.w * scale, self.h * scale);
        Self {
            x: (self.x + (self.w - w) / 2.).clamp(-MAX_SIDE, MAX_SIDE),
            y: (self.y + (self.h - h) / 2.).clamp(-MAX_SIDE, MAX_SIDE),
            w: w.max(THINNEST),
            h: h.max(THINNEST),
        }
    }

    /// The largest box with the picture's own shape inside this one.
    /// `aspect` is width / height of the picture, `canvas` that of the output.
    pub fn fitted(self, aspect: f64, canvas: f64) -> Self {
        // Both sides are fractions of different lengths, so compare shapes
        // after removing the canvas' own shape.
        let shape = aspect / canvas;
        let (w, h) = if self.w / self.h > shape {
            (self.h * shape, self.h)
        } else {
            (self.w, self.w / shape)
        };
        Self {
            x: self.x + (self.w - w) / 2.,
            y: self.y + (self.h - h) / 2.,
            w,
            h,
        }
    }

    pub fn contains(self, x: f64, y: f64) -> bool {
        (self.x..=self.x + self.w).contains(&x) && (self.y..=self.y + self.h).contains(&y)
    }

    /// Chroma is shared by 2×2 pixels. Odd edges would shift the color planes.
    pub fn pixels(self, width: u32, height: u32) -> Pixels {
        let even = |v: f64, side: u32| ((v * f64::from(side) / 2.).round() * 2.) as i32;
        Pixels {
            x: even(self.x, width),
            y: even(self.y, height),
            w: even(self.w, width).max(2),
            h: even(self.h, height).max(2),
        }
    }

    /// Move, keeping part of the box reachable and sticking to edges and center.
    pub fn moved(self, dx: f64, dy: f64) -> Self {
        let axis = |start: f64, side: f64, delta: f64| {
            let free = (start + delta).clamp(MIN_SIDE - side, 1. - MIN_SIDE);
            [0., 1. - side, (1. - side) / 2.]
                .into_iter()
                .find(|edge| (edge - free).abs() < SNAP)
                .unwrap_or(free)
        };
        Self {
            x: axis(self.x, self.w, dx),
            y: axis(self.y, self.h, dy),
            ..self
        }
    }

    /// Drag a corner to a point, keeping the shape and the opposite corner.
    pub fn resized(self, corner: Corner, x: f64, y: f64) -> Self {
        let anchor_x = if corner.left() { self.x + self.w } else { self.x };
        let anchor_y = if corner.top() { self.y + self.h } else { self.y };
        // Negative once the pointer crosses the anchor. Stop at the minimum.
        let wide = if corner.left() { anchor_x - x } else { x - anchor_x };
        let high = if corner.top() { anchor_y - y } else { y - anchor_y };
        // What is already thinner can only grow.
        let least = (MIN_SIDE / self.w).max(MIN_SIDE / self.h).min(1.);
        let mut scale = (wide / self.w).max(high / self.h).max(least);
        for (reached, length, limit) in [
            (wide, self.w, if corner.left() { anchor_x } else { 1. - anchor_x }),
            (high, self.h, if corner.top() { anchor_y } else { 1. - anchor_y }),
        ] {
            if (reached - limit).abs() < SNAP && limit / length > least {
                scale = limit / length;
            }
        }
        let scale = scale.min(MAX_SIDE / self.w.max(self.h));
        let (w, h) = (self.w * scale, self.h * scale);
        Self {
            x: if corner.left() { anchor_x - w } else { anchor_x },
            y: if corner.top() { anchor_y - h } else { anchor_y },
            w,
            h,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub source: u64,
    pub rect: Rect,
    #[serde(default = "yes")]
    pub visible: bool,
}

fn yes() -> bool {
    true
}

/// Layers go from the back to the front.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub layers: Vec<Layer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    pub enabled: bool,
    /// PulseAudio name. `None` follows the system default.
    pub device: Option<String>,
    pub volume: f64,
    pub muted: bool,
    /// Low cut and gentle compression. Only meaningful for a microphone.
    pub voice: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            enabled: false,
            device: None,
            volume: 1.,
            muted: false,
            voice: true,
        }
    }
}

impl Input {
    pub fn gain(&self) -> f64 {
        if self.muted { 0. } else { self.volume }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub encoder: Encoder,
    /// 9:16 instead of 16:9. `height` keeps naming the short side.
    pub vertical: bool,
    /// Lower the bitrate while every destination is congested.
    pub adaptive: bool,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            height: 1080,
            fps: 60,
            kbps: 6000,
            encoder: Encoder::Auto,
            vertical: false,
            adaptive: true,
        }
    }
}

impl Video {
    pub fn size(&self) -> (u32, u32) {
        let (long, short) = (self.height / 9 * 16, self.height);
        if self.vertical {
            (short, long)
        } else {
            (long, short)
        }
    }

    pub fn info(&self) -> StreamInfo {
        let (width, height) = self.size();
        StreamInfo {
            width,
            height,
            fps: self.fps,
            video_kbps: self.kbps,
            audio_kbps: 160,
            hevc: false,
        }
    }

    pub fn aspect(&self) -> f64 {
        let (w, h) = self.size();
        f64::from(w) / f64::from(h)
    }
}

/// A destination without its server or key. Both may be private, so they only
/// go to the system keyring, under this identifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: u64,
    pub platform: Platform,
    #[serde(default)]
    pub enabled: bool,
}

/// The Twitch channel whose chat is shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chat {
    pub channel: String,
    pub connected: bool,
}

/// Everything that is saved between sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Collection {
    pub sources: Vec<Source>,
    pub scenes: Vec<Scene>,
    pub current: u64,
    pub mic: Input,
    pub system: Input,
    pub video: Video,
    pub record: bool,
    pub targets: Vec<Target>,
    pub remember_keys: bool,
    pub chat: Chat,
    next_id: u64,
}

impl Default for Collection {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            scenes: vec![Scene {
                id: 1,
                name: crate::i18n::tr("Escena 1", "Scene 1").into(),
                layers: Vec::new(),
            }],
            current: 1,
            mic: Input::default(),
            system: Input {
                voice: false,
                ..Input::default()
            },
            video: Video::default(),
            record: true,
            targets: [Platform::YouTube, Platform::Twitch]
                .into_iter()
                .zip(2..)
                .map(|(platform, id)| Target {
                    id,
                    platform,
                    enabled: false,
                })
                .collect(),
            remember_keys: false,
            chat: Chat::default(),
            next_id: 4,
        }
    }
}

impl Collection {
    /// A file edited by hand or cut short must never stop the studio from
    /// opening. Drop what makes no sense and keep the rest.
    pub fn repaired(mut self) -> Self {
        let defaults = Self::default();
        let mut seen = std::collections::HashSet::new();
        self.sources.retain(|s| {
            let sane = match &s.kind {
                Kind::Camera { device } => is_video_device(device),
                Kind::Image { path } => path.is_absolute(),
                Kind::Text { text, .. } => text.len() <= MAX_TEXT * 4,
                _ => true,
            };
            sane && seen.insert(s.id)
        });
        self.sources.truncate(MAX_SOURCES);
        let sources: std::collections::HashSet<_> = self.sources.iter().map(|s| s.id).collect();
        self.scenes.retain(|s| seen.insert(s.id));
        self.scenes.truncate(MAX_SCENES);
        for scene in &mut self.scenes {
            let mut used = std::collections::HashSet::new();
            scene
                .layers
                .retain(|l| sources.contains(&l.source) && l.rect.is_valid() && used.insert(l.source));
        }
        if self.scenes.is_empty() {
            self.scenes = defaults.scenes;
        }
        if !self.scenes.iter().any(|s| s.id == self.current) {
            self.current = self.scenes[0].id;
        }
        for input in [&mut self.mic, &mut self.system] {
            if !input.volume.is_finite() || !(0. ..=2.).contains(&input.volume) {
                input.volume = 1.;
            }
        }
        let v = &mut self.video;
        if !matches!(v.height, 720 | 1080) {
            v.height = defaults.video.height;
        }
        if !matches!(v.fps, 30 | 60) {
            v.fps = defaults.video.fps;
        }
        v.kbps = v.kbps.clamp(500, 30_000);
        self.targets.retain(|t| seen.insert(t.id));
        self.targets.truncate(MAX_DESTINATIONS);
        let ids = self.sources.iter().map(|s| s.id);
        let ids = ids.chain(self.scenes.iter().map(|s| s.id));
        let highest = ids.chain(self.targets.iter().map(|t| t.id)).max();
        self.next_id = self.next_id.max(highest.unwrap_or(0) + 1);
        self
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn scene(&self) -> &Scene {
        self.scenes
            .iter()
            .find(|s| s.id == self.current)
            .unwrap_or(&self.scenes[0])
    }

    pub fn scene_mut(&mut self) -> &mut Scene {
        let index = self.scenes.iter().position(|s| s.id == self.current).unwrap_or(0);
        &mut self.scenes[index]
    }

    pub fn source(&self, id: u64) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    pub fn layer_mut(&mut self, source: u64) -> Option<&mut Layer> {
        self.scene_mut().layers.iter_mut().find(|l| l.source == source)
    }

    /// Add to the front of the current scene. A camera can only be opened once,
    /// so an existing one is placed again instead of duplicated.
    pub fn add(&mut self, name: &str, kind: Kind) -> Option<u64> {
        let reused = matches!(kind, Kind::Camera { .. } | Kind::X11)
            .then(|| self.sources.iter().find(|s| s.kind == kind).map(|s| s.id))
            .flatten();
        let id = match reused {
            Some(id) => id,
            None if self.sources.len() >= MAX_SOURCES => return None,
            None => {
                let id = self.new_id();
                self.sources.push(Source {
                    id,
                    name: name.to_owned(),
                    kind: kind.clone(),
                    token: None,
                });
                id
            }
        };
        self.place(id);
        Some(id)
    }

    /// Show an existing source in the current scene.
    pub fn place(&mut self, id: u64) {
        let Some(kind) = self.source(id).map(|s| s.kind.clone()) else {
            return;
        };
        if self.scene().layers.iter().any(|l| l.source == id) {
            return;
        }
        let first = self.scene().layers.is_empty();
        let rect = match kind {
            Kind::Camera { .. } if !first => Rect {
                x: 0.72,
                y: 0.72,
                w: 0.25,
                h: 0.25,
            },
            Kind::Text { .. } => Rect {
                x: 0.05,
                y: 0.82,
                w: 0.5,
                h: 0.1,
            },
            Kind::Image { .. } if !first => Rect {
                x: 0.04,
                y: 0.06,
                w: 0.2,
                h: 0.2,
            },
            _ => Rect::FULL,
        };
        self.scene_mut().layers.push(Layer {
            source: id,
            rect,
            visible: true,
        });
    }

    /// Remove from the current scene. The source itself goes away, and its
    /// device is released, once no scene uses it.
    pub fn remove_layer(&mut self, source: u64) {
        self.scene_mut().layers.retain(|l| l.source != source);
        self.forget_unused();
    }

    fn forget_unused(&mut self) {
        let scenes = &self.scenes;
        self.sources.retain(|s| {
            scenes
                .iter()
                .any(|scene| scene.layers.iter().any(|l| l.source == s.id))
        });
    }

    /// `up` moves one step towards the viewer.
    pub fn reorder(&mut self, source: u64, up: bool) {
        let layers = &mut self.scene_mut().layers;
        let Some(at) = layers.iter().position(|l| l.source == source) else {
            return;
        };
        let to = if up { at + 1 } else { at.wrapping_sub(1) };
        if to < layers.len() {
            layers.swap(at, to);
        }
    }

    pub fn add_target(&mut self, platform: Platform) -> Option<u64> {
        if self.targets.len() >= MAX_DESTINATIONS {
            return None;
        }
        let id = self.new_id();
        self.targets.push(Target {
            id,
            platform,
            enabled: false,
        });
        Some(id)
    }

    /// Settings for the encoder. Never above what an enabled platform accepts,
    /// because all of them share one encode.
    pub fn effective_video(&self) -> Video {
        let targets: Vec<_> = self
            .targets
            .iter()
            .filter(|t| t.enabled)
            .map(|t| Destination::new(t.platform))
            .collect();
        Video {
            kbps: Destination::bitrate_target(self.video.kbps, None, &targets),
            ..self.video.clone()
        }
    }

    pub fn add_scene(&mut self, name: &str) -> Option<u64> {
        if self.scenes.len() >= MAX_SCENES {
            return None;
        }
        let id = self.new_id();
        self.scenes.push(Scene {
            id,
            name: name.to_owned(),
            layers: Vec::new(),
        });
        self.current = id;
        Some(id)
    }

    /// The last scene always stays.
    pub fn remove_scene(&mut self, id: u64) {
        if self.scenes.len() < 2 {
            return;
        }
        self.scenes.retain(|s| s.id != id);
        if self.current == id {
            self.current = self.scenes[0].id;
        }
        self.forget_unused();
    }

    /// Sources already added elsewhere that this scene does not show yet.
    pub fn elsewhere(&self) -> Vec<&Source> {
        let used = &self.scene().layers;
        self.sources
            .iter()
            .filter(|s| !used.iter().any(|l| l.source == s.id))
            .collect()
    }
}

/// Cameras come from a saved file. Only open actual video device nodes.
pub fn is_video_device(path: &str) -> bool {
    !path.contains("..")
        && (path
            .strip_prefix("/dev/video")
            .is_some_and(|n| !n.is_empty() && n.len() < 4 && n.bytes().all(|b| b.is_ascii_digit()))
            || path
                .strip_prefix("/dev/v4l/by-id/")
                .is_some_and(|n| !n.is_empty() && !n.contains('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Rect, b: Rect) -> bool {
        [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)]
            .iter()
            .all(|(a, b)| (a - b).abs() < 1e-9)
    }

    #[test]
    fn pictures_keep_their_shape_inside_the_box() {
        let wide = 16. / 9.;
        assert!(near(Rect::FULL.fitted(wide, wide), Rect::FULL));
        // A square in a 16:9 canvas is 9/16 of its width, centered.
        let square = Rect::FULL.fitted(1., wide);
        assert!(near(
            square,
            Rect {
                x: 7. / 32.,
                y: 0.,
                w: 9. / 16.,
                h: 1.
            }
        ));
        // The same landscape picture on a vertical canvas uses the full width.
        let tall = Rect::FULL.fitted(wide, 9. / 16.);
        assert!((tall.w - 1.).abs() < 1e-9 && (tall.h - 81. / 256.).abs() < 1e-9);
    }

    #[test]
    fn dragging_snaps_to_edges_and_center_and_never_loses_the_layer() {
        let r = Rect {
            x: 0.3,
            y: 0.3,
            w: 0.2,
            h: 0.2,
        };
        assert_eq!(r.moved(-0.295, 0.).x, 0.);
        assert_eq!(r.moved(0.495, 0.).x, 0.8);
        assert_eq!(r.moved(0.105, 0.105).y, 0.4);
        assert_eq!(r.moved(0.05, 0.).x, 0.35);
        let lost = r.moved(-9., 9.);
        assert!(lost.x + lost.w >= MIN_SIDE - 1e-9 && lost.y <= 1. - MIN_SIDE + 1e-9);
    }

    #[test]
    fn every_corner_resizes_around_the_opposite_one() {
        let r = Rect {
            x: 0.4,
            y: 0.4,
            w: 0.2,
            h: 0.1,
        };
        for corner in Corner::ALL {
            let opposite = match corner {
                Corner::TopLeft => Corner::BottomRight,
                Corner::TopRight => Corner::BottomLeft,
                Corner::BottomLeft => Corner::TopRight,
                Corner::BottomRight => Corner::TopLeft,
            };
            let (ax, ay) = opposite.of(r);
            let (cx, cy) = corner.of(r);
            // Twice as far from the anchor, then across it.
            let big = r.resized(corner, ax + (cx - ax) * 2., ay + (cy - ay) * 2.);
            assert!(
                (big.w - 0.4).abs() < 1e-9 && (big.h - 0.2).abs() < 1e-9,
                "{corner:?}"
            );
            let small = r.resized(corner, ax - (cx - ax), ay - (cy - ay));
            assert!(small.w >= MIN_SIDE - 1e-9 && small.h >= MIN_SIDE - 1e-9);
            for box_ in [big, small] {
                let (x, y) = opposite.of(box_);
                assert!((x - ax).abs() < 1e-9 && (y - ay).abs() < 1e-9, "{corner:?}");
                assert!((box_.w / box_.h - 2.).abs() < 1e-9);
            }
        }
        // The right edge sticks to the canvas.
        let edge = r.resized(Corner::BottomRight, 0.995, 0.5);
        assert!((edge.x + edge.w - 1.).abs() < 1e-9);
    }

    #[test]
    fn a_long_text_stays_saved_after_dragging_or_filling() {
        // Five hundred characters in one line, in the box of a new text.
        let canvas = 16. / 9.;
        let thin = Rect {
            x: 0.05,
            y: 0.82,
            w: 0.5,
            h: 0.1,
        }
        .fitted(183., canvas);
        let scale = 1. / thin.h;
        let filled = Rect {
            x: (1. - thin.w * scale) / 2.,
            y: 0.,
            w: thin.w * scale,
            h: 1.,
        };
        let mut c = Collection::default();
        let text = Kind::Text {
            text: "x".repeat(500),
            color: 0,
            backdrop: false,
        };
        let id = c.add("Long", text).unwrap();
        let corner = Corner::BottomRight;
        for rect in [
            thin.moved(0.1, 0.1),
            thin.resized(corner, 0.9, 0.9),
            thin.resized(corner, 0., 0.),
            filled,
        ] {
            let rect = rect.bounded();
            assert!(
                (rect.w / rect.h / (thin.w / thin.h) - 1.).abs() < 1e-6,
                "{rect:?}"
            );
            c.layer_mut(id).unwrap().rect = rect;
            assert_eq!(c.clone().repaired().scene().layers.len(), 1, "{rect:?}");
        }
        // A short pull of a corner is a small change, whatever the shape.
        let (x, y) = corner.of(thin);
        let pulled = thin.resized(corner, x + 0.02, y);
        assert!(pulled.w < thin.w * 1.1, "{pulled:?}");
    }

    #[test]
    fn pixels_are_even_for_shared_chroma() {
        let p = Rect {
            x: 0.3333,
            y: 0.1111,
            w: 0.2501,
            h: 0.00001,
        }
        .pixels(1920, 1080);
        assert!([p.x, p.y, p.w, p.h].iter().all(|v| v % 2 == 0));
        assert_eq!(p.h, 2);
        assert_eq!(
            Rect::FULL.pixels(1280, 720),
            Pixels {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
    }

    #[test]
    fn a_camera_is_shared_between_scenes_and_released_with_its_last_layer() {
        let mut c = Collection::default();
        let camera = Kind::Camera {
            device: "/dev/video0".into(),
        };
        let screen = c.add("Screen", Kind::Screen).unwrap();
        let id = c.add("Camera", camera.clone()).unwrap();
        assert_eq!(c.scene().layers.last().unwrap().rect.w, 0.25);
        let first = c.current;
        c.add_scene("Close-up").unwrap();
        assert_eq!(c.elsewhere().len(), 2);
        assert_eq!(c.add("Camera", camera), Some(id));
        assert_eq!(c.scene().layers[0].rect, Rect::FULL);
        assert_eq!(c.sources.len(), 2);
        c.remove_layer(id);
        assert!(c.source(id).is_some());
        c.current = first;
        c.reorder(id, false);
        assert_eq!(c.scene().layers[0].source, id);
        c.reorder(id, false);
        assert_eq!(c.scene().layers[1].source, screen);
        c.remove_layer(id);
        assert!(c.source(id).is_none());
        let last = c.scenes[1].id;
        c.remove_scene(last);
        c.remove_scene(c.current);
        assert_eq!(c.scenes.len(), 1);
    }

    #[test]
    fn a_damaged_file_keeps_what_is_valid() {
        let text = r#"{
            "sources": [
                {"id": 5, "name": "ok", "kind": {"type": "test"}},
                {"id": 5, "name": "twice", "kind": {"type": "x11"}},
                {"id": 6, "name": "escape", "kind": {"type": "camera", "device": "/dev/v4l/by-id/../../sda"}},
                {"id": 7, "name": "relative", "kind": {"type": "image", "path": "a.png"}}
            ],
            "scenes": [{"id": 9, "name": "s", "layers": [
                {"source": 5, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}},
                {"source": 5, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}},
                {"source": 6, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}}
            ]}],
            "current": 77, "mic": {"volume": 900.0},
            "video": {"height": 4, "fps": 7, "kbps": 9999999}, "unknown": true
        }"#;
        let c = serde_json::from_str::<Collection>(text).unwrap().repaired();
        assert_eq!(c.sources.len(), 1);
        assert_eq!((c.current, c.scene().layers.len()), (9, 1));
        assert!(c.scene().layers[0].visible);
        assert_eq!((c.video.height, c.video.fps, c.video.kbps), (1080, 60, 30_000));
        assert_eq!(c.mic.volume, 1.);
        let mut c = c;
        assert_eq!(c.add("new", Kind::Screen), Some(10));
        let empty = serde_json::from_str::<Collection>("{\"scenes\":[]}")
            .unwrap()
            .repaired();
        assert_eq!(empty.scenes.len(), 1);
        let saved = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Collection>(&saved).unwrap().repaired(), c);
    }

    #[test]
    fn the_shared_encode_respects_the_strictest_platform() {
        let mut c = Collection::default();
        c.video.kbps = 12_000;
        assert_eq!(c.effective_video().kbps, 12_000);
        c.targets.iter_mut().for_each(|t| t.enabled = true);
        assert_eq!(c.effective_video().kbps, Platform::Twitch.max_bitrate_kbps());
        assert!(c.add_target(Platform::Custom).is_some() && c.add_target(Platform::Kick).is_none());
    }

    #[test]
    fn vertical_video_swaps_the_sides() {
        let mut v = Video::default();
        assert_eq!(v.size(), (1920, 1080));
        v.vertical = true;
        assert_eq!(v.size(), (1080, 1920));
        assert_eq!(v.aspect(), 9. / 16.);
    }

    #[test]
    fn only_video_nodes_are_accepted_as_cameras() {
        for ok in [
            "/dev/video0",
            "/dev/video12",
            "/dev/v4l/by-id/usb-Cam_123-video-index0",
        ] {
            assert!(is_video_device(ok), "{ok}");
        }
        for bad in [
            "/dev/video",
            "/dev/videoX",
            "/dev/sda",
            "/dev/v4l/by-id/",
            "/dev/v4l/by-id/a/b",
            "video0",
        ] {
            assert!(!is_video_device(bad), "{bad}");
        }
    }
}
