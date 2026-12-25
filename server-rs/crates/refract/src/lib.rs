//! The Refract server library.

pub mod api;
pub mod board_handoffs;
pub mod channel;
pub mod checkpoints;
pub mod cli;
pub mod config;
pub mod daemon_control;
pub mod host_tokens;
pub mod installer;
pub mod logging_setup;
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

/// The version of the crate, which the version script keeps equal to `server/pyproject.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_the_release_version() {
        let project = include_str!("../../../../server/pyproject.toml");
        let line = format!("version = \"{VERSION}\"");
        assert!(project.lines().any(|found| found == line), "{line}");
    }
}
