//! End-to-end tests for `UnixLocalApiClient` against a mock LocalAPI served
//! on a temporary Unix socket.
//!
//! These tests never open the host's real `tailscaled` socket: every client
//! here is built from a socket path inside a fresh temp directory.

use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt as _;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use slipway_core::tailscale::{
    BackendState, ExitNodeKind, NodeId, TailscaleClient, TailscaleError, UnixLocalApiClient,
};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

/// Long enough for the watcher's first few reconnect delays, short enough
/// that a hang fails quickly.
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

/// A request as the mock server saw it.
#[derive(Clone, Debug)]
struct RecordedRequest {
    method: Method,
    path: String,
    host: Option<String>,
    content_type: Option<String>,
    body: String,
}

impl RecordedRequest {
    fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).expect("request body is JSON")
    }
}

/// How the mock answers one request.
enum Reply {
    Json(Value),
    Status(StatusCode, &'static str),
    /// Starts an IPN bus stream that begins with these raw chunks; the test
    /// controls the rest through [`MockLocalApi::next_watch_feed`].
    Watch(Vec<Bytes>),
}

type Routes = Arc<dyn Fn(&RecordedRequest) -> Reply + Send + Sync>;
type ResponseBody = BoxBody<Bytes, Infallible>;
type WatchFeed = mpsc::UnboundedSender<Bytes>;

struct MockLocalApi {
    _dir: TempDir,
    socket: PathBuf,
    routes: Routes,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    watch_feed_tx: mpsc::UnboundedSender<WatchFeed>,
    watch_feed_rx: mpsc::UnboundedReceiver<WatchFeed>,
    server: Option<JoinHandle<()>>,
}

impl MockLocalApi {
    fn start(routes: impl Fn(&RecordedRequest) -> Reply + Send + Sync + 'static) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("tailscaled.sock");
        let (watch_feed_tx, watch_feed_rx) = mpsc::unbounded_channel();
        let mut mock = Self {
            _dir: dir,
            socket,
            routes: Arc::new(routes),
            requests: Arc::default(),
            watch_feed_tx,
            watch_feed_rx,
            server: None,
        };
        mock.serve();
        mock
    }

    fn client(&self) -> UnixLocalApiClient {
        UnixLocalApiClient::new(&self.socket)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn only_request(&self) -> RecordedRequest {
        let requests = self.requests();
        assert_eq!(
            requests.len(),
            1,
            "expected exactly one request: {requests:?}"
        );
        requests[0].clone()
    }

    /// The feed of the most recent IPN bus subscription.
    async fn next_watch_feed(&mut self) -> WatchFeed {
        within(self.watch_feed_rx.recv())
            .await
            .expect("mock server is alive")
    }

    /// Simulates `tailscaled` exiting: open connections drop and the socket
    /// file disappears.
    fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        std::fs::remove_file(&self.socket).expect("remove mock socket");
    }

    fn restart(&mut self) {
        self.serve();
    }

