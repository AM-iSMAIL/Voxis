//! Voxis native Windows desktop UI and 60Hz Direct2D/Win32 overlay.

#![allow(clippy::too_many_arguments)]

pub mod draw;
pub mod store;
pub mod theme;

#[cfg(windows)]
pub mod app_runtime;
#[cfg(windows)]
pub mod command_box;
#[cfg(windows)]
pub mod controls;
#[cfg(windows)]
pub mod history;
#[cfg(windows)]
pub mod model;
#[cfg(windows)]
pub mod onboarding;
#[cfg(windows)]
pub mod overlay;
#[cfg(windows)]
pub mod render;
#[cfg(windows)]
pub mod selftest;
#[cfg(windows)]
pub mod settings;
#[cfg(windows)]
pub mod state;
#[cfg(windows)]
pub mod tray;
