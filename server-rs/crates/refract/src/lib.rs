//! The Refract server library.

pub mod api;
pub mod channel;
pub mod checkpoint_support;
pub mod checkpoints;
pub mod cli;
pub mod config;
pub mod daemon_control;
pub mod host_tokens;
pub mod installer;
pub mod logging_setup;
pub mod memory;
pub mod models;
pub mod notifications;
pub mod quotas;
pub mod runner;
pub mod runtime;
pub mod scheduling;
pub mod service;
pub mod store;
pub mod telegram;
pub mod updater;
pub mod watch;

/// The version of the crate, which is the release version that the version script reads and writes.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
