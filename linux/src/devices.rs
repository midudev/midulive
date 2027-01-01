//! Cameras, microphones and playback devices, and the best mode of a camera.
use crate::scene::is_video_device;
use gst::prelude::*;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

fn probe(provider: &str) -> Vec<gst::Device> {
    // A stopped provider probes once. Nothing keeps watching in the background.
    gst::DeviceProviderFactory::by_name(provider)
        .map(|p| p.devices().into_iter().collect())
        .unwrap_or_default()
}

/// `/dev/videoN` changes when a camera is plugged into another port or after a
/// restart. Prefer the name udev derives from its serial number.
fn stable(node: &str) -> String {
    let Ok(target) = std::fs::canonicalize(node) else {
        return node.to_owned();
    };
    std::fs::read_dir("/dev/v4l/by-id")
        .into_iter()
        .flatten()
        .flatten()
        .find(|link| std::fs::canonicalize(link.path()).is_ok_and(|p| p == target))
        .and_then(|link| link.path().into_os_string().into_string().ok())
        .filter(|path| is_video_device(path))
        .unwrap_or_else(|| node.to_owned())
}

fn node(device: &gst::Device) -> Option<String> {
    device
        .has_property("device-path")
        .then(|| device.property::<Option<String>>("device-path"))
        .flatten()
}

pub fn cameras() -> Vec<Device> {
    probe("v4l2deviceprovider")
        .iter()
        .filter(|d| d.device_class().contains("Video/Source"))
        .filter_map(|d| {
            Some(Device {
                id: stable(&node(d)?),
                name: d.display_name().into(),
            })
        })
        .collect()
}

pub fn camera_caps(path: &str) -> Option<gst::Caps> {
    let target = std::fs::canonicalize(Path::new(path)).ok()?;
    probe("v4l2deviceprovider")
        .iter()
        .find(|d| {
            node(d)
                .and_then(|n| std::fs::canonicalize(n).ok())
                .is_some_and(|n| n == target)
        })?
        .caps()
}

fn sound(class: &str) -> Vec<Device> {
    probe("pulsedeviceprovider")
        .iter()
        .filter(|d| d.device_class() == class && d.has_property("internal-name"))
        // Monitors are also sources. They belong to the system audio list.
        .filter(|d| {
            d.properties()
                .and_then(|p| p.get::<String>("device.class").ok())
                .is_none_or(|class| class != "monitor")
        })
        .filter_map(|d| {
            Some(Device {
                id: d.property::<Option<String>>("internal-name")?,
                name: d.display_name().into(),
            })
        })
        .collect()
}

pub fn microphones() -> Vec<Device> {
    sound("Audio/Source")
}

pub fn speakers() -> Vec<Device> {
    sound("Audio/Sink")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub width: i32,
    pub height: i32,
    pub rate: gst::Fraction,
    pub jpeg: bool,
}

impl Mode {
    pub fn caps(&self) -> gst::Caps {
        gst::Caps::builder(if self.jpeg { "image/jpeg" } else { "video/x-raw" })
            .field("width", self.width)
            .field("height", self.height)
            .field("framerate", self.rate)
            .build()
    }

    fn fps(&self) -> f64 {
        f64::from(self.rate.numer()) / f64::from(self.rate.denom().max(1))
    }
}

fn rates(value: &gst::glib::SendValue, wanted: u32) -> Vec<gst::Fraction> {
    if let Ok(rate) = value.get::<gst::Fraction>() {
        return vec![rate];
    }
    if let Ok(list) = value.get::<gst::List>() {
        return list.iter().filter_map(|v| v.get().ok()).collect();
    }
    if let Ok(range) = value.get::<gst::FractionRange>() {
        let wanted = gst::Fraction::new(wanted as i32, 1);
        return vec![wanted.clamp(range.min(), range.max())];
    }
    Vec::new()
}

