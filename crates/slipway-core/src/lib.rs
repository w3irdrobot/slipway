//! Shared LocalAPI, configuration, scheduling and single-instance support.

pub mod config;
pub mod error;
pub mod groups;
pub mod ipc;
pub mod rotation;
pub mod scheduler;
pub mod state;
pub mod state_store;
pub mod tailscale;

pub use error::{Result, SlipwayError};
pub use state::ConnectionState;
