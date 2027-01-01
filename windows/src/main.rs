#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[macro_use]
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../src/i18n.rs"]
mod i18n;
#[path = "../../crates/portable/config.rs"]
mod config;
mod disk;
#[path = "../../crates/portable/endpoint.rs"]
mod endpoint;
#[path = "../../crates/portable/engine.rs"]
mod engine;
#[path = "../../crates/portable/files.rs"]
mod files;
#[allow(dead_code)]
#[cfg_attr(test, allow(deprecated))]
#[rustfmt::skip]
#[path = "../../src/http.rs"]
mod http;
#[rustfmt::skip]
#[path = "../../src/tls.rs"]
mod tls;
#[path = "../../crates/portable/update.rs"]
mod updates;
#[rustfmt::skip]
#[path = "../../src/version.rs"]
mod version;

#[path = "../../crates/portable/avc.rs"]
mod avc;
mod capture;
mod encoder;
mod gpu;
mod mf;
use engine::session;
mod controls;
mod credentials;
mod logging;
mod selftest;
mod sound;
mod studio;
mod ui;
mod update;
fn launch() -> anyhow::Result<()> {
    // Load optional runtimes and codecs from trusted system locations.
    use windows::Win32::System::LibraryLoader::*;
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)? };
    i18n::apply(i18n::Language::System);
    logging::init();
    let _com = mf::Apartment::new()?;
    let _media = mf::Media::start()?;
    if std::env::args_os().any(|a| a == "--selftest") {
        return selftest::run(std::env::args_os().any(|a| a == "--software"));
    }
    update::clean_leftovers();
    ui::run()
}
fn main() {
    if let Err(e) = launch() {
        log::error!("{e:#}");
        use windows::{
            Win32::UI::WindowsAndMessaging::*,
            core::{HSTRING, w},
        };
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(format!("{e:#}")),
                w!("Midulive · Windows BETA"),
                MB_OK | MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}
