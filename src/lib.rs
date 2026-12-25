pub mod analytics;
pub mod config;
pub mod domain;
#[cfg(any(windows, test))]
mod history;
#[cfg(any(windows, test))]
mod identity;
#[cfg(windows)]
pub mod platform;
pub mod provider;
pub mod subscription;
#[cfg(windows)]
mod ui;
