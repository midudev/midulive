//! Native Linux frontend, with a headless capture mode for automation and CI.
#[macro_use]
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/i18n.rs"]
mod i18n;
#[path = "../../crates/portable/config.rs"]
mod config;
#[path = "../../crates/portable/endpoint.rs"]
mod endpoint;
#[path = "../../crates/portable/engine.rs"]
mod engine;
#[path = "../../crates/portable/files.rs"]
mod files;
#[rustfmt::skip]
#[path = "../../src/tls.rs"]
mod tls;
#[path = "../../crates/portable/avc.rs"]
mod avc;

mod cli;
mod desktop_cache;
mod graph;
mod portal;
mod session;
mod settings;
#[cfg(feature = "desktop")]
mod ui;

use anyhow::{Result, ensure};
use std::sync::{Arc, atomic::AtomicBool};

#[link(name = "X11")]
unsafe extern "C" {
    fn XInitThreads() -> std::ffi::c_int;
}

fn init() -> Result<()> {
    // ximagesrc needs Xlib threading enabled before GTK or any worker starts.
    ensure!(unsafe { XInitThreads() } != 0, "Xlib thread support required");
    i18n::apply(i18n::Language::System);
    gst::init()?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", cli::HELP);
        return Ok(());
    }
    init()?;
    if args.is_empty() {
        #[cfg(feature = "desktop")]
        return ui::run();
        #[cfg(not(feature = "desktop"))]
        anyhow::bail!("{}", cli::HELP);
    }
    let settings = cli::parse(args)?;
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    let report = session::run(settings, stop, |status| eprintln!("{}", status.line()), None)?;
    println!("{}", report.summary());
    Ok(())
}

#[cfg(test)]
mod tests;
