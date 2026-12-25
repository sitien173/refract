//! Port of `server/src/refract/api/mcp/checkpoint_patch.py`: write a checkpoint diff patch to an owner-only file.
//!
//! The port lives in `board_handoffs::write_patch` (Phase 11), which the board worker commands share. This module
//! re-exports it so the MCP code names one function.

pub(crate) use crate::board_handoffs::write_patch;
