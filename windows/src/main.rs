#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[macro_use]
#[path = "../../src/i18n.rs"]
mod i18n;
#[path = "../../src/tls.rs"]
mod tls;
mod config;
mod engine;
mod disk;

fn main() {}
