//! Serde shapes for the subset of `tailscaled`'s LocalAPI that Slipway uses.
//!
//! Field names follow the Go structs (`ipnstate.Status`, `ipn.Prefs`,
//! `ipn.Notify`, ...). Go marshals `omitempty` fields by leaving them out and
//! nil maps and slices as `null`, so every optional field here is either an
//! `Option` or `#[serde(default)]`, and nullable collections go through
//! [`null_as_default`]. Unknown fields are ignored: `tailscaled` adds fields
//! between releases.

use std::collections::HashMap;
use std::net::IpAddr;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};

/// `GET /localapi/v0/status`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Status {
    pub backend_state: String,
    #[serde(rename = "AuthURL", default)]
    pub auth_url: String,
    pub current_tailnet: Option<TailnetStatus>,
    #[serde(rename = "Self")]
    pub self_status: Option<PeerStatus>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub peer: HashMap<String, PeerStatus>,
    pub exit_node_status: Option<ExitNodeStatus>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub health: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TailnetStatus {
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ExitNodeStatus {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(default)]
    pub online: bool,
}

/// One entry of `Status.Peer`, and `Status.Self`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PeerStatus {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(rename = "DNSName", default)]
    pub dns_name: String,
    #[serde(rename = "OS", default)]
    pub os: String,
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "null_as_default")]
    pub tailscale_ips: Vec<IpAddr>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub primary_routes: Vec<String>,
    #[serde(default)]
    pub online: bool,
    pub last_seen: Option<Timestamp>,
    #[serde(default)]
    pub exit_node: bool,
    #[serde(default)]
    pub exit_node_option: bool,
    #[serde(default)]
    pub sharee_node: bool,
    pub location: Option<Location>,
}

/// `tailcfg.Location`, which Mullvad exit nodes carry.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Location {
    pub country: String,
    pub country_code: String,
    pub city: String,
    pub city_code: String,
    pub priority: i32,
}

/// `GET /localapi/v0/prefs`, the `PATCH` response, and `Notify.Prefs`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Prefs {
    #[serde(default)]
    pub want_running: bool,
    #[serde(rename = "ExitNodeID", default)]
    pub exit_node_id: String,
    #[serde(rename = "ExitNodeAllowLANAccess", default)]
    pub exit_node_allow_lan_access: bool,
    #[serde(default)]
    pub operator_user: String,
}

/// The body of `PATCH /localapi/v0/prefs`.
///
/// `tailscaled` only applies a field whose matching `...Set` flag is true;
/// everything else in its prefs is left alone. Fields that are not being set
/// are left out of the JSON entirely.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct MaskedPrefs {
    #[serde(rename = "WantRunning", skip_serializing_if = "Option::is_none")]
    want_running: Option<bool>,
    #[serde(rename = "WantRunningSet", skip_serializing_if = "is_false")]
    want_running_set: bool,

    #[serde(rename = "ExitNodeID", skip_serializing_if = "Option::is_none")]
    exit_node_id: Option<String>,
    #[serde(rename = "ExitNodeIDSet", skip_serializing_if = "is_false")]
    exit_node_id_set: bool,

    #[serde(rename = "ExitNodeIP", skip_serializing_if = "Option::is_none")]
    exit_node_ip: Option<String>,
    #[serde(rename = "ExitNodeIPSet", skip_serializing_if = "is_false")]
    exit_node_ip_set: bool,

    #[serde(
        rename = "ExitNodeAllowLANAccess",
        skip_serializing_if = "Option::is_none"
    )]
    exit_node_allow_lan_access: Option<bool>,
    #[serde(rename = "ExitNodeAllowLANAccessSet", skip_serializing_if = "is_false")]
    exit_node_allow_lan_access_set: bool,
}

impl MaskedPrefs {
    pub fn want_running(want_running: bool) -> Self {
        Self {
            want_running: Some(want_running),
            want_running_set: true,
            ..Self::default()
        }
    }

    /// Selects the exit node by stable node ID; an empty ID clears it.
    ///
    /// An exit node can also be selected by IP. Clearing `ExitNodeIP` at the
    /// same time keeps a stale IP selection from overriding the ID, the same
    /// way `tailscale set --exit-node` does.
    pub fn exit_node_id(id: &str) -> Self {
        Self {
            exit_node_id: Some(id.to_owned()),
            exit_node_id_set: true,
            exit_node_ip: Some(String::new()),
            exit_node_ip_set: true,
            ..Self::default()
        }
    }

    pub fn exit_node_allow_lan_access(allow: bool) -> Self {
        Self {
            exit_node_allow_lan_access: Some(allow),
            exit_node_allow_lan_access_set: true,
            ..Self::default()
        }
    }
}

/// `POST /localapi/v0/suggest-exit-node`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ExitNodeSuggestion {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub location: Option<Location>,
}

/// One newline-delimited message from `GET /localapi/v0/watch-ipn-bus`.
///
/// The peer-change fields are deliberately left untyped: they can be large,
/// and Slipway only needs to know that something changed so it can re-read
/// `/status`. Older daemons send a whole `NetMap`; newer ones send
/// `PeersChanged`, `PeersRemoved`, `SelfChange`, or `InitialStatus` instead.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Notify {
    pub err_message: Option<String>,
    pub login_finished: Option<serde_json::Value>,
    /// `ipn.State` as its integer value, unlike the string in `/status`.
    pub state: Option<i64>,
    pub prefs: Option<Prefs>,
    #[serde(rename = "NetMap")]
    pub net_map: Option<serde_json::Value>,
    pub peers_changed: Option<serde_json::Value>,
    pub peers_removed: Option<serde_json::Value>,
    pub self_change: Option<serde_json::Value>,
    pub initial_status: Option<serde_json::Value>,
    #[serde(rename = "BrowseToURL")]
    pub browse_to_url: Option<String>,
}

