//! Tailnet state shared by the controller, window, and tray.

use std::sync::Arc;

use jiff::Timestamp;
use slipway_core::tailscale::{BackendState, PeerInfo, TailnetSnapshot};
use url::Url;

pub const OPERATOR_SETUP_COMMAND: &str = "sudo tailscale set --operator=$USER";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Connect,
    Disconnect,
    SignIn,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connect => "Connect",
            Self::Disconnect => "Disconnect",
            Self::SignIn => "Sign in",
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
    pub daemon: Daemon,
    pub want_running: Option<bool>,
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

    pub fn allows(&self, action: Action) -> bool {
        if self.operator_required || self.login_pending || self.want_running.is_none() {
            return false;
        }

        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        match snapshot.backend_state {
            BackendState::Running | BackendState::Stopped | BackendState::Starting => {
                action == self.connection_action()
            }
            BackendState::NeedsLogin | BackendState::NoState => action == Action::SignIn,
            _ => false,
        }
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

pub fn device_name(peer: &PeerInfo) -> &str {
    if !peer.hostname.is_empty() {
        &peer.hostname
    } else if !peer.dns_name.is_empty() {
        &peer.dns_name
    } else {
        peer.id.as_str()
    }
}

pub fn filter_peers<'a>(peers: &'a [PeerInfo], query: &str) -> impl Iterator<Item = &'a PeerInfo> {
    let query = query.trim().to_lowercase();
    peers.iter().filter(move |peer| {
        query.is_empty()
            || [&peer.hostname, &peer.dns_name, &peer.os]
                .into_iter()
                .chain(&peer.tags)
                .any(|field| field.to_lowercase().contains(&query))
            || peer
                .tailscale_ips
                .iter()
                .any(|ip| ip.to_string().contains(&query))
    })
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

    use slipway_core::tailscale::{ExitNodeKind, NodeId};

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
            assert_eq!(filter_peers(&peers, query).count(), 1, "{query:?}");
        }
        assert_eq!(filter_peers(&peers, "phone").count(), 0);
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
