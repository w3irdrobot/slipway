//! The Linux LocalAPI client: HTTP/1.1 over `tailscaled`'s Unix socket.
//!
//! Every request opens its own connection; the socket is local, so there is
//! nothing worth pooling. The client runs on tokio and must be polled from
//! inside a tokio runtime.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

use super::model::{ExitNodeSuggestion, IpnEvent, NodeId, PrefsSnapshot, TailnetSnapshot};
use super::operator::LocalUser;
use super::wire::{self, MaskedPrefs};
use super::{IpnEventStream, TailscaleClient, TailscaleError};

/// Where `tailscaled` listens on Linux unless `TS_SOCKET` says otherwise.
pub const DEFAULT_SOCKET_PATH: &str = "/run/tailscale/tailscaled.sock";

/// The same override the `tailscale` CLI honors.
const SOCKET_ENV_VAR: &str = "TS_SOCKET";

/// `tailscaled` expects this `Host` on LocalAPI requests.
const LOCALAPI_HOST: &str = "local-tailscaled.sock";

const STATUS_ENDPOINT: &str = "/localapi/v0/status";
const PREFS_ENDPOINT: &str = "/localapi/v0/prefs";
const SUGGEST_EXIT_NODE_ENDPOINT: &str = "/localapi/v0/suggest-exit-node";
const LOGIN_INTERACTIVE_ENDPOINT: &str = "/localapi/v0/login-interactive";
const WATCH_IPN_BUS_ENDPOINT: &str = "/localapi/v0/watch-ipn-bus";

/// `ipn.NotifyWatchOpt` bits for the IPN bus subscription.
const NOTIFY_INITIAL_STATE: u32 = 1 << 1;
const NOTIFY_INITIAL_PREFS: u32 = 1 << 2;
const NOTIFY_NO_PRIVATE_KEYS: u32 = 1 << 4;
const NOTIFY_PEER_CHANGES: u32 = 1 << 12;

/// Initial state and prefs prompt a refresh after each reconnect. Newer
/// daemons only send peer changes to watchers that request them.
///
/// Don't add `NotifyRateLimit` (`1 << 8`): current `tailscaled` rejects it
/// with HTTP 400 as obsolete, and the watcher would never connect.
const WATCH_MASK: u32 =
    NOTIFY_INITIAL_STATE | NOTIFY_INITIAL_PREFS | NOTIFY_NO_PRIVATE_KEYS | NOTIFY_PEER_CHANGES;

/// `tailscaled` words its permission refusals this way.
const ACCESS_DENIED_MARKER: &str = "access denied";

const RECONNECT_DELAY_INITIAL: Duration = Duration::from_millis(250);
const RECONNECT_DELAY_MAX: Duration = Duration::from_secs(10);

/// Talks to `tailscaled` over its Unix socket.
#[derive(Clone, Debug)]
pub struct UnixLocalApiClient {
    socket: PathBuf,
}

impl UnixLocalApiClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// Uses `$TS_SOCKET` if set, otherwise [`DEFAULT_SOCKET_PATH`].
    pub fn from_env() -> Self {
        Self::new(socket_path_from(std::env::var_os(SOCKET_ENV_VAR)))
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn get_json<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, TailscaleError> {
        let body = self.call(Method::GET, endpoint, Bytes::new()).await?;
        parse_json(endpoint, &body)
    }

    async fn patch_prefs(&self, changes: MaskedPrefs) -> Result<PrefsSnapshot, TailscaleError> {
        let request_body = serde_json::to_vec(&changes).expect("MaskedPrefs always serializes");
        let body = self
            .call(Method::PATCH, PREFS_ENDPOINT, Bytes::from(request_body))
            .await?;
        let prefs: wire::Prefs = parse_json(PREFS_ENDPOINT, &body)?;
        Ok(prefs.into())
    }

    /// Sends one request and returns the whole response body.
    async fn call(
        &self,
        method: Method,
        endpoint: &str,
        body: Bytes,
    ) -> Result<Bytes, TailscaleError> {
        let response = self.open(method, endpoint, body).await?;
        let collected = response
            .into_body()
            .collect()
            .await
            .map_err(|source| transport_error(endpoint, source))?;
        Ok(collected.to_bytes())
    }

    /// Sends one request and returns the successful response with its body
    /// still unread, so the IPN bus can stream it.
    async fn open(
        &self,
        method: Method,
        endpoint: &str,
        body: Bytes,
    ) -> Result<Response<Incoming>, TailscaleError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|source| self.daemon_unavailable(source))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|source| transport_error(endpoint, source))?;
        // A connection failure also fails the request or body read below,
        // which is where it gets reported.
        tokio::spawn(connection);

        let mut request = Request::builder()
            .method(method)
            .uri(endpoint)
            .header(header::HOST, LOCALAPI_HOST);
        let has_body = !body.is_empty();
        if has_body {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Full::new(body))
            .expect("LocalAPI endpoints are valid request URIs");
        let response = sender
            .send_request(request)
            .await
            .map_err(|source| transport_error(endpoint, source))?;

        if response.status().is_success() {
            return Ok(response);
        }
        Err(refusal_error(endpoint, response).await)
    }

    fn daemon_unavailable(&self, source: io::Error) -> TailscaleError {
        TailscaleError::DaemonUnavailable {
            socket: self.socket.clone(),
            source,
        }
    }
}