/// Most webcams only reach HD at full speed as JPEG. Their uncompressed modes
/// fall to 5 or 10 fps, and "any raw video" would pick one of those.
pub fn best_mode(caps: &gst::Caps, (width, height): (u32, u32), fps: u32) -> Option<Mode> {
    let limit = f64::from(fps);
    let mut best: Option<(Mode, (bool, i64, i64, bool))> = None;
    for s in caps.iter() {
        let jpeg = match s.name().as_str() {
            "video/x-raw" => false,
            "image/jpeg" => true,
            _ => continue,
        };
        let (Ok(w), Ok(h), Ok(rate)) = (
            s.get::<i32>("width"),
            s.get::<i32>("height"),
            s.value("framerate"),
        ) else {
            continue;
        };
        if w < 2 || h < 2 {
            continue;
        }
        for rate in rates(rate, fps) {
            let mode = Mode {
                width: w,
                height: h,
                rate,
                jpeg,
            };
            if mode.fps() < 1. {
                continue;
            }
            // Detail beyond the canvas only costs conversion time.
            let (long, short) = (w.max(h), w.min(h));
            let (max_long, max_short) = (width.max(height) as i32, width.min(height) as i32);
            let area = i64::from(w) * i64::from(h);
            let detail = if long > max_long || short > max_short {
                // Still usable, but worse than any mode that fits.
                -area
            } else {
                area
            };
            let score = (
                mode.fps() >= limit.min(24.),
                detail,
                (mode.fps().min(limit) * 100.) as i64,
                !jpeg,
            );
            if best.as_ref().is_none_or(|(_, top)| score > *top) {
                best = Some((mode, score));
            }
        }
    }
    best.map(|(mode, _)| mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn pick(text: &str, size: (u32, u32), fps: u32) -> Option<(i32, i32, i32, bool)> {
        gst::init().unwrap();
        let caps = gst::Caps::from_str(text).unwrap();
        best_mode(&caps, size, fps).map(|m| (m.width, m.height, m.rate.numer() / m.rate.denom(), m.jpeg))
    }

    #[test]
    fn a_webcam_uses_fast_jpeg_instead_of_a_slideshow() {
        let webcam = "video/x-raw,format=YUY2,width=1920,height=1080,framerate=5/1;\
            video/x-raw,format=YUY2,width=1280,height=720,framerate={(fraction)10/1,(fraction)5/1};\
            video/x-raw,format=YUY2,width=640,height=480,framerate=30/1;\
            image/jpeg,width=1920,height=1080,framerate={(fraction)30/1,(fraction)15/1};\
            image/jpeg,width=1280,height=720,framerate=60/1";
        assert_eq!(pick(webcam, (1920, 1080), 60), Some((1920, 1080, 30, true)));
        assert_eq!(pick(webcam, (1280, 720), 60), Some((1280, 720, 60, true)));
        // A vertical canvas wants the same landscape modes.
        assert_eq!(pick(webcam, (1080, 1920), 60), Some((1920, 1080, 30, true)));
    }

    #[test]
    fn capture_cards_keep_their_uncompressed_60_fps() {
        let card = "video/x-raw,format=NV12,width=3840,height=2160,framerate=30/1;\
            video/x-raw,format=NV12,width=1920,height=1080,framerate=[1/1,120/1];\
            image/jpeg,width=1920,height=1080,framerate=60/1";
        assert_eq!(pick(card, (1920, 1080), 60), Some((1920, 1080, 60, false)));
        assert_eq!(pick(card, (1920, 1080), 30), Some((1920, 1080, 30, false)));
    }

    #[test]
    fn falls_back_to_whatever_the_device_has() {
        let big = "video/x-raw,width=3840,height=2160,framerate=30/1;video/x-raw,width=2560,height=1440,framerate=30/1";
        assert_eq!(pick(big, (1280, 720), 30), Some((2560, 1440, 30, false)));
        let slow = "video/x-raw,width=640,height=480,framerate=15/2";
        assert_eq!(pick(slow, (1920, 1080), 60), Some((640, 480, 7, false)));
        assert_eq!(
            pick(
                "video/x-h264,width=640,height=480,framerate=30/1",
                (1920, 1080),
                60
            ),
            None
        );
        assert_eq!(
            pick(
                "video/x-raw,width=[1,9],height=480,framerate=30/1",
                (1920, 1080),
                60
            ),
            None
        );
    }
}