    fn serve(&mut self) {
        let listener = UnixListener::bind(&self.socket).expect("bind mock socket");
        let routes = self.routes.clone();
        let requests = self.requests.clone();
        let watch_feeds = self.watch_feed_tx.clone();

        self.server = Some(tokio::spawn(async move {
            // Owning the connections here means aborting the server also
            // drops every open connection, like a daemon exiting.
            let mut connections = JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                let routes = routes.clone();
                let requests = requests.clone();
                let watch_feeds = watch_feeds.clone();
                let service = service_fn(move |request| {
                    respond(
                        request,
                        routes.clone(),
                        requests.clone(),
                        watch_feeds.clone(),
                    )
                });
                connections.spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        }));
    }
}

impl Drop for MockLocalApi {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

async fn respond(
    request: Request<Incoming>,
    routes: Routes,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    watch_feeds: mpsc::UnboundedSender<WatchFeed>,
) -> Result<Response<ResponseBody>, Infallible> {
    let method = request.method().clone();
    let path = request.uri().to_string();
    let header = |name| {
        request
            .headers()
            .get(name)
            .map(|value: &hyper::header::HeaderValue| value.to_str().unwrap().to_owned())
    };
    let host = header(hyper::header::HOST);
    let content_type = header(hyper::header::CONTENT_TYPE);
    let body = request.into_body().collect().await.unwrap().to_bytes();
    let recorded = RecordedRequest {
        method,
        path,
        host,
        content_type,
        body: String::from_utf8(body.to_vec()).unwrap(),
    };
    requests.lock().unwrap().push(recorded.clone());

    let response = match routes(&recorded) {
        Reply::Json(value) => Response::new(full_body(value.to_string())),
        Reply::Status(status, text) => {
            let mut response = Response::new(full_body(text.to_owned()));
            *response.status_mut() = status;
            response
        }
        Reply::Watch(initial_chunks) => {
            let (feed, lines) = mpsc::unbounded_channel();
            for chunk in initial_chunks {
                feed.send(chunk).unwrap();
            }
            watch_feeds.send(feed).unwrap();
            Response::new(streaming_body(lines))
        }
    };
    Ok(response)
}

fn full_body(text: String) -> ResponseBody {
    Full::new(Bytes::from(text)).boxed()
}

/// Streams chunks until the feed's sender is dropped.
fn streaming_body(chunks: mpsc::UnboundedReceiver<Bytes>) -> ResponseBody {
    let frames = futures_util::stream::unfold(chunks, |mut chunks| async move {
        let chunk = chunks.recv().await?;
        Some((Ok(Frame::data(chunk)), chunks))
    });
    BodyExt::boxed(StreamBody::new(frames))
}

fn notify_line(notify: Value) -> Bytes {
    Bytes::from(format!("{notify}\n"))
}

async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(TEST_TIMEOUT, future)
        .await
        .expect("timed out")
}

fn running_status() -> Value {
    json!({
        "Version": "1.80.0",
        "BackendState": "Running",
        "AuthURL": "",
        "CurrentTailnet": { "Name": "example.com", "MagicDNSSuffix": "example.ts.net" },
        "Self": {
            "ID": "nSelfCNTRL",
            "HostName": "desk",
            "DNSName": "desk.example.ts.net.",
            "OS": "linux",
            "TailscaleIPs": ["100.64.0.1"],
            "Online": true,
        },
        "Peer": {
            "nodekey:homelab": {
                "ID": "nHomelabCNTRL",
                "HostName": "homelab",
                "DNSName": "homelab.example.ts.net.",
                "OS": "linux",
                "TailscaleIPs": ["100.64.0.2"],
                "Tags": ["tag:server"],
                "PrimaryRoutes": ["192.168.1.0/24"],
                "Online": true,
                "ExitNodeOption": true,
            },
            "nodekey:zurich": {
                "ID": "nZurichCNTRL",
                "HostName": "ch-zrh-wg-001",
                "DNSName": "ch-zrh-wg-001.mullvad.ts.net.",
                "OS": "linux",
                "TailscaleIPs": ["100.100.0.5"],
                "Online": true,
                "ExitNode": true,
                "ExitNodeOption": true,
                "Location": {
                    "Country": "Switzerland",
                    "CountryCode": "CH",
                    "City": "Zurich",
                    "CityCode": "ZRH",
                    "Priority": 100,
                },
            },
        },
        "ExitNodeStatus": { "ID": "nZurichCNTRL", "Online": true, "TailscaleIPs": ["100.100.0.5/32"] },
        "Health": ["Some peers are advertising routes but --accept-routes is false"],
    })
}

fn prefs_json(want_running: bool, exit_node_id: &str) -> Value {
    json!({
        "ControlURL": "https://controlplane.tailscale.com",
        "WantRunning": want_running,
        "ExitNodeID": exit_node_id,
        "ExitNodeAllowLANAccess": false,
    })
}

mod reading_state {
    use super::*;

    #[tokio::test]
    async fn status_maps_peers_exit_nodes_and_tailnet() {
        let mock = MockLocalApi::start(|_| Reply::Json(running_status()));

        let snapshot = within(mock.client().status()).await.unwrap();

        assert_eq!(snapshot.backend_state, BackendState::Running);
        assert_eq!(snapshot.tailnet_name.as_deref(), Some("example.com"));
        assert_eq!(snapshot.self_node.unwrap().hostname, "desk");
        assert_eq!(snapshot.exit_node.unwrap().id, NodeId::new("nZurichCNTRL"));
        assert_eq!(snapshot.health.len(), 1);

        let [zurich, homelab] = snapshot.peers.as_slice() else {
            panic!("expected two peers: {:?}", snapshot.peers);
        };
        assert_eq!(homelab.exit_node_kind, ExitNodeKind::Owned);
        assert!(homelab.is_subnet_router);
        assert_eq!(zurich.exit_node_kind, ExitNodeKind::Mullvad);
        assert!(zurich.is_active_exit_node);
        assert_eq!(zurich.location.as_ref().unwrap().city, "Zurich");
    }

