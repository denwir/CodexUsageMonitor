pub mod analytics;
pub mod config;
#[cfg(any(windows, test))]
mod dashboard_cache;
pub mod domain;
#[cfg(any(windows, test))]
mod history;
#[cfg(any(windows, test))]
mod identity;
#[cfg(windows)]
pub mod platform;
pub mod provider;
#[cfg(any(windows, test))]
mod taskbar_visibility;
#[cfg(windows)]
mod ui;
