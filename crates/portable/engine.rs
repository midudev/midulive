//! Reuse the production packet, network and MP4 implementations directly.
//! Neither native workspace builds the Metal engine or the macOS UI.
#[cfg(test)]
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/engine/core/outputs/test_server.rs"]
pub mod core;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/engine/flv.rs"]
pub mod flv;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/engine/output.rs"]
pub mod output;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/engine/recorder.rs"]
pub mod recorder;
#[rustfmt::skip]
#[path = "../../src/engine/rtmp.rs"]
pub mod rtmp;

// Private RTMP commands include application paths and publishing keys.
// Clear the transient AMF strings as well as the long-lived destinations.
impl Drop for flv::Amf {
    fn drop(&mut self) {
        if let Self::String(value) = self {
            zeroize::Zeroize::zeroize(value);
        }
    }
}

pub mod video_encoder {
    use std::sync::Arc;
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum KeyframeNeed {
        Now,
        Recovery,
    }
    pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;
}
pub mod audio {
    pub const SAMPLE_RATE: u32 = 48_000;
    pub type AudioSinkFn = Box<dyn Fn(super::flv::MediaPacket) + Send + Sync>;
}
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/engine/voice.rs"]
pub mod voice;

#[cfg(target_os = "linux")]
#[rustfmt::skip]
#[path = "../../src/engine/core/outputs/governor.rs"]
pub mod governor;

#[path = "outputs.rs"]
pub mod outputs;

#[cfg(windows)]
#[path = "../../windows/src/engine_session.rs"]
pub mod session;

#[cfg(all(test, windows))]
#[path = "../../windows/src/tests.rs"]
mod tests;
