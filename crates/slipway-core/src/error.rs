//! The domain error type shared across Slipway's crates.

use crate::tailscale::TailscaleError;

/// Everything that can go wrong inside Slipway's domain logic.
///
/// The variants are deliberately coarse: callers need to know whether to
/// surface the message to the user, not which subsystem failed.
#[derive(Debug, thiserror::Error)]
pub enum SlipwayError {
    /// Reading or writing a file, socket, or other OS resource failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Talking to the local `tailscaled` LocalAPI failed.
    #[error(transparent)]
    Tailscale(#[from] TailscaleError),

    /// The user's config or state file could not be parsed or is invalid.
    #[error("config error: {0}")]
    Config(String),

    /// Starting or driving the desktop tray backend failed.
    #[error("tray error: {0}")]
    Tray(String),
}

/// Convenience alias used throughout the workspace.
pub type Result<T, E = SlipwayError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_convert_and_render() {
        let error = SlipwayError::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such socket",
        ));
        assert!(error.to_string().contains("no such socket"));
    }

    #[test]
    fn tailscale_errors_keep_their_own_message() {
        let error = SlipwayError::from(TailscaleError::OperatorRequired {
            user: "alice".into(),
        });
        assert!(
            error
                .to_string()
                .contains("sudo tailscale set --operator=alice")
        );
    }

    #[test]
    fn domain_errors_render_their_message() {
        assert_eq!(
            SlipwayError::Config("bad group name".into()).to_string(),
            "config error: bad group name",
        );
        assert_eq!(
            SlipwayError::Tray("no StatusNotifierHost".into()).to_string(),
            "tray error: no StatusNotifierHost",
        );
    }
}
