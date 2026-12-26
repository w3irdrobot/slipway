//! Talking to the local `tailscaled` (decision D-001).
//!
//! [`TailscaleClient`] is the seam other platforms plug into; Linux uses
//! [`UnixLocalApiClient`] over `tailscaled`'s Unix socket. Nothing here
//! opens a network connection: the LocalAPI is a local socket (D-006).

mod model;
mod operator;
mod unix;
mod wire;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use futures_util::Stream;

pub use model::{
    ActiveExitNode, BackendState, ExitNodeKind, ExitNodeSuggestion, GeoLocation, IpnEvent, NodeId,
    PeerInfo, PrefsSnapshot, TailnetSnapshot,
};
pub use operator::{LocalUser, check_operator_access};
pub use unix::{DEFAULT_SOCKET_PATH, UnixLocalApiClient};

/// The live stream from `watch-ipn-bus`.
///
/// It never ends on its own: when the daemon goes away it yields an error and
/// keeps reconnecting with backoff. Drop it to stop watching.
pub type IpnEventStream = Pin<Box<dyn Stream<Item = Result<IpnEvent, TailscaleError>> + Send>>;

/// Reads and changes `tailscaled`'s state.
pub trait TailscaleClient: Send + Sync {
    fn status(&self) -> impl Future<Output = Result<TailnetSnapshot, TailscaleError>> + Send;

    fn prefs(&self) -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    /// Brings Tailscale up (`WantRunning = true`). Returns the new prefs.
    fn connect(&self) -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    /// Takes Tailscale down (`WantRunning = false`). Returns the new prefs.
    fn disconnect(&self) -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    /// Routes traffic through `node`. Returns the new prefs.
    fn set_exit_node(
        &self,
        node: &NodeId,
    ) -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    /// Stops using an exit node. Returns the new prefs.
    fn clear_exit_node(&self)
    -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    /// Whether the local network stays reachable while an exit node is in
    /// use. Returns the new prefs.
    fn set_allow_lan_access(
        &self,
        allow: bool,
    ) -> impl Future<Output = Result<PrefsSnapshot, TailscaleError>> + Send;

    fn suggest_exit_node(
        &self,
    ) -> impl Future<Output = Result<ExitNodeSuggestion, TailscaleError>> + Send;

    /// Starts an interactive login. The login URL arrives afterwards on the
    /// IPN bus as [`IpnEvent::browse_to_url`] and in the status `AuthURL`.
    fn login_interactive(&self) -> impl Future<Output = Result<(), TailscaleError>> + Send;

    fn watch_ipn_bus(&self) -> IpnEventStream;
}

/// Everything that can go wrong talking to `tailscaled`.
#[derive(Debug, thiserror::Error)]
pub enum TailscaleError {
    /// The socket is missing, refused the connection, or dropped it:
    /// `tailscaled` is not running or is restarting.
    #[error("tailscaled is not reachable at {}: {source}", socket.display())]
    DaemonUnavailable {
        socket: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// This user may read Tailscale's state but not change it (D-002).
    #[error(
        "Slipway needs permission to change Tailscale settings; run `{}` once",
        operator_command(user)
    )]
    OperatorRequired { user: String },

    /// `tailscaled` answered with something Slipway could not parse.
    #[error("tailscaled sent an unexpected response from {endpoint}: {source}")]
    MalformedResponse {
        endpoint: String,
        #[source]
        source: serde_json::Error,
    },

    /// `tailscaled` refused the request for a reason other than permissions.
    #[error("tailscaled answered {endpoint} with HTTP {status}: {body}")]
    HttpStatus {
        endpoint: String,
        status: u16,
        body: String,
    },

    /// The HTTP exchange over the socket broke part-way.
    #[error("talking to tailscaled at {endpoint} failed: {source}")]
    Transport {
        endpoint: String,
        #[source]
        source: hyper::Error,
    },
}

impl TailscaleError {
    /// The command that grants operator access, for a copy button. `None` for
    /// every other error.
    pub fn operator_command(&self) -> Option<String> {
        match self {
            Self::OperatorRequired { user } => Some(operator_command(user)),
            _ => None,
        }
    }
}

fn operator_command(user: &str) -> String {
    format!("sudo tailscale set --operator={user}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_error_names_the_exact_command() {
        let error = TailscaleError::OperatorRequired {
            user: "alice".into(),
        };

        assert_eq!(
            error.operator_command().as_deref(),
            Some("sudo tailscale set --operator=alice"),
        );
        assert!(
            error
                .to_string()
                .contains("`sudo tailscale set --operator=alice`")
        );
    }

    #[test]
    fn other_errors_have_no_operator_command() {
        let error = TailscaleError::HttpStatus {
            endpoint: "/localapi/v0/status".into(),
            status: 500,
            body: "boom".into(),
        };

        assert_eq!(error.operator_command(), None);
    }
}
