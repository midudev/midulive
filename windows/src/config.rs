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
