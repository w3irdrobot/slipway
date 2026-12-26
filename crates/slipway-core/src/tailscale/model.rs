//! Slipway's view of the tailnet, distilled from the raw LocalAPI payloads in
//! [`super::wire`].

use std::fmt;
use std::net::IpAddr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::wire;

/// The DNS suffix Tailscale gives Mullvad exit nodes, without the trailing
/// dot that `DNSName` carries.
const MULLVAD_DNS_SUFFIX: &str = ".mullvad.ts.net";

/// Go's zero `time.Time` (`0001-01-01T00:00:00Z`) means "never seen". Any
/// timestamp before the Unix epoch is treated the same way.
const NEVER_SEEN_BEFORE: Timestamp = Timestamp::UNIX_EPOCH;

/// A node's stable ID, e.g. `nXXXXXXCNTRL`. Unlike hostnames, this survives
/// renames, so it is what exit-node selection and groups store.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `tailscaled`'s backend state (`ipn.State`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendState {
    NoState,
    InUseOtherUser,
    NeedsLogin,
    NeedsMachineAuth,
    Stopped,
    Starting,
    Running,
    /// A state this build of Slipway does not know about.
    Unknown,
}

impl BackendState {
    /// Parses the string form `/localapi/v0/status` reports.
    pub fn from_name(name: &str) -> Self {
        match name {
            "NoState" => Self::NoState,
            "InUseOtherUser" => Self::InUseOtherUser,
            "NeedsLogin" => Self::NeedsLogin,
            "NeedsMachineAuth" => Self::NeedsMachineAuth,
            "Stopped" => Self::Stopped,
            "Starting" => Self::Starting,
            "Running" => Self::Running,
            _ => Self::Unknown,
        }
    }

    /// Parses the integer form the IPN bus reports (Go's `ipn.State` iota).
    pub fn from_code(code: i64) -> Self {
        match code {
            0 => Self::NoState,
            1 => Self::InUseOtherUser,
            2 => Self::NeedsLogin,
            3 => Self::NeedsMachineAuth,
            4 => Self::Stopped,
            5 => Self::Starting,
            6 => Self::Running,
            _ => Self::Unknown,
        }
    }
}

/// Who operates an exit node, which decides how Slipway groups it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitNodeKind {
    /// A node on the user's own tailnet.
    Owned,
    /// A Mullvad VPN server offered through Tailscale's Mullvad add-on.
    Mullvad,
}

/// Where an exit node is, as Tailscale reports it for Mullvad servers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GeoLocation {
    pub country: String,
    pub country_code: String,
    pub city: String,
    pub city_code: String,
    /// Tailscale's preference among servers in the same city; higher is
    /// better.
    pub priority: i32,
}

/// One device on the tailnet.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerInfo {
    pub id: NodeId,
    pub hostname: String,
    /// The MagicDNS name without its trailing dot.
    pub dns_name: String,
    pub os: String,
    pub tailscale_ips: Vec<IpAddr>,
    pub tags: Vec<String>,
    pub online: bool,
    /// `None` when `tailscaled` has never seen the peer, or does not say.
    pub last_seen: Option<Timestamp>,
    pub is_exit_node_option: bool,
    pub is_active_exit_node: bool,
    pub is_subnet_router: bool,
    /// A sharee peer (`ipnstate.PeerStatus.ShareeNode`) that `tailscale status`
    /// hides by default.
    pub is_sharee_node: bool,
    pub exit_node_kind: ExitNodeKind,
    pub location: Option<GeoLocation>,
}

/// The exit node `tailscaled` is routing through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveExitNode {
    pub id: NodeId,
    pub online: bool,
}

/// Everything `/localapi/v0/status` says that Slipway shows.
#[derive(Clone, Debug, PartialEq)]
pub struct TailnetSnapshot {
    pub backend_state: BackendState,
    /// The login URL while `backend_state` is `NeedsLogin`. It comes from the
    /// daemon, so validate it before opening it.
    pub auth_url: Option<String>,
    pub tailnet_name: Option<String>,
    /// This device. `None` before the first login.
    pub self_node: Option<PeerInfo>,
    /// Every other device, sorted by DNS name, then hostname, then ID, for a
    /// stable display order.
    pub peers: Vec<PeerInfo>,
    pub exit_node: Option<ActiveExitNode>,
    /// Health warnings, already worded for people.
    pub health: Vec<String>,
}

/// The preferences Slipway reads and changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefsSnapshot {
    pub want_running: bool,
    pub exit_node_id: Option<NodeId>,
    pub allow_lan_access: bool,
    /// The non-root user allowed to change Tailscale settings, if any.
    pub operator_user: Option<String>,
}

/// The exit node `tailscaled` recommends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitNodeSuggestion {
    pub id: NodeId,
    pub name: String,
    pub location: Option<GeoLocation>,
}