impl TailscaleClient for UnixLocalApiClient {
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        let status: wire::Status = self.get_json(STATUS_ENDPOINT).await?;
        Ok(status.into())
    }

    async fn prefs(&self) -> Result<PrefsSnapshot, TailscaleError> {
        let prefs: wire::Prefs = self.get_json(PREFS_ENDPOINT).await?;
        Ok(prefs.into())
    }

    async fn connect(&self) -> Result<PrefsSnapshot, TailscaleError> {
        self.patch_prefs(MaskedPrefs::want_running(true)).await
    }

    async fn disconnect(&self) -> Result<PrefsSnapshot, TailscaleError> {
        self.patch_prefs(MaskedPrefs::want_running(false)).await
    }

    async fn set_exit_node(&self, node: &NodeId) -> Result<PrefsSnapshot, TailscaleError> {
        self.patch_prefs(MaskedPrefs::exit_node_id(node.as_str()))
            .await
    }

    async fn clear_exit_node(&self) -> Result<PrefsSnapshot, TailscaleError> {
        let no_exit_node = "";
        self.patch_prefs(MaskedPrefs::exit_node_id(no_exit_node))
            .await
    }

    async fn set_allow_lan_access(&self, allow: bool) -> Result<PrefsSnapshot, TailscaleError> {
        self.patch_prefs(MaskedPrefs::exit_node_allow_lan_access(allow))
            .await
    }

    async fn suggest_exit_node(&self) -> Result<ExitNodeSuggestion, TailscaleError> {
        let body = self
            .call(Method::POST, SUGGEST_EXIT_NODE_ENDPOINT, Bytes::new())
            .await?;
        let suggestion: wire::ExitNodeSuggestion = parse_json(SUGGEST_EXIT_NODE_ENDPOINT, &body)?;
        Ok(suggestion.into())
    }

    async fn login_interactive(&self) -> Result<(), TailscaleError> {
        self.call(Method::POST, LOGIN_INTERACTIVE_ENDPOINT, Bytes::new())
            .await?;
        Ok(())
    }

    fn watch_ipn_bus(&self) -> IpnEventStream {
        let watch = IpnBusWatch::new(self.clone());
        Box::pin(futures_util::stream::unfold(
            watch,
            |mut watch| async move {
                let item = watch.next_event().await;
                Some((item, watch))
            },
        ))
    }
}

/// Turns a non-2xx response into an error, reading its body for the reason.
async fn refusal_error(endpoint: &str, response: Response<Incoming>) -> TailscaleError {
    let status = response.status();
    // The body is only an explanation; if it can't be read, the status code
    // still says what happened.
    let body = match response.into_body().collect().await {
        Ok(collected) => String::from_utf8_lossy(&collected.to_bytes())
            .trim()
            .to_owned(),
        Err(_) => String::new(),
    };

    let is_forbidden = status == StatusCode::FORBIDDEN;
    let says_access_denied = body.to_lowercase().contains(ACCESS_DENIED_MARKER);
    if is_forbidden || says_access_denied {
        return TailscaleError::OperatorRequired {
            user: LocalUser::current().name_for_command(),
        };
    }

    TailscaleError::HttpStatus {
        endpoint: endpoint.to_owned(),
        status: status.as_u16(),
        body,
    }
}

fn parse_json<T: DeserializeOwned>(endpoint: &str, body: &[u8]) -> Result<T, TailscaleError> {
    serde_json::from_slice(body).map_err(|source| TailscaleError::MalformedResponse {
        endpoint: endpoint.to_owned(),
        source,
    })
}

fn transport_error(endpoint: &str, source: hyper::Error) -> TailscaleError {
    TailscaleError::Transport {
        endpoint: endpoint.to_owned(),
        source,
    }
}

fn socket_path_from(ts_socket: Option<OsString>) -> PathBuf {
    match ts_socket {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(DEFAULT_SOCKET_PATH),
    }
}

/// The state behind [`UnixLocalApiClient::watch_ipn_bus`]'s stream.
struct IpnBusWatch {
    client: UnixLocalApiClient,
    endpoint: String,
    lines: Option<NotifyLines>,
    /// How long to wait before the next connection attempt; `None` connects
    /// straight away.
    reconnect_delay: Option<Duration>,
}

