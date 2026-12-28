//! Tailnet state shared by the controller, window, and tray.

use std::sync::Arc;

use jiff::{Timestamp, tz::TimeZone};
use slipway_core::tailscale::{
    BackendState, ExitNodeKind, GeoLocation, NodeId, PeerInfo, TailnetSnapshot,
};
use url::Url;

pub const OPERATOR_SETUP_COMMAND: &str = "sudo tailscale set --operator=$USER";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    RotateNow,
    PauseRotation(bool),
    Settings(Box<slipway_core::config::SlipwayConfig>),
    Connect,
    Disconnect,
    SignIn,
    SetExitNode(NodeId),
    ClearExitNode,
    UseSuggestedExitNode,
    SetAllowLanAccess(bool),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::RotateNow => "Rotate now",
            Self::PauseRotation(_) => "Pause or resume rotation",
            Self::Settings(_) => "Update rotation settings",
            Self::Connect => "Connect",
            Self::Disconnect => "Disconnect",
            Self::SignIn => "Sign in",
            Self::SetExitNode(_) => "Use exit node",
            Self::ClearExitNode => "Clear exit node",
            Self::UseSuggestedExitNode => "Use suggested",
            Self::SetAllowLanAccess(_) => "Allow LAN access",
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub enum Daemon {
    #[default]
    Loading,
    Unavailable,
    Ready(Arc<TailnetSnapshot>),
}

#[derive(Clone, Default, PartialEq)]
pub struct TailnetState {
    pub rotation: slipway_core::state_store::RotationState,
    /// Mirrors `rotation.enabled` in config.toml. The saved `paused` flag
    /// outlives disabling rotation, so it only means something while enabled.
    pub rotation_enabled: bool,
    pub next_rotation: Option<Timestamp>,
    pub confirmed_lan_preference: Option<bool>,
    pub daemon: Daemon,
    pub want_running: Option<bool>,
    pub exit_node_id: Option<NodeId>,
    pub allow_lan_access: Option<bool>,
    pub operator_required: bool,
    pub login_pending: bool,
    pub problem: Option<&'static str>,
}

impl TailnetState {
    pub fn snapshot(&self) -> Option<&TailnetSnapshot> {
        match &self.daemon {
            Daemon::Ready(snapshot) => Some(snapshot),
            Daemon::Loading | Daemon::Unavailable => None,
        }
    }

    pub fn status_label(&self) -> &'static str {
        match &self.daemon {
            Daemon::Loading => "Checking Tailscale",
            Daemon::Unavailable => "Daemon unavailable",
            Daemon::Ready(snapshot) => match snapshot.backend_state {
                BackendState::Running => "Running",
                BackendState::Stopped => "Stopped",
                BackendState::NeedsLogin => "Sign-in required",
                BackendState::Starting => "Starting",
                BackendState::NeedsMachineAuth => "Device approval required",
                BackendState::InUseOtherUser => "In use by another user",
                BackendState::NoState => "Unconfigured",
                BackendState::Unknown => "Unknown state",
            },
        }
    }

    pub fn connection_action(&self) -> Action {
        let running = self.snapshot().is_some_and(|snapshot| {
            matches!(
                snapshot.backend_state,
                BackendState::Running | BackendState::Starting
            )
        });
        if self.want_running.unwrap_or(running) {
            Action::Disconnect
        } else {
            Action::Connect
        }
    }

    pub fn allows(&self, action: &Action) -> bool {
        if matches!(
            action,
            Action::Settings(_) | Action::PauseRotation(_) | Action::RotateNow
        ) {
            // Local controls remain available while disconnected. A rotation
            // checks fresh status and permissions before writing to the daemon.
            return true;
        }
        if self.operator_required || self.login_pending || self.want_running.is_none() {
            return false;
        }

        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        match snapshot.backend_state {
            BackendState::Running => match action {
                Action::Connect | Action::Disconnect => *action == self.connection_action(),
                Action::SetExitNode(_)
                | Action::ClearExitNode
                | Action::UseSuggestedExitNode
                | Action::SetAllowLanAccess(_) => true,
                _ => false,
            },
            BackendState::Stopped | BackendState::Starting => match action {
                Action::Connect | Action::Disconnect => *action == self.connection_action(),
                Action::SetExitNode(_) | Action::ClearExitNode | Action::SetAllowLanAccess(_) => {
                    true
                }
                _ => false,
            },
            BackendState::NeedsLogin | BackendState::NoState => *action == Action::SignIn,
            _ => false,
        }
    }

    pub fn rotation_paused(&self) -> bool {
        self.rotation_enabled && self.rotation.paused
    }

    pub fn allows_exit_node_switch(&self) -> bool {
        self.allows(&Action::ClearExitNode)
    }

    pub fn active_exit_node_id(&self) -> Option<&NodeId> {
        self.snapshot()
            .and_then(|snapshot| snapshot.exit_node.as_ref().map(|exit| &exit.id))
            .or(self.exit_node_id.as_ref())
    }

    pub fn needs_login(&self) -> bool {
        self.snapshot().is_some_and(|snapshot| {
            matches!(
                snapshot.backend_state,
                BackendState::NeedsLogin | BackendState::NoState
            )
        })
    }
}

