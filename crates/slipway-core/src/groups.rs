//! Hybrid exit-node groups combining pinned node IDs and dynamic filter rules
//! (decision D-005).
//!
//! Mullvad server hostnames rotate over time, so static node lists rot. A group
//! lets users pin specific nodes (by stable [`NodeId`]) alongside dynamic rules
//! matching Mullvad locations, owned exit nodes, or tags, then resolves both
//! against a live [`TailnetSnapshot`].

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::tailscale::{ExitNodeKind, NodeId, PeerInfo, TailnetSnapshot};

/// Prefix Tailscale puts on ACL tags in `/localapi/v0/status`.
const TAG_PREFIX: &str = "tag:";

/// One explicitly pinned exit node in a group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedNode {
    pub node_id: NodeId,
    /// Last seen hostname or DNS name, kept so the UI can still name a node
    /// that disappeared from the tailnet.
    #[serde(default)]
    pub last_known_name: String,
}

impl PinnedNode {
    pub fn new(node_id: NodeId, last_known_name: impl Into<String>) -> Self {
        Self {
            node_id,
            last_known_name: last_known_name.into(),
        }
    }
}

/// Which category of exit nodes a [`GroupRule`] selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// Mullvad exit nodes (`.mullvad.ts.net`).
    Mullvad,
    /// Self-hosted exit nodes on your own tailnet (non-Mullvad, non-sharee).
    Owned,
    /// Any exit node offered by `tailscaled`, regardless of operator.
    #[default]
    Any,
}

impl RuleKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mullvad => "Mullvad",
            Self::Owned => "Owned",
            Self::Any => "Any",
        }
    }
}

/// Dynamic filter rule inside an [`ExitNodeGroup`].
///
/// Every non-empty constraint on a rule must match (logical AND). Multiple
/// rules inside one group are unioned together (logical OR).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupRule {
    pub kind: RuleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl GroupRule {
    /// Whether `peer` satisfies every active constraint on this rule.
    ///
    /// Callers must still check `peer.is_exit_node_option` (done by
    /// [`ExitNodeGroup::resolve`]); this checks only the rule's own filters.
    pub fn matches(&self, peer: &PeerInfo) -> bool {
        if !self.matches_kind(peer) {
            return false;
        }
        if !self.matches_country(peer) {
            return false;
        }
        if !self.matches_city(peer) {
            return false;
        }
        self.matches_tags(peer)
    }

    fn matches_kind(&self, peer: &PeerInfo) -> bool {
        match self.kind {
            RuleKind::Mullvad => peer.exit_node_kind == ExitNodeKind::Mullvad,
            RuleKind::Owned => peer.exit_node_kind == ExitNodeKind::Owned && !peer.is_sharee_node,
            RuleKind::Any => true,
        }
    }

    fn matches_country(&self, peer: &PeerInfo) -> bool {
        let Some(expected) = non_empty_trimmed(self.country_code.as_deref()) else {
            return true;
        };
        let Some(location) = peer.location.as_ref() else {
            return false;
        };
        location.country_code.trim().eq_ignore_ascii_case(expected)
    }

    fn matches_city(&self, peer: &PeerInfo) -> bool {
        let Some(expected) = non_empty_trimmed(self.city.as_deref()) else {
            return true;
        };
        let Some(location) = peer.location.as_ref() else {
            return false;
        };
        let matches_name = location.city.trim().eq_ignore_ascii_case(expected);
        let matches_code = location.city_code.trim().eq_ignore_ascii_case(expected);
        matches_name || matches_code
    }

    fn matches_tags(&self, peer: &PeerInfo) -> bool {
        for raw_tag in &self.tags {
            let Some(expected) = normalize_tag(raw_tag) else {
                continue;
            };
            let peer_has_tag = peer
                .tags
                .iter()
                .filter_map(|tag| normalize_tag(tag))
                .any(|tag| tag == expected);
            if !peer_has_tag {
                return false;
            }
        }
        true
    }

    /// Short human-readable summary of the rule for the UI.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if let Some(country) = non_empty_trimmed(self.country_code.as_deref()) {
            parts.push(country.to_ascii_uppercase());
        }
        if let Some(city) = non_empty_trimmed(self.city.as_deref()) {
            parts.push(city.to_owned());
        }
        let clean_tags: Vec<&str> = self
            .tags
            .iter()
            .filter_map(|tag| non_empty_trimmed(Some(tag.as_str())))
            .collect();
        if !clean_tags.is_empty() {
            parts.push(format!("tags: {}", clean_tags.join(", ")));
        }
        parts.join(" · ")
    }
}

