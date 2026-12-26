//! The MCP API of the daemon.
//!
//! `tools`, `board`, and `board_checkpoint` hold the ten tools. `responses` holds the byte limits and the
//! error boundary. `tasks` holds the `io.modelcontextprotocol/tasks` extension. `app` holds the router, the bearer
//! check, and the runtime token files.

pub mod app;
pub mod board;
pub mod board_checkpoint;
pub mod checkpoint_patch;
pub mod listing;
pub mod progress_validation;
pub mod responses;
pub mod structured;
pub mod tasks;
pub mod tools;