pub fn local_time(timestamp: Timestamp) -> String {
    timestamp
        .to_zoned_datetime(TimeZone::system())
        .strftime("%a %b %d %H:%M:%S")
        .to_string()
}

pub fn os_name(peer: &PeerInfo) -> &str {
    match peer.os.as_str() {
        "linux" => "Linux",
        "windows" => "Windows",
        "macos" | "darwin" => "macOS",
        "ios" => "iOS",
        "android" => "Android",
        "freebsd" => "FreeBSD",
        other => other,
    }
}

pub fn device_name(peer: &PeerInfo) -> &str {
    if !peer.hostname.is_empty() {
        &peer.hostname
    } else if !peer.dns_name.is_empty() {
        &peer.dns_name
    } else {
        peer.id.as_str()
    }
}

/// Matches `tailscale status`, hiding Mullvad servers and sharee peers from
/// the device list while keeping them in the snapshot.
fn show_in_tailnet_list(peer: &PeerInfo) -> bool {
    if peer.is_sharee_node {
        return false;
    }
    match peer.exit_node_kind {
        ExitNodeKind::Owned => true,
        ExitNodeKind::Mullvad => false,
    }
}

pub fn filter_tailnet_peers<'a>(
    peers: &'a [PeerInfo],
    query: &str,
) -> impl Iterator<Item = &'a PeerInfo> {
    let query = query.trim().to_lowercase();
    peers
        .iter()
        .filter(|peer| show_in_tailnet_list(peer))
        .filter(move |peer| peer_matches_query(peer, &query))
}

fn peer_matches_query(peer: &PeerInfo, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }

    let text_fields = [
        peer.hostname.as_str(),
        &peer.dns_name,
        &peer.os,
        os_name(peer),
    ];
    let matches_text = text_fields
        .into_iter()
        .chain(peer.tags.iter().map(String::as_str))
        .any(|field| field.to_lowercase().contains(query));
    if matches_text {
        return true;
    }

    peer.tailscale_ips
        .iter()
        .any(|ip| ip.to_string().contains(query))
}

pub fn exit_node_label(snapshot: &TailnetSnapshot) -> Option<String> {
    let exit = snapshot.exit_node.as_ref()?;
    let peer = snapshot.peers.iter().find(|peer| peer.id == exit.id);
    let name = peer.map_or(exit.id.as_str(), device_name);
    let location = peer
        .and_then(|peer| peer.location.as_ref())
        .and_then(format_location);
    let availability = if exit.online { "" } else { " (offline)" };

    match location {
        Some(location) => Some(format!("Exit node: {name} — {location}{availability}")),
        None => Some(format!("Exit node: {name}{availability}")),
    }
}

