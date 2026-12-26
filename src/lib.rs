#![cfg_attr(test, allow(clippy::field_reassign_with_default))]
//! Termidesk mouse emulator library.

pub mod activity;
pub mod autostart;
pub mod cli;
pub mod config;
pub mod elevate;
pub mod engine;
pub mod geometry;
pub mod idle;
pub mod input;
pub mod integrity;
pub mod logging;
pub mod path;
pub mod runtime;
pub mod window;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
