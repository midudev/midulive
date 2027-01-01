#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/config/output.rs"]
mod output;
pub use output::*;

use std::sync::atomic::{AtomicU64, Ordering};
pub fn new_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
pub struct Config {
    #[cfg(test)]
    pub audio: AudioSettings,
}
impl Config {
    pub fn dest_canvas(&self, _: &Destination) -> Canvas {
        Canvas::Main
    }
}

impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Destination")
            .field("id", &self.id)
            .field("platform", &self.platform)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
        self.server.zeroize();
    }
}

#[test]
fn diagnostics_omit_private_connection_details() {
    let mut dest = Destination::new(Platform::Custom);
    dest.server = "rtmps://stream.example/private-path".into();
    dest.key = "private-key".into();
    assert!(!format!("{dest:?}").contains("private"));
}