pub fn format_location(location: &GeoLocation) -> Option<String> {
    let city = non_empty_trimmed(&location.city).or_else(|| non_empty_trimmed(&location.city_code));
    let country =
        non_empty_trimmed(&location.country).or_else(|| non_empty_trimmed(&location.country_code));
    match (city, country) {
        (Some(city), Some(country)) => Some(format!("{city}, {country}")),
        (Some(place), None) | (None, Some(place)) => Some(place.to_owned()),
        (None, None) => None,
    }
}

fn non_empty_trimmed(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub fn format_last_seen(last_seen: Option<Timestamp>, now: Timestamp) -> String {
    let Some(seen) = last_seen else {
        return "Last seen unknown".into();
    };

    let minutes = now.duration_since(seen).as_secs() / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    if days >= 1 {
        format!("{days}d ago")
    } else if hours >= 1 {
        format!("{hours}h ago")
    } else if minutes >= 1 {
        format!("{minutes}m ago")
    } else {
        "Just now".into()
    }
}

pub fn validate_auth_url(raw: &str) -> Option<Url> {
    let authority_and_path = raw.strip_prefix("https://")?;
    if authority_and_path.starts_with(['/', '?', '#'])
        || raw
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || "\\`'\"$;&|<>()".contains(ch))
    {
        return None;
    }

    let url = Url::parse(raw).ok()?;
    if url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }

    Some(url)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use slipway_core::tailscale::{ActiveExitNode, ExitNodeKind, GeoLocation, NodeId};

    use super::*;

    pub fn snapshot(backend_state: BackendState) -> TailnetSnapshot {
        TailnetSnapshot {
            backend_state,
            auth_url: None,
            tailnet_name: Some("example.ts.net".into()),
            self_node: None,
            peers: Vec::new(),
            exit_node: None,
            health: Vec::new(),
        }
    }

    fn peer() -> PeerInfo {
        PeerInfo {
            id: NodeId::new("node-1"),
            hostname: "workstation".into(),
            dns_name: "dev-box.example.ts.net".into(),
            os: "linux".into(),
            tailscale_ips: vec![
                Ipv4Addr::new(100, 64, 0, 1).into(),
                "fd7a:115c:a1e0::1".parse::<Ipv6Addr>().unwrap().into(),
            ],
            tags: vec!["tag:development".into()],
            online: true,
            last_seen: None,
            is_exit_node_option: false,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Owned,
            location: None,
        }
    }

    pub fn owned_exit_node() -> PeerInfo {
        PeerInfo {
            id: NodeId::new("node-exit"),
            hostname: "homelab".into(),
            dns_name: "homelab.example.ts.net".into(),
            os: "linux".into(),
            tailscale_ips: vec![Ipv4Addr::new(100, 64, 0, 2).into()],
            tags: vec!["tag:exit".into()],
            online: true,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: false,
            is_subnet_router: true,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Owned,
            location: Some(GeoLocation {
                country: "United States".into(),
                country_code: "US".into(),
                city: "Chicago".into(),
                city_code: "ORD".into(),
                priority: 0,
            }),
        }
    }

    fn mullvad_peer() -> PeerInfo {
        PeerInfo {
            id: NodeId::new("node-mullvad"),
            hostname: "ch-zrh-wg-001".into(),
            dns_name: "ch-zrh-wg-001.mullvad.ts.net".into(),
            os: "linux".into(),
            tailscale_ips: vec![Ipv4Addr::new(100, 100, 0, 5).into()],
            tags: vec!["tag:mullvad-exit-node".into()],
            online: true,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: true,
            is_subnet_router: false,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Mullvad,
            location: Some(GeoLocation {
                country: "Switzerland".into(),
                country_code: "CH".into(),
                city: "Zurich".into(),
                city_code: "ZRH".into(),
                priority: 100,
            }),
        }
    }

    fn sharee_peer() -> PeerInfo {
        PeerInfo {
            id: NodeId::new("node-sharee"),
            hostname: "guest-laptop".into(),
            dns_name: "guest-laptop.other.ts.net".into(),
            os: "linux".into(),
            tailscale_ips: vec![Ipv4Addr::new(100, 64, 9, 1).into()],
            tags: vec!["tag:shared".into()],
            online: true,
            last_seen: None,
            is_exit_node_option: false,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: true,
            exit_node_kind: ExitNodeKind::Owned,
            location: None,
        }
    }

    #[test]
    fn peer_search_matches_each_displayed_field_case_insensitively() {
        let peers = [peer()];
        for query in [
            "  WORKSTATION ",
            "dev-box",
            "100.64.0.1",
            "FD7A",
            "Linux",
            "tag:development",
            "",
        ] {
            assert_eq!(filter_tailnet_peers(&peers, query).count(), 1, "{query:?}");
        }
        assert_eq!(filter_tailnet_peers(&peers, "phone").count(), 0);
    }

    #[test]
    fn peer_search_accepts_both_displayed_and_reported_os_names() {
        let mac = PeerInfo {
            os: "darwin".into(),
            ..peer()
        };
        assert_eq!(os_name(&mac), "macOS");
        let peers = [mac];
        for query in ["macOS", "darwin"] {
            assert_eq!(filter_tailnet_peers(&peers, query).count(), 1, "{query}");
        }
    }

    #[test]
    fn mullvad_peers_are_excluded_from_the_tailnet_list_and_search() {
        let own = peer();
        let mullvad = mullvad_peer();
        let peers = [own.clone(), mullvad];

        let listed_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(listed_ids, [&own.id]);

        for query in [
            "ch-zrh",
            "mullvad.ts.net",
            "tag:mullvad-exit-node",
            "100.100.0.5",
        ] {
            assert_eq!(
                filter_tailnet_peers(&peers, query).count(),
                0,
                "Mullvad peer matched query {query:?}",
            );
        }

        // A query that matches both OS fields still excludes the Mullvad peer.
        let linux_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "linux")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(linux_ids, [&own.id]);
    }

    #[test]
    fn sharee_peers_are_excluded_from_the_tailnet_list_and_search() {
        let own = peer();
        let sharee = sharee_peer();
        let peers = [own.clone(), sharee];

        let listed_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(listed_ids, [&own.id]);

        for query in ["guest-laptop", "other.ts.net", "tag:shared", "100.64.9.1"] {
            assert_eq!(
                filter_tailnet_peers(&peers, query).count(),
                0,
                "sharee peer matched query {query:?}",
            );
        }

        // A query matching both OS fields still excludes the sharee peer.
        let linux_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "linux")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(linux_ids, [&own.id]);
    }

    #[test]
    fn own_device_tagged_mullvad_lab_remains_listed() {
        let mut lab = peer();
        lab.id = NodeId::new("node-mullvad-lab");
        lab.hostname = "mullvad-lab".into();
        lab.dns_name = "mullvad-lab.example.ts.net".into();
        lab.tags = vec!["tag:mullvad-lab".into()];
        let peers = [lab.clone(), mullvad_peer()];

        let listed_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(listed_ids, [&lab.id]);

        let searched_ids: Vec<&NodeId> = filter_tailnet_peers(&peers, "tag:mullvad-lab")
            .map(|peer| &peer.id)
            .collect();
        assert_eq!(searched_ids, [&lab.id]);
    }

    #[test]
    fn tailnet_list_is_empty_when_only_hidden_peers_are_present() {
        let peers = [mullvad_peer(), sharee_peer()];

        assert_eq!(filter_tailnet_peers(&peers, "").count(), 0);
        assert_eq!(filter_tailnet_peers(&peers, "ch-zrh").count(), 0);
        assert_eq!(filter_tailnet_peers(&peers, "guest-laptop").count(), 0);
    }

    #[test]
    fn owned_exit_nodes_including_those_with_a_location_remain_listed() {
        let exit = owned_exit_node();
        let peers = [exit.clone(), mullvad_peer()];

        let listed: Vec<&PeerInfo> = filter_tailnet_peers(&peers, "").collect();
        assert_eq!(listed, [&exit]);
        assert!(listed[0].is_exit_node_option);
        assert!(listed[0].is_subnet_router);

        let searched: Vec<&PeerInfo> = filter_tailnet_peers(&peers, "homelab").collect();
        assert_eq!(searched, [&exit]);
    }

    #[test]
    fn active_mullvad_exit_node_is_shown_in_the_header_with_its_location() {
        let mullvad = mullvad_peer();
        let mut status = snapshot(BackendState::Running);
        status.peers = vec![peer(), mullvad.clone()];
        status.exit_node = Some(ActiveExitNode {
            id: mullvad.id.clone(),
            online: true,
        });

        assert_eq!(filter_tailnet_peers(&status.peers, "").count(), 1);
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: ch-zrh-wg-001 — Zurich, Switzerland"),
        );

        status.exit_node = Some(ActiveExitNode {
            id: mullvad.id,
            online: false,
        });
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: ch-zrh-wg-001 — Zurich, Switzerland (offline)"),
        );
    }

    #[test]
    fn active_owned_exit_node_header_formats_with_and_without_location() {
        let mut homelab = owned_exit_node();
        let mut status = snapshot(BackendState::Running);
        status.peers = vec![homelab.clone()];

        assert_eq!(exit_node_label(&status), None);

        status.exit_node = Some(ActiveExitNode {
            id: homelab.id.clone(),
            online: true,
        });
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: homelab — Chicago, United States"),
        );

        homelab.location = None;
        status.peers = vec![homelab.clone()];
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: homelab"),
        );

        status.exit_node = Some(ActiveExitNode {
            id: homelab.id,
            online: false,
        });
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: homelab (offline)"),
        );

        status.exit_node = Some(ActiveExitNode {
            id: NodeId::new("node-unknown"),
            online: true,
        });
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: node-unknown"),
        );
    }

    #[test]
    fn exit_node_location_handles_partial_fields_and_codes() {
        let mut mullvad = mullvad_peer();
        mullvad.location = Some(GeoLocation {
            country: "Switzerland".into(),
            ..GeoLocation::default()
        });
        let mut status = snapshot(BackendState::Running);
        status.exit_node = Some(ActiveExitNode {
            id: mullvad.id.clone(),
            online: true,
        });
        status.peers = vec![mullvad.clone()];
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: ch-zrh-wg-001 — Switzerland"),
        );

        mullvad.location = Some(GeoLocation {
            city: "Zurich".into(),
            country_code: "CH".into(),
            ..GeoLocation::default()
        });
        status.peers = vec![mullvad.clone()];
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: ch-zrh-wg-001 — Zurich, CH"),
        );

        mullvad.location = Some(GeoLocation::default());
        status.peers = vec![mullvad];
        assert_eq!(
            exit_node_label(&status).as_deref(),
            Some("Exit node: ch-zrh-wg-001"),
        );
    }

    #[test]
    fn last_seen_accounts_for_missing_times_and_clock_skew() {
        let now: Timestamp = "2026-12-23T12:00:00Z".parse().unwrap();
        assert_eq!(format_last_seen(None, now), "Last seen unknown");
        for (seen, label) in [
            ("2026-12-23T12:00:20Z", "Just now"),
            ("2026-12-23T11:29:40Z", "30m ago"),
            ("2026-12-23T08:00:00Z", "4h ago"),
            ("2026-12-21T12:00:00Z", "2d ago"),
        ] {
            assert_eq!(format_last_seen(Some(seen.parse().unwrap()), now), label);
        }
    }

    #[test]
    fn valid_https_auth_url_preserves_the_login_path_and_query() {
        let raw = "https://login.example.test/a/example?next=%2F";
        assert_eq!(validate_auth_url(raw).unwrap().as_str(), raw);
    }

    #[test]
    fn auth_url_rejects_other_schemes_and_raw_shell_metacharacters() {
        for raw in [
            "https://",
            "https:///login.example.test",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "http://login.example.test",
            "--help",
            "https://login.example.test/;echo",
            "https://login.example.test/\n",
            "https://login.example.test/$(echo)",
            "https://login.example.test/?a=b&c=d",
            "https://user@login.example.test",
        ] {
            assert!(validate_auth_url(raw).is_none(), "{raw:?}");
        }
    }
}
