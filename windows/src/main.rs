#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[macro_use]
#[path = "../../src/i18n.rs"]
mod i18n;
mod config;
mod disk;
mod engine;
#[path = "../../src/tls.rs"]
mod tls;

fn main() {}
mod avc;
mod gpu;
mod mf;
mod session;
#[cfg(test)]
mod tests;