/// One update from the IPN bus. Each field is set only when that part of the
/// daemon's state changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IpnEvent {
    pub state: Option<BackendState>,
    pub prefs: Option<PrefsSnapshot>,
    /// A login URL to open, sent after an interactive login starts.
    pub browse_to_url: Option<String>,
    pub login_finished: bool,
    /// Peers, routes, or this node changed; re-read the status to see how.
    pub peers_changed: bool,
    pub error_message: Option<String>,
}

impl From<wire::Status> for TailnetSnapshot {
    fn from(status: wire::Status) -> Self {
        let mut peers: Vec<PeerInfo> = status.peer.into_values().map(PeerInfo::from).collect();
        peers.sort_by(|a, b| {
            let a_key = (&a.dns_name, &a.hostname, &a.id);
            let b_key = (&b.dns_name, &b.hostname, &b.id);
            a_key.cmp(&b_key)
        });

        let exit_node = status.exit_node_status.map(|exit| ActiveExitNode {
            id: NodeId::new(exit.id),
            online: exit.online,
        });

        Self {
            backend_state: BackendState::from_name(&status.backend_state),
            auth_url: non_empty(status.auth_url),
            tailnet_name: status.current_tailnet.map(|tailnet| tailnet.name),
            self_node: status.self_status.map(PeerInfo::from),
            peers,
            exit_node,
            health: status.health,
        }
    }
}

impl From<wire::PeerStatus> for PeerInfo {
    fn from(peer: wire::PeerStatus) -> Self {
        let dns_name = peer.dns_name.trim_end_matches('.').to_owned();
        let exit_node_kind = classify_exit_node(&dns_name);
        let is_subnet_router = peer
            .primary_routes
            .iter()
            .any(|route| !is_default_route(route));
        let last_seen = peer.last_seen.filter(|seen| *seen > NEVER_SEEN_BEFORE);

        Self {
            id: NodeId::new(peer.id),
            hostname: peer.host_name,
            dns_name,
            os: peer.os,
            tailscale_ips: peer.tailscale_ips,
            tags: peer.tags,
            online: peer.online,
            last_seen,
            is_exit_node_option: peer.exit_node_option,
            is_active_exit_node: peer.exit_node,
            is_subnet_router,
            is_sharee_node: peer.sharee_node,
            exit_node_kind,
            location: peer.location.map(GeoLocation::from),
        }
    }
}

impl From<wire::Location> for GeoLocation {
    fn from(location: wire::Location) -> Self {
        Self {
            country: location.country,
            country_code: location.country_code,
            city: location.city,
            city_code: location.city_code,
            priority: location.priority,
        }
    }
}

impl From<wire::Prefs> for PrefsSnapshot {
    fn from(prefs: wire::Prefs) -> Self {
        Self {
            want_running: prefs.want_running,
            exit_node_id: non_empty(prefs.exit_node_id).map(NodeId::new),
            allow_lan_access: prefs.exit_node_allow_lan_access,
            operator_user: non_empty(prefs.operator_user),
        }
    }
}

impl From<wire::ExitNodeSuggestion> for ExitNodeSuggestion {
    fn from(suggestion: wire::ExitNodeSuggestion) -> Self {
        Self {
            id: NodeId::new(suggestion.id),
            name: suggestion.name,
            location: suggestion.location.map(GeoLocation::from),
        }
    }
}

impl From<wire::Notify> for IpnEvent {
    fn from(notify: wire::Notify) -> Self {
        let peers_changed = notify.signals_peer_change();
        Self {
            state: notify.state.map(BackendState::from_code),
            prefs: notify.prefs.map(PrefsSnapshot::from),
            browse_to_url: notify.browse_to_url.and_then(non_empty),
            login_finished: notify.login_finished.is_some(),
            peers_changed,
            error_message: notify.err_message.and_then(non_empty),
        }
    }
}

/// Matches `tailscale status`, which identifies Mullvad servers by their
/// `.mullvad.ts.net` DNS suffix rather than tags.
fn classify_exit_node(dns_name: &str) -> ExitNodeKind {
    let normalized = dns_name.trim_end_matches('.');
    if normalized.ends_with(MULLVAD_DNS_SUFFIX) {
        ExitNodeKind::Mullvad
    } else {
        ExitNodeKind::Owned
    }
}