impl IpnBusWatch {
    fn new(client: UnixLocalApiClient) -> Self {
        Self {
            client,
            endpoint: format!("{WATCH_IPN_BUS_ENDPOINT}?mask={WATCH_MASK}"),
            lines: None,
            reconnect_delay: None,
        }
    }

    /// Waits for the next notification, connecting first if needed.
    ///
    /// Losing the connection yields one error and drops it; the next call
    /// reconnects after a delay that doubles with each failure, up to
    /// [`RECONNECT_DELAY_MAX`]. The delay only resets once a notification
    /// arrives, so a daemon that accepts and then hangs up straight away
    /// still gets backed off from.
    async fn next_event(&mut self) -> Result<IpnEvent, TailscaleError> {
        if self.lines.is_none() {
            let lines = self.reconnect().await?;
            self.lines = Some(lines);
        }
        let lines = self.lines.as_mut().expect("connected just above");

        match lines.next_line().await {
            Ok(Some(line)) => {
                self.reconnect_delay = None;
                let notify: wire::Notify = parse_json(WATCH_IPN_BUS_ENDPOINT, &line)?;
                Ok(notify.into())
            }
            Ok(None) => {
                self.connection_lost();
                let closed = io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "tailscaled closed the IPN bus",
                );
                Err(self.client.daemon_unavailable(closed))
            }
            Err(source) => {
                self.connection_lost();
                Err(transport_error(WATCH_IPN_BUS_ENDPOINT, source))
            }
        }
    }

    async fn reconnect(&mut self) -> Result<NotifyLines, TailscaleError> {
        if let Some(delay) = self.reconnect_delay {
            tokio::time::sleep(delay).await;
        }

        match self
            .client
            .open(Method::GET, &self.endpoint, Bytes::new())
            .await
        {
            Ok(response) => Ok(NotifyLines::new(response.into_body())),
            Err(error) => {
                self.back_off();
                Err(error)
            }
        }
    }

    fn connection_lost(&mut self) {
        self.lines = None;
        self.back_off();
    }

    fn back_off(&mut self) {
        let next_delay = match self.reconnect_delay {
            None => RECONNECT_DELAY_INITIAL,
            Some(delay) => (delay * 2).min(RECONNECT_DELAY_MAX),
        };
        self.reconnect_delay = Some(next_delay);
    }
}

/// Splits the IPN bus body into its newline-delimited JSON messages.
struct NotifyLines {
    body: Incoming,
    buffer: BytesMut,
}

impl NotifyLines {
    fn new(body: Incoming) -> Self {
        Self {
            body,
            buffer: BytesMut::new(),
        }
    }

    /// The next non-empty line, without its newline. `None` once the body
    /// ends.
    async fn next_line(&mut self) -> Result<Option<Bytes>, hyper::Error> {
        loop {
            if let Some(newline) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let mut line = self.buffer.split_to(newline + 1);
                line.truncate(newline);
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                return Ok(Some(line.freeze()));
            }

            let Some(frame) = self.body.frame().await else {
                return Ok(None);
            };
            // Trailers are the only non-data frames; the IPN bus sends none.
            if let Ok(data) = frame?.into_data() {
                self.buffer.extend_from_slice(&data);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_socket_overrides_the_default_path() {
        let path = socket_path_from(Some("/tmp/custom.sock".into()));

        assert_eq!(path, PathBuf::from("/tmp/custom.sock"));
    }

    #[test]
    fn default_path_is_used_without_ts_socket() {
        assert_eq!(socket_path_from(None), PathBuf::from(DEFAULT_SOCKET_PATH));
    }

    #[test]
    fn empty_ts_socket_falls_back_to_the_default_path() {
        let path = socket_path_from(Some(OsString::new()));

        assert_eq!(path, PathBuf::from(DEFAULT_SOCKET_PATH));
    }

    #[test]
    fn watch_mask_asks_for_initial_state_prefs_and_peer_changes_without_keys() {
        assert_eq!(WATCH_MASK, 2 | 4 | 16 | (1 << 12));
    }

    #[test]
    fn reconnect_delay_doubles_up_to_the_cap() {
        let mut watch = IpnBusWatch::new(UnixLocalApiClient::new("/nonexistent/test.sock"));

        let mut delays = Vec::new();
        for _ in 0..10 {
            watch.back_off();
            delays.push(watch.reconnect_delay.unwrap());
        }

        assert_eq!(delays[0], RECONNECT_DELAY_INITIAL);
        assert_eq!(delays[1], RECONNECT_DELAY_INITIAL * 2);
        assert_eq!(*delays.last().unwrap(), RECONNECT_DELAY_MAX);
    }
}
