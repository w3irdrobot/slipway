//! Shared domain types for Slipway.
//!
//! The domain model lives here, separate from the GUI, so future non-GUI
//! entry points (such as `slipway rotate` talking to a running instance)
//! share the same vocabulary as the tray app.

pub mod config;
pub mod error;
pub mod groups;
pub mod state;
pub mod tailscale;

pub use error::{Result, SlipwayError};
pub use state::ConnectionState;