/// Exit nodes route `0.0.0.0/0` and `::/0`; those don't make a subnet router.
fn is_default_route(route: &str) -> bool {
    route == "0.0.0.0/0" || route == "::/0"
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn peer(value: serde_json::Value) -> PeerInfo {
        let status: wire::PeerStatus = serde_json::from_value(value).unwrap();
        PeerInfo::from(status)
    }

    mod exit_node_kind {
        use super::*;

        #[test]
        fn mullvad_server_is_mullvad_with_location_preserved() {
            let server = peer(json!({
                "ID": "nMullvadCNTRL",
                "HostName": "ch-zrh-wg-001",
                "DNSName": "ch-zrh-wg-001.mullvad.ts.net.",
                "Online": true,
                "ExitNodeOption": true,
                "Location": {
                    "Country": "Switzerland",
                    "CountryCode": "CH",
                    "City": "Zurich",
                    "CityCode": "ZRH",
                    "Priority": 100,
                },
            }));

            assert_eq!(server.exit_node_kind, ExitNodeKind::Mullvad);
            assert_eq!(
                server.location,
                Some(GeoLocation {
                    country: "Switzerland".into(),
                    country_code: "CH".into(),
                    city: "Zurich".into(),
                    city_code: "ZRH".into(),
                    priority: 100,
                }),
            );
        }

        #[test]
        fn mullvad_dns_name_without_trailing_dot_is_mullvad() {
            let server = peer(json!({
                "ID": "nMullvadCNTRL",
                "DNSName": "ch-zrh-wg-001.mullvad.ts.net",
                "ExitNodeOption": true,
            }));

            assert_eq!(server.exit_node_kind, ExitNodeKind::Mullvad);
            assert_eq!(
                classify_exit_node("ch-zrh-wg-001.mullvad.ts.net."),
                ExitNodeKind::Mullvad
            );
        }

        #[test]
        fn own_device_with_mullvad_tag_stays_owned() {
            let lab = peer(json!({
                "ID": "nLabCNTRL",
                "DNSName": "lab.example.ts.net.",
                "Tags": ["tag:mullvad-lab"],
                "ExitNodeOption": true,
            }));

            assert_eq!(lab.exit_node_kind, ExitNodeKind::Owned);
        }

        #[test]
        fn self_hosted_exit_node_is_owned() {
            let homelab = peer(json!({
                "ID": "nHomelabCNTRL",
                "DNSName": "homelab.example.ts.net.",
                "Tags": ["tag:exit"],
                "ExitNodeOption": true,
            }));

            assert_eq!(homelab.exit_node_kind, ExitNodeKind::Owned);
            assert_eq!(homelab.location, None);
        }

        #[test]
        fn lookalike_hostname_outside_the_mullvad_domain_is_owned() {
            let impostor = peer(json!({
                "ID": "nImpostorCNTRL",
                "DNSName": "mullvad.ts.net.example.ts.net.",
            }));

            assert_eq!(impostor.exit_node_kind, ExitNodeKind::Owned);
        }
    }

    mod peer_info {
        use super::*;

        #[test]
        fn dns_name_loses_its_trailing_dot() {
            let laptop = peer(json!({ "ID": "n1", "DNSName": "laptop.example.ts.net." }));

            assert_eq!(laptop.dns_name, "laptop.example.ts.net");
        }

        #[test]
        fn go_zero_time_means_never_seen() {
            let fresh = peer(json!({ "ID": "n1", "LastSeen": "0001-01-01T00:00:00Z" }));

            assert_eq!(fresh.last_seen, None);
        }

        #[test]
        fn real_last_seen_is_kept() {
            let laptop = peer(json!({ "ID": "n1", "LastSeen": "2026-12-20T08:30:00Z" }));

            let expected: Timestamp = "2026-12-20T08:30:00Z".parse().unwrap();
            assert_eq!(laptop.last_seen, Some(expected));
        }

        #[test]
        fn advertised_subnet_makes_a_subnet_router() {
            let router = peer(json!({ "ID": "n1", "PrimaryRoutes": ["192.168.1.0/24"] }));

            assert!(router.is_subnet_router);
        }

        #[test]
        fn default_routes_alone_do_not_make_a_subnet_router() {
            let exit = peer(json!({ "ID": "n1", "PrimaryRoutes": ["0.0.0.0/0", "::/0"] }));

            assert!(!exit.is_subnet_router);
        }

        #[test]
        fn exit_node_flags_carry_over() {
            let exit = peer(json!({ "ID": "n1", "ExitNode": true, "ExitNodeOption": true }));

            assert!(exit.is_exit_node_option);
            assert!(exit.is_active_exit_node);
        }

        #[test]
        fn sharee_node_flag_carries_over() {
            let sharee = peer(json!({ "ID": "n1", "ShareeNode": true }));
            let own = peer(json!({ "ID": "n2" }));

            assert!(sharee.is_sharee_node);
            assert!(!own.is_sharee_node);
        }
    }

    mod snapshot {
        use super::*;

        #[test]
        fn peers_are_sorted_and_exit_node_is_reported() {
            let status: wire::Status = serde_json::from_value(json!({
                "BackendState": "Running",
                "AuthURL": "",
                "CurrentTailnet": { "Name": "example.com" },
                "Self": { "ID": "nSelf", "DNSName": "desk.example.ts.net." },
                "Peer": {
                    "nodekey:b": { "ID": "nB", "DNSName": "zulu.example.ts.net." },
                    "nodekey:a": { "ID": "nA", "DNSName": "alpha.example.ts.net." },
                },
                "ExitNodeStatus": { "ID": "nB", "Online": true, "TailscaleIPs": [] },
            }))
            .unwrap();

            let snapshot = TailnetSnapshot::from(status);

            let names: Vec<&str> = snapshot.peers.iter().map(|p| p.dns_name.as_str()).collect();
            assert_eq!(names, ["alpha.example.ts.net", "zulu.example.ts.net"]);
            assert_eq!(snapshot.backend_state, BackendState::Running);
            assert_eq!(snapshot.auth_url, None);
            assert_eq!(snapshot.tailnet_name.as_deref(), Some("example.com"));
            assert_eq!(
                snapshot.exit_node,
                Some(ActiveExitNode {
                    id: NodeId::new("nB"),
                    online: true
                }),
            );
        }

        #[test]
        fn needs_login_keeps_the_auth_url() {
            let status: wire::Status = serde_json::from_value(json!({
                "BackendState": "NeedsLogin",
                "AuthURL": "https://login.tailscale.com/a/abc123",
                "Peer": null,
            }))
            .unwrap();

            let snapshot = TailnetSnapshot::from(status);

            assert_eq!(snapshot.backend_state, BackendState::NeedsLogin);
            assert_eq!(
                snapshot.auth_url.as_deref(),
                Some("https://login.tailscale.com/a/abc123")
            );
            assert!(snapshot.peers.is_empty());
        }

        #[test]
        fn peers_with_the_same_dns_name_sort_by_hostname_then_id() {
            let status: wire::Status = serde_json::from_value(json!({
                "BackendState": "Running",
                "Peer": {
                    "nodekey:3": { "ID": "nB", "HostName": "beta", "DNSName": "" },
                    "nodekey:1": { "ID": "nZ", "HostName": "alpha", "DNSName": "" },
                    "nodekey:2": { "ID": "nA", "HostName": "beta", "DNSName": "" },
                },
            }))
            .unwrap();

            let snapshot = TailnetSnapshot::from(status);

            let ids: Vec<&str> = snapshot.peers.iter().map(|p| p.id.as_str()).collect();
            assert_eq!(ids, ["nZ", "nA", "nB"]);
        }

        #[test]
        fn sharee_nodes_are_kept_in_snapshot() {
            let status: wire::Status = serde_json::from_value(json!({
                "BackendState": "Running",
                "Peer": {
                    "nodekey:own": { "ID": "nOwn", "DNSName": "desk.example.ts.net." },
                    "nodekey:sharee": {
                        "ID": "nSharee",
                        "DNSName": "guest.other.ts.net.",
                        "ShareeNode": true,
                    },
                },
            }))
            .unwrap();

            let snapshot = TailnetSnapshot::from(status);

            let sharee = snapshot
                .peers
                .iter()
                .find(|peer| peer.id == NodeId::new("nSharee"))
                .expect("sharee node should remain in the snapshot");
            assert!(sharee.is_sharee_node);
            assert_eq!(snapshot.peers.len(), 2);
        }

        #[test]
        fn unknown_backend_state_does_not_fail_parsing() {
            assert_eq!(
                BackendState::from_name("SomethingNew"),
                BackendState::Unknown
            );
            assert_eq!(BackendState::from_code(42), BackendState::Unknown);
        }
    }

    mod prefs {
        use super::*;

        #[test]
        fn empty_strings_become_none() {
            let prefs: wire::Prefs = serde_json::from_value(json!({
                "WantRunning": true,
                "ExitNodeID": "",
                "OperatorUser": "",
            }))
            .unwrap();

            let snapshot = PrefsSnapshot::from(prefs);

            assert_eq!(snapshot.exit_node_id, None);
            assert_eq!(snapshot.operator_user, None);
        }
    }

    mod ipn_event {
        use super::*;

        #[test]
        fn state_and_netmap_changes_are_reported() {
            let notify: wire::Notify = serde_json::from_value(json!({
                "State": 2,
                "NetMap": { "Peers": [] },
                "BrowseToURL": "https://login.tailscale.com/a/xyz",
            }))
            .unwrap();

            let event = IpnEvent::from(notify);

            assert_eq!(event.state, Some(BackendState::NeedsLogin));
            assert!(event.peers_changed);
            assert_eq!(
                event.browse_to_url.as_deref(),
                Some("https://login.tailscale.com/a/xyz")
            );
            assert!(!event.login_finished);
        }
    }
}
