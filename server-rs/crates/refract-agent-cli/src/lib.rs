//! Port of `coding_agent_cli/__init__.py`: run coding-agent CLIs, stream typed events, and return a
//! classified result.

pub mod api;
pub mod args;
pub mod classify;
pub mod driver;
pub mod drivers;
pub mod events;
pub mod platform;
pub mod registry;
pub mod transport;
pub mod types;

pub use api::{EventStream, check, run, stream};
pub use driver::{CliDriver, Facts, Launch, RequestError};
pub use events::Event;
pub use registry::DriverRegistry;
pub use types::{Capabilities, Diagnostic, ErrorCode, Outcome, Request, RunResult, Usage};

/// The version of the Python library that this crate ports.
pub const LIBRARY_VERSION: &str = "0.3.0";
