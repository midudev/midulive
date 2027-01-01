//! Configuración persistente: escenas, fuentes, destinos y ajustes de salida.

mod countdown;
mod credentials;
mod migrations;
mod models;
mod output;
mod persistence;
mod sources;

pub use countdown::*;
pub use models::*;
pub use output::*;
pub use persistence::next_save_seq;
#[cfg(test)]
pub use persistence::use_test_dir;
pub use sources::*;

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub fn new_id() -> u64 {
    let seed = NEXT_ID.load(Ordering::Relaxed);
    if seed == 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(1);
        let _ = NEXT_ID.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    }
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod canvas_tests;
#[cfg(test)]
mod countdown_tests;