    #[tokio::test]
    async fn requests_use_the_localapi_host_header() {
        let mock = MockLocalApi::start(|_| Reply::Json(running_status()));

        within(mock.client().status()).await.unwrap();

        let request = mock.only_request();
        assert_eq!(request.method, Method::GET);
        assert_eq!(request.path, "/localapi/v0/status");
        assert_eq!(request.host.as_deref(), Some("local-tailscaled.sock"));
    }

    #[tokio::test]
    async fn bodiless_requests_send_no_content_type() {
        let mock = MockLocalApi::start(|_| Reply::Json(running_status()));

        within(mock.client().status()).await.unwrap();

        assert_eq!(mock.only_request().content_type, None);
    }

    #[tokio::test]
    async fn logged_out_status_with_null_collections_parses() {
        let mock = MockLocalApi::start(|_| {
            Reply::Json(json!({
                "BackendState": "NeedsLogin",
                "AuthURL": "https://login.tailscale.com/a/abc123",
                "Self": null,
                "Peer": null,
                "ExitNodeStatus": null,
                "CurrentTailnet": null,
                "Health": null,
            }))
        });

        let snapshot = within(mock.client().status()).await.unwrap();

        assert_eq!(snapshot.backend_state, BackendState::NeedsLogin);
        assert_eq!(
            snapshot.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/abc123")
        );
        assert!(snapshot.peers.is_empty());
        assert!(snapshot.exit_node.is_none());
    }

    #[tokio::test]
    async fn prefs_without_operator_user_parse() {
        let mock = MockLocalApi::start(|_| Reply::Json(prefs_json(true, "nZurichCNTRL")));

        let prefs = within(mock.client().prefs()).await.unwrap();

        assert!(prefs.want_running);
        assert_eq!(prefs.exit_node_id, Some(NodeId::new("nZurichCNTRL")));
        assert_eq!(prefs.operator_user, None);
        assert_eq!(mock.only_request().path, "/localapi/v0/prefs");
    }

    #[tokio::test]
    async fn suggested_exit_node_is_returned() {
        let mock = MockLocalApi::start(|_| {
            Reply::Json(json!({
                "ID": "nZurichCNTRL",
                "Name": "ch-zrh-wg-001.mullvad.ts.net",
                "Location": { "CountryCode": "CH", "City": "Zurich" },
            }))
        });

        let suggestion = within(mock.client().suggest_exit_node()).await.unwrap();

        assert_eq!(suggestion.id, NodeId::new("nZurichCNTRL"));
        assert_eq!(suggestion.location.unwrap().country_code, "CH");
        let request = mock.only_request();
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.path, "/localapi/v0/suggest-exit-node");
    }
}

mod changing_prefs {
    use super::*;

    /// Answers every PATCH with prefs, as `tailscaled` does.
    fn prefs_server() -> MockLocalApi {
        MockLocalApi::start(|_| Reply::Json(prefs_json(true, "")))
    }

    fn assert_patched_with(mock: &MockLocalApi, expected: Value) {
        let request = mock.only_request();
        assert_eq!(request.method, Method::PATCH);
        assert_eq!(request.path, "/localapi/v0/prefs");
        assert_eq!(request.content_type.as_deref(), Some("application/json"));
        assert_eq!(request.json_body(), expected);
    }

    #[tokio::test]
    async fn connect_sets_want_running() {
        let mock = prefs_server();

        within(mock.client().connect()).await.unwrap();

        assert_patched_with(
            &mock,
            json!({ "WantRunning": true, "WantRunningSet": true }),
        );
    }

    #[tokio::test]
    async fn disconnect_clears_want_running() {
        let mock = prefs_server();

        within(mock.client().disconnect()).await.unwrap();

        assert_patched_with(
            &mock,
            json!({ "WantRunning": false, "WantRunningSet": true }),
        );
    }

    #[tokio::test]
    async fn set_exit_node_selects_by_id() {
        let mock = prefs_server();

        within(mock.client().set_exit_node(&NodeId::new("nZurichCNTRL")))
            .await
            .unwrap();

        assert_patched_with(
            &mock,
            json!({
                "ExitNodeID": "nZurichCNTRL",
                "ExitNodeIDSet": true,
                "ExitNodeIP": "",
                "ExitNodeIPSet": true,
            }),
        );
    }

    #[tokio::test]
    async fn clear_exit_node_empties_both_selectors() {
        let mock = prefs_server();

        within(mock.client().clear_exit_node()).await.unwrap();

        assert_patched_with(
            &mock,
            json!({
                "ExitNodeID": "",
                "ExitNodeIDSet": true,
                "ExitNodeIP": "",
                "ExitNodeIPSet": true,
            }),
        );
    }