impl Notify {
    /// Whether this notification says peers, routes, or this node changed.
    pub fn signals_peer_change(&self) -> bool {
        let fields = [
            &self.net_map,
            &self.peers_changed,
            &self.peers_removed,
            &self.self_change,
            &self.initial_status,
        ];
        fields.iter().any(|field| field.is_some())
    }
}

/// Treats JSON `null` like an absent field: Go encodes nil maps and slices as
/// `null` rather than leaving them out.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    let value = Option::<T>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default())
}

fn is_false(value: &bool) -> bool {
    !value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_with_null_peer_map_has_no_peers() {
        let status: Status = serde_json::from_value(json!({
            "BackendState": "NeedsLogin",
            "AuthURL": "https://login.tailscale.com/a/abc123",
            "Self": null,
            "Peer": null,
            "ExitNodeStatus": null,
            "CurrentTailnet": null,
            "Health": null,
        }))
        .unwrap();

        assert!(status.peer.is_empty());
        assert!(status.health.is_empty());
        assert!(status.self_status.is_none());
        assert!(status.exit_node_status.is_none());
        assert!(status.current_tailnet.is_none());
    }

    #[test]
    fn status_with_omitted_optional_fields_parses() {
        let status: Status = serde_json::from_value(json!({
            "BackendState": "Stopped",
        }))
        .unwrap();

        assert_eq!(status.backend_state, "Stopped");
        assert_eq!(status.auth_url, "");
        assert!(status.peer.is_empty());
    }

    #[test]
    fn peer_without_tags_location_or_routes_parses() {
        let peer: PeerStatus = serde_json::from_value(json!({
            "ID": "nPeer1CNTRL",
            "HostName": "laptop",
            "DNSName": "laptop.example.ts.net.",
            "OS": "linux",
            "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
            "PrimaryRoutes": null,
            "Online": false,
            "LastSeen": "2026-12-20T08:30:00Z",
        }))
        .unwrap();

        assert!(peer.tags.is_empty());
        assert!(peer.primary_routes.is_empty());
        assert!(peer.location.is_none());
        assert!(!peer.sharee_node);
        assert_eq!(peer.tailscale_ips.len(), 2);
        assert!(peer.last_seen.is_some());
    }

    #[test]
    fn sharee_node_flag_parses() {
        let peer: PeerStatus = serde_json::from_value(json!({
            "ID": "nSharee1CNTRL",
            "ShareeNode": true,
        }))
        .unwrap();

        assert!(peer.sharee_node);
    }

    #[test]
    fn prefs_without_operator_user_parses() {
        let prefs: Prefs = serde_json::from_value(json!({
            "WantRunning": true,
            "ExitNodeID": "",
            "ExitNodeAllowLANAccess": false,
        }))
        .unwrap();

        assert_eq!(prefs.operator_user, "");
    }

    #[test]
    fn notify_carries_state_as_an_integer() {
        let notify: Notify = serde_json::from_value(json!({
            "Version": "1.80.0",
            "State": 6,
        }))
        .unwrap();

        assert_eq!(notify.state, Some(6));
        assert!(notify.prefs.is_none());
    }

    #[test]
    fn every_peer_change_field_signals_a_refresh() {
        let fields = [
            "NetMap",
            "PeersChanged",
            "PeersRemoved",
            "SelfChange",
            "InitialStatus",
        ];

        for field in fields {
            let notify: Notify = serde_json::from_value(json!({ field: {} })).unwrap();
            assert!(
                notify.signals_peer_change(),
                "{field} should signal a refresh"
            );
        }
    }

    #[test]
    fn state_only_notify_does_not_signal_a_refresh() {
        let notify: Notify = serde_json::from_value(json!({ "State": 6 })).unwrap();

        assert!(!notify.signals_peer_change());
    }

    #[test]
    fn masked_prefs_send_only_the_field_being_set() {
        let body = serde_json::to_value(MaskedPrefs::want_running(false)).unwrap();

        assert_eq!(
            body,
            json!({ "WantRunning": false, "WantRunningSet": true }),
        );
    }

    #[test]
    fn selecting_an_exit_node_also_clears_the_ip_selection() {
        let body = serde_json::to_value(MaskedPrefs::exit_node_id("nExit1CNTRL")).unwrap();

        assert_eq!(
            body,
            json!({
                "ExitNodeID": "nExit1CNTRL",
                "ExitNodeIDSet": true,
                "ExitNodeIP": "",
                "ExitNodeIPSet": true,
            }),
        );
    }

    #[test]
    fn masked_prefs_toggle_lan_access() {
        let body = serde_json::to_value(MaskedPrefs::exit_node_allow_lan_access(true)).unwrap();

        assert_eq!(
            body,
            json!({ "ExitNodeAllowLANAccess": true, "ExitNodeAllowLANAccessSet": true }),
        );
    }
}
