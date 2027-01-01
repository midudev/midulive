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
#[cfg(feature = "desktop")]
mod devices;
#[cfg(feature = "desktop")]
mod feed;
mod graph;
#[cfg(feature = "desktop")]
#[allow(dead_code)]
#[cfg_attr(test, allow(deprecated))]
#[rustfmt::skip]
#[path = "../../src/http.rs"]
mod http;
mod logging;
#[cfg(feature = "desktop")]
mod overlay;
mod portal;
#[cfg(feature = "desktop")]
mod program;
#[cfg(feature = "desktop")]
mod scene;
#[cfg(feature = "desktop")]
mod secrets;
mod session;
mod settings;
#[cfg(feature = "desktop")]
mod stage;
#[cfg(feature = "desktop")]
mod store;
#[cfg(feature = "desktop")]
mod studio;
#[cfg(feature = "desktop")]
mod twitch;
#[cfg(feature = "desktop")]
mod ui;
#[cfg(feature = "desktop")]
mod update;
#[cfg(feature = "desktop")]
#[path = "../../crates/portable/update.rs"]
mod updates;
#[cfg(feature = "desktop")]
#[rustfmt::skip]
#[path = "../../src/version.rs"]
mod version;

use anyhow::{Result, ensure};
use std::sync::{Arc, atomic::AtomicBool};

#[link(name = "X11")]
unsafe extern "C" {
    fn XInitThreads() -> std::ffi::c_int;
}

fn init() -> Result<()> {
    if log::set_logger(&logging::Stderr).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    // ximagesrc needs Xlib threading enabled before GTK or any worker starts.
    ensure!(unsafe { XInitThreads() } != 0, "Xlib thread support required");
    i18n::apply(i18n::Language::System);
    gst::init()?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        logging::say(std::io::stdout(), cli::HELP);
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        logging::say(std::io::stdout(), concat!("midulive ", env!("CARGO_PKG_VERSION")));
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
    let report = session::run(
        settings,
        stop,
        |status| logging::say(std::io::stderr(), &status.line()),
        None,
    )?;
    logging::say(std::io::stdout(), &report.summary());
    Ok(())
}

#[cfg(all(test, feature = "desktop"))]
mod studio_tests;
#[cfg(test)]
mod tests;