    #[tokio::test]
    async fn allow_lan_access_is_toggled() {
        let mock = prefs_server();

        within(mock.client().set_allow_lan_access(true))
            .await
            .unwrap();

        assert_patched_with(
            &mock,
            json!({ "ExitNodeAllowLANAccess": true, "ExitNodeAllowLANAccessSet": true }),
        );
    }

    #[tokio::test]
    async fn patch_returns_the_updated_prefs() {
        let mock = MockLocalApi::start(|_| Reply::Json(prefs_json(false, "")));

        let prefs = within(mock.client().disconnect()).await.unwrap();

        assert!(!prefs.want_running);
    }

    #[tokio::test]
    async fn login_interactive_posts_and_accepts_no_content() {
        let mock = MockLocalApi::start(|_| Reply::Status(StatusCode::NO_CONTENT, ""));

        within(mock.client().login_interactive()).await.unwrap();

        let request = mock.only_request();
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.path, "/localapi/v0/login-interactive");
    }
}

mod failures {
    use super::*;

    #[tokio::test]
    async fn forbidden_patch_requires_operator() {
        let mock = MockLocalApi::start(|_| Reply::Status(StatusCode::FORBIDDEN, "forbidden"));

        let error = within(mock.client().connect()).await.unwrap_err();

        assert!(
            matches!(error, TailscaleError::OperatorRequired { .. }),
            "{error:?}"
        );
        let command = error.operator_command().unwrap();
        assert!(command.starts_with("sudo tailscale set --operator="));
    }