/// A named hybrid exit-node group persisted in `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExitNodeGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<PinnedNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<GroupRule>,
}

/// The result of evaluating an [`ExitNodeGroup`] against a [`TailnetSnapshot`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedGroup {
    /// Eligible exit nodes that are currently online.
    pub online: Vec<PeerInfo>,
    /// Eligible exit nodes that are currently offline.
    pub offline: Vec<PeerInfo>,
    /// Pinned entries whose `node_id` is absent from the snapshot or no longer
    /// advertises `is_exit_node_option`.
    pub missing_pinned: Vec<PinnedNode>,
}

impl ResolvedGroup {
    pub fn total_candidates(&self) -> usize {
        self.online.len() + self.offline.len()
    }
}

impl ExitNodeGroup {
    /// Evaluates this group against `snapshot`.
    ///
    /// Unions pinned nodes and dynamic rule matches, filters strictly to
    /// `peer.is_exit_node_option`, deduplicates by stable `NodeId`, splits into
    /// `online` and `offline` candidates in `snapshot.peers`'s deterministic
    /// order, and collects disappeared or non-exit pinned nodes in
    /// `missing_pinned`.
    pub fn resolve(&self, snapshot: &TailnetSnapshot) -> ResolvedGroup {
        let pinned_ids: HashSet<&NodeId> = self.pinned.iter().map(|pin| &pin.node_id).collect();
        let mut seen_ids: HashSet<&NodeId> = HashSet::new();
        let mut online = Vec::new();
        let mut offline = Vec::new();

        for peer in &snapshot.peers {
            if !peer.is_exit_node_option {
                continue;
            }
            let is_pinned = pinned_ids.contains(&peer.id);
            let matches_any_rule = self.rules.iter().any(|rule| rule.matches(peer));
            if !is_pinned && !matches_any_rule {
                continue;
            }
            if !seen_ids.insert(&peer.id) {
                continue;
            }

            if peer.online {
                online.push(peer.clone());
            } else {
                offline.push(peer.clone());
            }
        }

        let mut seen_missing: HashSet<&NodeId> = HashSet::new();
        let mut missing_pinned = Vec::new();
        for pin in &self.pinned {
            let resolved = seen_ids.contains(&pin.node_id);
            if !resolved && seen_missing.insert(&pin.node_id) {
                missing_pinned.push(pin.clone());
            }
        }

        ResolvedGroup {
            online,
            offline,
            missing_pinned,
        }
    }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|trimmed| !trimmed.is_empty())
}

fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let bare = lowered.strip_prefix(TAG_PREFIX).unwrap_or(&lowered);
    if bare.is_empty() {
        None
    } else {
        Some(bare.to_owned())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tailscale::{BackendState, GeoLocation};

    pub(crate) fn snapshot_with(peers: Vec<PeerInfo>) -> TailnetSnapshot {
        TailnetSnapshot {
            backend_state: BackendState::Running,
            auth_url: None,
            tailnet_name: Some("example.ts.net".into()),
            self_node: None,
            peers,
            exit_node: None,
            health: Vec::new(),
        }
    }

    pub(crate) fn owned_peer(id: &str, name: &str, online: bool, exit_option: bool) -> PeerInfo {
        PeerInfo {
            id: NodeId::new(id),
            hostname: name.into(),
            dns_name: format!("{name}.example.ts.net"),
            os: "linux".into(),
            tailscale_ips: Vec::new(),
            tags: Vec::new(),
            online,
            last_seen: None,
            is_exit_node_option: exit_option,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Owned,
            location: None,
        }
    }

    fn mullvad_peer(
        id: &str,
        name: &str,
        country_code: &str,
        city: &str,
        city_code: &str,
        online: bool,
    ) -> PeerInfo {
        PeerInfo {
            id: NodeId::new(id),
            hostname: name.into(),
            dns_name: format!("{name}.mullvad.ts.net"),
            os: "linux".into(),
            tailscale_ips: Vec::new(),
            tags: vec!["tag:mullvad-exit-node".into()],
            online,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Mullvad,
            location: Some(GeoLocation {
                country: String::new(),
                country_code: country_code.into(),
                city: city.into(),
                city_code: city_code.into(),
                priority: 100,
            }),
        }
    }

    #[test]
    fn resolves_pinned_nodes_and_flags_missing_or_non_exit_pins() {
        let mut revoked_exit = owned_peer("nRevoked", "former-exit", true, false);
        revoked_exit.tags = vec!["tag:exit".into()];

        let snapshot = snapshot_with(vec![
            owned_peer("nOnline", "homelab", true, true),
            owned_peer("nOffline", "cabin", false, true),
            revoked_exit,
        ]);

        let group = ExitNodeGroup {
            name: "Pinned".into(),
            pinned: vec![
                PinnedNode::new(NodeId::new("nOnline"), "homelab"),
                PinnedNode::new(NodeId::new("nOffline"), "cabin"),
                PinnedNode::new(NodeId::new("nRevoked"), "former-exit"),
                PinnedNode::new(NodeId::new("nGone"), "old-vps"),
                // Duplicate missing pin should only warn once.
                PinnedNode::new(NodeId::new("nGone"), "old-vps"),
            ],
            rules: Vec::new(),
        };

        let resolved = group.resolve(&snapshot);

        assert_eq!(resolved.online.len(), 1);
        assert_eq!(resolved.online[0].id, NodeId::new("nOnline"));
        assert_eq!(resolved.offline.len(), 1);
        assert_eq!(resolved.offline[0].id, NodeId::new("nOffline"));
        let missing_ids: Vec<&str> = resolved
            .missing_pinned
            .iter()
            .map(|pin| pin.node_id.as_str())
            .collect();
        assert_eq!(missing_ids, ["nRevoked", "nGone"]);
        assert_eq!(resolved.total_candidates(), 2);
    }

    #[test]
    fn mullvad_rule_matches_country_and_city_case_insensitively() {
        let snapshot = snapshot_with(vec![
            mullvad_peer("nZrh1", "ch-zrh-wg-001", "CH", "Zurich", "ZRH", true),
            mullvad_peer("nZrh2", "ch-zrh-wg-002", "CH", "Zurich", "ZRH", false),
            mullvad_peer("nGva1", "ch-gva-wg-001", "CH", "Geneva", "GVA", true),
            mullvad_peer("nChi1", "us-chi-wg-001", "US", "Chicago", "CHI", true),
            owned_peer("nHome", "homelab", true, true),
        ]);

        let zurich = ExitNodeGroup {
            name: "Zurich".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Mullvad,
                country_code: Some("ch".into()),
                city: Some("zurich".into()),
                tags: Vec::new(),
            }],
        };

        let resolved = zurich.resolve(&snapshot);
        assert_eq!(resolved.online.len(), 1);
        assert_eq!(resolved.online[0].id, NodeId::new("nZrh1"));
        assert_eq!(resolved.offline.len(), 1);
        assert_eq!(resolved.offline[0].id, NodeId::new("nZrh2"));
        assert!(resolved.missing_pinned.is_empty());

        let by_city_code = ExitNodeGroup {
            name: "Geneva".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Mullvad,
                country_code: Some(" CH ".into()),
                city: Some("gva".into()),
                tags: Vec::new(),
            }],
        };
        let resolved_gva = by_city_code.resolve(&snapshot);
        assert_eq!(resolved_gva.online.len(), 1);
        assert_eq!(resolved_gva.online[0].id, NodeId::new("nGva1"));
    }

    #[test]
    fn owned_rule_excludes_mullvad_and_sharee_peers_while_any_includes_them() {
        let mut sharee = owned_peer("nSharee", "friend-exit", true, true);
        sharee.is_sharee_node = true;

        let snapshot = snapshot_with(vec![
            owned_peer("nOwn", "homelab", true, true),
            owned_peer("nNotExit", "laptop", true, false),
            sharee,
            mullvad_peer("nMullvad", "ch-zrh-wg-001", "CH", "Zurich", "ZRH", true),
        ]);

        let owned_only = ExitNodeGroup {
            name: "Owned".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Owned,
                ..GroupRule::default()
            }],
        };
        let resolved_owned = owned_only.resolve(&snapshot);
        let owned_ids: Vec<&str> = resolved_owned
            .online
            .iter()
            .map(|peer| peer.id.as_str())
            .collect();
        assert_eq!(owned_ids, ["nOwn"]);

        let any_exit = ExitNodeGroup {
            name: "All".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Any,
                ..GroupRule::default()
            }],
        };
        let resolved_any = any_exit.resolve(&snapshot);
        let any_ids: Vec<&str> = resolved_any
            .online
            .iter()
            .map(|peer| peer.id.as_str())
            .collect();
        assert_eq!(any_ids, ["nOwn", "nSharee", "nMullvad"]);
    }

    #[test]
    fn tag_rule_requires_all_tags_and_ignores_case_and_prefix() {
        let mut prod_exit = owned_peer("nProd", "prod-exit", true, true);
        prod_exit.tags = vec!["tag:exit".into(), "tag:prod".into()];

        let mut dev_exit = owned_peer("nDev", "dev-exit", true, true);
        dev_exit.tags = vec!["tag:exit".into(), "tag:dev".into()];

        let snapshot = snapshot_with(vec![prod_exit, dev_exit]);

        let group = ExitNodeGroup {
            name: "Prod Exits".into(),
            pinned: Vec::new(),
            rules: vec![GroupRule {
                kind: RuleKind::Owned,
                country_code: None,
                city: None,
                tags: vec!["EXIT".into(), "tag:Prod".into()],
            }],
        };

        let resolved = group.resolve(&snapshot);
        let ids: Vec<&str> = resolved
            .online
            .iter()
            .map(|peer| peer.id.as_str())
            .collect();
        assert_eq!(ids, ["nProd"]);
    }

    #[test]
    fn overlapping_pin_and_multiple_rules_deduplicate_by_node_id() {
        let zrh = mullvad_peer("nZrh1", "ch-zrh-wg-001", "CH", "Zurich", "ZRH", true);
        let home = owned_peer("nHome", "homelab", true, true);
        let snapshot = snapshot_with(vec![zrh.clone(), zrh, home]);

        let group = ExitNodeGroup {
            name: "Trusted".into(),
            pinned: vec![
                PinnedNode::new(NodeId::new("nZrh1"), "ch-zrh-wg-001"),
                PinnedNode::new(NodeId::new("nHome"), "homelab"),
            ],
            rules: vec![
                GroupRule {
                    kind: RuleKind::Mullvad,
                    country_code: Some("CH".into()),
                    city: None,
                    tags: Vec::new(),
                },
                GroupRule {
                    kind: RuleKind::Any,
                    ..GroupRule::default()
                },
            ],
        };

        let resolved = group.resolve(&snapshot);
        let ids: Vec<&str> = resolved
            .online
            .iter()
            .map(|peer| peer.id.as_str())
            .collect();
        assert_eq!(ids, ["nZrh1", "nHome"]);
    }

    #[test]
    fn rule_summary_formats_populated_constraints() {
        let rule = GroupRule {
            kind: RuleKind::Mullvad,
            country_code: Some("ch".into()),
            city: Some("Zurich".into()),
            tags: vec!["tag:fast".into()],
        };

        assert_eq!(rule.summary(), "Mullvad · CH · Zurich · tags: tag:fast");
        assert_eq!(GroupRule::default().summary(), "Any");
    }
}
