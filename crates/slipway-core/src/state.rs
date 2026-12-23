//! Connection state shared by the tray icon and the UI.

/// Tailscale connection state, as Slipway presents it.
///
/// This drives the tray icon and the Tailnet view's status line. It is a
/// distilled view of `tailscaled`'s status; states like `NeedsLogin` arrive
/// with the LocalAPI integration (ticket 002).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    /// Tailscale is not connected.
    #[default]
    Disconnected,
    /// Tailscale is connected without an exit node.
    Connected,
    /// Traffic is leaving the tailnet through an exit node.
    ExitNodeActive,
}

impl ConnectionState {
    /// Short human-readable label, e.g. for the tray tooltip.
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connected => "Connected",
            Self::ExitNodeActive => "Exit node active",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_name_every_state() {
        assert_eq!(ConnectionState::Disconnected.label(), "Disconnected");
        assert_eq!(ConnectionState::Connected.label(), "Connected");
        assert_eq!(ConnectionState::ExitNodeActive.label(), "Exit node active");
    }

    #[test]
    fn fresh_state_is_disconnected() {
        assert_eq!(ConnectionState::default(), ConnectionState::Disconnected);
    }
}
