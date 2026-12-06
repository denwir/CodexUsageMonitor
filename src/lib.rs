pub mod analytics;
pub mod config;
pub mod domain;
#[cfg(any(windows, test))]
mod history;
#[cfg(windows)]
pub mod platform;
pub mod provider;
#[cfg(windows)]
mod ui;