    #[tokio::test]
    async fn access_denied_body_requires_operator_whatever_the_status() {
        let mock = MockLocalApi::start(|_| {
            Reply::Status(StatusCode::INTERNAL_SERVER_ERROR, "Access denied: login")
        });

        let error = within(mock.client().login_interactive()).await.unwrap_err();

        assert!(
            matches!(error, TailscaleError::OperatorRequired { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn other_refusals_report_status_and_reason() {
        let mock = MockLocalApi::start(|_| {
            Reply::Status(StatusCode::INTERNAL_SERVER_ERROR, "no exit node suggestion")
        });

        let error = within(mock.client().suggest_exit_node()).await.unwrap_err();

        let TailscaleError::HttpStatus { status, body, .. } = error else {
            panic!("expected HttpStatus, got {error:?}");
        };
        assert_eq!(status, 500);
        assert_eq!(body, "no exit node suggestion");
    }

    #[tokio::test]
    async fn malformed_json_is_reported_not_panicked_on() {
        let mock = MockLocalApi::start(|_| Reply::Json(json!({ "BackendState": 42 })));

        let error = within(mock.client().status()).await.unwrap_err();

        assert!(
            matches!(error, TailscaleError::MalformedResponse { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn missing_socket_means_daemon_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = UnixLocalApiClient::new(dir.path().join("tailscaled.sock"));

        let error = within(client.status()).await.unwrap_err();

        assert!(
            matches!(error, TailscaleError::DaemonUnavailable { .. }),
            "{error:?}"
        );
    }
}

mod watching_the_ipn_bus {
    use super::*;

    /// `ipn.ObsoleteNotifyRateLimit`, which current `tailscaled` refuses.
    const OBSOLETE_RATE_LIMIT_BIT: u32 = 1 << 8;
    const PEER_CHANGES_BIT: u32 = 1 << 12;

    /// Rejects the obsolete rate-limit bit the way current `tailscaled`
    /// does, then streams `initial_chunks`.
    fn watch_server(initial_chunks: Vec<Bytes>) -> MockLocalApi {
        MockLocalApi::start(move |request| {
            let asks_for_rate_limit = watch_mask(&request.path) & OBSOLETE_RATE_LIMIT_BIT != 0;
            if asks_for_rate_limit {
                return Reply::Status(
                    StatusCode::BAD_REQUEST,
                    "the NotifyRateLimit IPN bus subscription bit is no longer supported",
                );
            }
            Reply::Watch(initial_chunks.clone())
        })
    }

    fn watch_mask(path: &str) -> u32 {
        let (_, query) = path.split_once("?mask=").expect("watch request has a mask");
        query.parse().expect("mask is a number")
    }

    fn running_notify() -> Bytes {
        notify_line(json!({ "State": 6 }))
    }

    #[tokio::test]
    async fn subscribes_with_a_mask_current_tailscaled_accepts() {
        let mock = watch_server(vec![running_notify()]);
        let mut events = mock.client().watch_ipn_bus();

        let first = within(events.next()).await.unwrap();

        assert!(first.is_ok(), "{first:?}");
        let request = mock.only_request();
        assert_eq!(request.method, Method::GET);
        assert!(request.path.starts_with("/localapi/v0/watch-ipn-bus?"));
        assert_ne!(watch_mask(&request.path) & PEER_CHANGES_BIT, 0);
    }

    #[tokio::test]
    async fn streams_typed_events() {
        let mock = watch_server(vec![
            notify_line(json!({ "State": 6, "Prefs": prefs_json(true, "nZurichCNTRL") })),
            notify_line(json!({ "NetMap": { "Peers": [] } })),
            notify_line(json!({ "PeersChanged": [{ "NodeID": 7, "Online": false }] })),
            notify_line(json!({ "BrowseToURL": "https://login.tailscale.com/a/xyz" })),
        ]);
        let mut events = mock.client().watch_ipn_bus();

        let initial = within(events.next()).await.unwrap().unwrap();
        assert_eq!(initial.state, Some(BackendState::Running));
        let prefs = initial.prefs.unwrap();
        assert_eq!(prefs.exit_node_id, Some(NodeId::new("nZurichCNTRL")));

        let netmap = within(events.next()).await.unwrap().unwrap();
        assert!(netmap.peers_changed);

        let peer_delta = within(events.next()).await.unwrap().unwrap();
        assert!(peer_delta.peers_changed);

        let login = within(events.next()).await.unwrap().unwrap();
        assert_eq!(
            login.browse_to_url.as_deref(),
            Some("https://login.tailscale.com/a/xyz")
        );
    }

    #[tokio::test]
    async fn notifications_split_across_chunks_are_reassembled() {
        let mock = watch_server(vec![
            Bytes::from_static(b"{\"Sta"),
            Bytes::from_static(b"te\": 4}\n"),
        ]);
        let mut events = mock.client().watch_ipn_bus();

        let event = within(events.next()).await.unwrap().unwrap();

        assert_eq!(event.state, Some(BackendState::Stopped));
    }

    #[tokio::test]
    async fn malformed_notification_is_reported_without_dropping_the_stream() {
        let mock = watch_server(vec![Bytes::from_static(b"not json\n"), running_notify()]);
        let mut events = mock.client().watch_ipn_bus();

        let malformed = within(events.next()).await.unwrap();
        assert!(
            matches!(malformed, Err(TailscaleError::MalformedResponse { .. })),
            "{malformed:?}"
        );

        let event = within(events.next()).await.unwrap().unwrap();
        assert_eq!(event.state, Some(BackendState::Running));
        assert_eq!(mock.requests().len(), 1, "the stream should not reconnect");
    }

    #[tokio::test]
    async fn reconnects_after_the_bus_closes() {
        let mut mock = watch_server(vec![running_notify()]);
        let mut events = mock.client().watch_ipn_bus();
        within(events.next()).await.unwrap().unwrap();

        let first_feed = mock.next_watch_feed().await;
        drop(first_feed);
        let closed = within(events.next()).await.unwrap();
        assert!(
            matches!(closed, Err(TailscaleError::DaemonUnavailable { .. })),
            "{closed:?}"
        );

        let resumed = within(events.next()).await.unwrap().unwrap();
        assert_eq!(resumed.state, Some(BackendState::Running));
        assert_eq!(mock.requests().len(), 2);
    }

    #[tokio::test]
    async fn backs_off_from_a_daemon_that_hangs_up_before_any_event() {
        let mock = MockLocalApi::start(|_| Reply::Status(StatusCode::OK, ""));
        let mut events = mock.client().watch_ipn_bus();
        let started = Instant::now();

        for _ in 0..3 {
            let attempt = within(events.next()).await.unwrap();
            assert!(attempt.is_err(), "{attempt:?}");
        }

        // No wait before the first attempt, then 250ms and 500ms. Resetting
        // the delay on every accepted connection would make it 250ms twice.
        let doubled_backoff = Duration::from_millis(750);
        assert!(
            started.elapsed() >= doubled_backoff,
            "reconnected too fast: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn recovers_after_a_daemon_restart() {
        let mut mock = watch_server(vec![running_notify()]);
        let mut events = mock.client().watch_ipn_bus();
        within(events.next()).await.unwrap().unwrap();

        mock.stop();
        let dropped = within(events.next()).await.unwrap();
        assert!(
            dropped.is_err(),
            "losing the daemon should surface: {dropped:?}"
        );

        let while_down = within(events.next()).await.unwrap();
        assert!(
            matches!(while_down, Err(TailscaleError::DaemonUnavailable { .. })),
            "{while_down:?}"
        );

        mock.restart();
        let resumed = within(events.next()).await.unwrap().unwrap();
        assert_eq!(resumed.state, Some(BackendState::Running));
    }
}
