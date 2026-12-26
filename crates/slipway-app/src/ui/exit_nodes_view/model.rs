//! Group drafts and the flattened exit node browser, independent of GPUI.
use crate::state::{device_name, format_location};
use slipway_core::groups::{ExitNodeGroup, GroupRule, PinnedNode, RuleKind};
use slipway_core::tailscale::{ExitNodeKind, PeerInfo};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BrowserScope {
    #[default]
    All,
    Own,
    Mullvad,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum BrowserRow {
    SectionHeader {
        title: String,
        count: usize,
    },
    Country {
        name: String,
        code: String,
        count: usize,
    },
    City {
        name: String,
        count: usize,
    },
    Node {
        peer: Box<PeerInfo>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct GroupDraft {
    /// `None` when creating a new group; `Some(original_name)` when editing.
    pub(super) original_name: Option<String>,
    pub(super) pinned: Vec<PinnedNode>,
    pub(super) rules: Vec<GroupRule>,
    pub(super) new_rule_kind: RuleKind,
    pub(super) error: Option<String>,
}

impl GroupDraft {
    pub(super) fn new_empty() -> Self {
        Self {
            original_name: None,
            pinned: Vec::new(),
            rules: Vec::new(),
            new_rule_kind: RuleKind::Mullvad,
            error: None,
        }
    }

    pub(super) fn from_group(group: &ExitNodeGroup) -> Self {
        Self {
            original_name: Some(group.name.clone()),
            pinned: group.pinned.clone(),
            rules: group.rules.clone(),
            new_rule_kind: RuleKind::Mullvad,
            error: None,
        }
    }

    pub(super) fn to_group(&self, name: &str) -> ExitNodeGroup {
        ExitNodeGroup {
            name: name.trim().to_owned(),
            pinned: self.pinned.clone(),
            rules: self.rules.clone(),
        }
    }

    pub(super) fn toggle_pin(&mut self, pin: PinnedNode) {
        if let Some(index) = self
            .pinned
            .iter()
            .position(|existing| existing.node_id == pin.node_id)
        {
            self.pinned.remove(index);
        } else {
            self.pinned.push(pin);
        }
    }

    pub(super) fn add_rule(&mut self, country_code: &str, city: &str, tags_raw: &str) {
        let country_code = non_empty_owned(country_code);
        let city = non_empty_owned(city);
        let tags = parse_tags_input(tags_raw);
        let rule = GroupRule {
            kind: self.new_rule_kind,
            country_code,
            city,
            tags,
        };
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct LocationChoice {
    pub name: String,
    pub code: String,
}

/// Search by the displayed place or its code without adding duplicate menu entries.
pub(super) fn locations(
    snapshot: Option<&slipway_core::tailscale::TailnetSnapshot>,
) -> [Vec<LocationChoice>; 2] {
    let mut places = [
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    ];
    for location in snapshot
        .into_iter()
        .flat_map(|s| &s.peers)
        .filter(|p| p.is_exit_node_option)
        .filter_map(|p| p.location.as_ref())
    {
        for (set, (name, code)) in places.iter_mut().zip([
            (&location.country, &location.country_code),
            (&location.city, &location.city_code),
        ]) {
            if let Some(value) = non_empty_owned(name).or_else(|| non_empty_owned(code)) {
                set.insert(LocationChoice {
                    name: value,
                    code: code.trim().to_owned(),
                });
            }
        }
    }
    places.map(|set| set.into_iter().collect())
}

pub(super) fn build_browser_rows(
    peers: &[PeerInfo],
    scope: BrowserScope,
    query: &str,
    country_filter: &str,
    city_filter: &str,
) -> Vec<BrowserRow> {
    let query = query.trim().to_ascii_lowercase();
    let country_filter = country_filter.trim().to_ascii_lowercase();
    let city_filter = city_filter.trim().to_ascii_lowercase();

    let mut shared = Vec::new();
    let mut own: Vec<&PeerInfo> = Vec::new();
    let mut mullvad: Vec<&PeerInfo> = Vec::new();

    for peer in peers {
        if !peer.is_exit_node_option {
            continue;
        }
        if !matches_browser_filters(peer, &query, &country_filter, &city_filter) {
            continue;
        }
        match peer.exit_node_kind {
            ExitNodeKind::Owned if peer.is_sharee_node => shared.push(peer),
            ExitNodeKind::Owned => own.push(peer),
            ExitNodeKind::Mullvad => mullvad.push(peer),
        }
    }

    let mut rows = Vec::new();
    let include_own = matches!(scope, BrowserScope::All | BrowserScope::Own);
    let include_mullvad = matches!(scope, BrowserScope::All | BrowserScope::Mullvad);

    for (title, mut nodes, include) in [
        ("Your exit nodes", own, include_own),
        ("Shared with you", shared, scope == BrowserScope::All),
    ] {
        if !include || nodes.is_empty() {
            continue;
        }
        nodes.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| device_name(a).cmp(device_name(b)))
                .then_with(|| a.id.cmp(&b.id))
        });
        rows.push(BrowserRow::SectionHeader {
            title: title.into(),
            count: nodes.len(),
        });
        for peer in nodes {
            rows.push(BrowserRow::Node {
                peer: Box::new(peer.clone()),
            });
        }
    }

    if include_mullvad && !mullvad.is_empty() {
        if scope == BrowserScope::All {
            rows.push(BrowserRow::SectionHeader {
                title: "Mullvad".into(),
                count: mullvad.len(),
            });
        }
        let mut countries = BTreeMap::<_, BTreeMap<_, Vec<_>>>::new();
        for peer in mullvad {
            let (country, city) = mullvad_location_key(peer);
            countries
                .entry(country)
                .or_default()
                .entry(city)
                .or_default()
                .push(peer);
        }
        for ((name, code), cities) in countries {
            rows.push(BrowserRow::Country {
                name,
                code,
                count: cities.values().map(Vec::len).sum(),
            });
            for (city, mut bucket) in cities {
                bucket.sort_by(|a, b| {
                    let a_priority = a.location.as_ref().map_or(0, |loc| loc.priority);
                    let b_priority = b.location.as_ref().map_or(0, |loc| loc.priority);
                    b.online
                        .cmp(&a.online)
                        .then_with(|| b_priority.cmp(&a_priority))
                        .then_with(|| device_name(a).cmp(device_name(b)))
                        .then_with(|| a.id.cmp(&b.id))
                });

                if !city.is_empty() {
                    rows.push(BrowserRow::City {
                        name: city,
                        count: bucket.len(),
                    });
                }
                for peer in bucket {
                    rows.push(BrowserRow::Node {
                        peer: Box::new(peer.clone()),
                    });
                }
            }
        }
    }
    rows
}

fn matches_browser_filters(
    peer: &PeerInfo,
    query: &str,
    country_filter: &str,
    city_filter: &str,
) -> bool {
    if !country_filter.is_empty() {
        let matches_country = peer.location.as_ref().is_some_and(|loc| {
            loc.country.to_ascii_lowercase().contains(country_filter)
                || loc
                    .country_code
                    .to_ascii_lowercase()
                    .contains(country_filter)
        });
        if !matches_country {
            return false;
        }
    }

    if !city_filter.is_empty() {
        let matches_city = peer.location.as_ref().is_some_and(|loc| {
            loc.city.to_ascii_lowercase().contains(city_filter)
                || loc.city_code.to_ascii_lowercase().contains(city_filter)
        });
        if !matches_city {
            return false;
        }
    }

    if query.is_empty() {
        return true;
    }

    let matches_identity = peer.hostname.to_ascii_lowercase().contains(query)
        || peer.dns_name.to_ascii_lowercase().contains(query)
        || peer
            .tags
            .iter()
            .any(|tag| tag.to_ascii_lowercase().contains(query));
    if matches_identity {
        return true;
    }

    peer.location.as_ref().is_some_and(|loc| {
        loc.country.to_ascii_lowercase().contains(query)
            || loc.country_code.to_ascii_lowercase().contains(query)
            || loc.city.to_ascii_lowercase().contains(query)
            || loc.city_code.to_ascii_lowercase().contains(query)
    })
}

fn mullvad_location_key(peer: &PeerInfo) -> ((String, String), String) {
    let Some(loc) = peer.location.as_ref() else {
        return (("Other".into(), String::new()), String::new());
    };
    let code = loc.country_code.trim().to_owned();
    let name = non_empty_owned(&loc.country).unwrap_or_else(|| "Other".into());
    let city_name = loc.city.trim();
    let city_code = loc.city_code.trim();
    let city_label = if !city_name.is_empty() {
        city_name.to_owned()
    } else {
        city_code.to_owned()
    };
    ((name, code), city_label)
}

pub(super) fn node_subtitle(peer: &PeerInfo) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(location) = peer.location.as_ref().and_then(format_location) {
        parts.push(location);
    }
    if peer.exit_node_kind == ExitNodeKind::Owned {
        if let Some(ip) = peer.tailscale_ips.first() {
            parts.insert(0, ip.to_string());
        }
        if !peer.os.is_empty() {
            parts.push(peer.os.clone());
        }
    }
    if parts.is_empty() && !peer.tags.is_empty() {
        parts.push(peer.tags.join(", "));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn non_empty_owned(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_tags_input(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    for part in raw.split(|ch: char| ch == ',' || ch.is_whitespace()) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}

#[cfg(test)]
pub(super) mod tests {
    use slipway_core::tailscale::GeoLocation;
    use slipway_core::tailscale::NodeId;

    use super::*;

    pub(in crate::ui::exit_nodes_view) fn own_exit(
        id: &str,
        name: &str,
        online: bool,
        sharee: bool,
    ) -> PeerInfo {
        PeerInfo {
            id: NodeId::new(id),
            hostname: name.into(),
            dns_name: format!("{name}.example.ts.net"),
            os: "linux".into(),
            tailscale_ips: Vec::new(),
            tags: vec!["tag:exit".into()],
            online,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: sharee,
            exit_node_kind: ExitNodeKind::Owned,
            location: None,
        }
    }

    pub(in crate::ui::exit_nodes_view) fn mullvad_exit(
        id: &str,
        name: &str,
        country: &str,
        country_code: &str,
        city: &str,
        priority: i32,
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
                country: country.into(),
                country_code: country_code.into(),
                city: city.into(),
                city_code: String::new(),
                priority,
            }),
        }
    }

    #[test]
    fn browser_splits_own_and_mullvad_and_groups_mullvad_by_location() {
        let mut non_exit = own_exit("nLaptop", "laptop", true, false);
        non_exit.is_exit_node_option = false;

        let peers = vec![
            non_exit,
            own_exit("nHomeOff", "cabin", false, false),
            own_exit("nHomeOn", "homelab", true, false),
            own_exit("nSharee", "friend-exit", true, true),
            mullvad_exit(
                "nZrhLow",
                "ch-zrh-wg-002",
                "Switzerland",
                "CH",
                "Zurich",
                50,
                true,
            ),
            mullvad_exit(
                "nZrhHigh",
                "ch-zrh-wg-001",
                "Switzerland",
                "CH",
                "Zurich",
                100,
                true,
            ),
            mullvad_exit(
                "nChi",
                "us-chi-wg-001",
                "United States",
                "US",
                "Chicago",
                90,
                true,
            ),
        ];

        let rows = build_browser_rows(&peers, BrowserScope::All, "", "", "");

        assert!(matches!(
            &rows[0],
            BrowserRow::SectionHeader { title, count: 2 } if title == "Your exit nodes"
        ));
        assert!(matches!(&rows[1], BrowserRow::Node { peer } if peer.id == NodeId::new("nHomeOn")));
        assert!(
            matches!(&rows[2], BrowserRow::Node { peer } if peer.id == NodeId::new("nHomeOff"))
        );
        assert!(
            matches!(&rows[3], BrowserRow::SectionHeader { title, count: 1 } if title=="Shared with you")
        );
        assert!(matches!(&rows[4], BrowserRow::Node { peer } if peer.id == NodeId::new("nSharee")));

        assert!(matches!(
            &rows[5],
            BrowserRow::SectionHeader { title, count: 3 } if title == "Mullvad"
        ));
        assert!(
            matches!(&rows[6],BrowserRow::Country{name,code,count:2} if name=="Switzerland"&&code=="CH")
        );
        assert!(matches!(&rows[7],BrowserRow::City{name,count:2} if name=="Zurich"));
        // Higher priority Mullvad server comes first within a city.
        assert!(
            matches!(&rows[8], BrowserRow::Node { peer } if peer.id == NodeId::new("nZrhHigh"))
        );
        assert!(matches!(&rows[9], BrowserRow::Node { peer } if peer.id == NodeId::new("nZrhLow")));
        assert!(
            matches!(&rows[10],BrowserRow::Country{name,code,count:1} if name=="United States"&&code=="US")
        );
        assert!(matches!(&rows[11],BrowserRow::City{name,count:1} if name=="Chicago"));
        assert!(matches!(&rows[12], BrowserRow::Node { peer } if peer.id == NodeId::new("nChi")));
    }

    #[test]
    fn shared_nodes_only_appear_in_all_and_still_respect_search() {
        let peers = [own_exit("nShared", "friend", false, true)];
        for scope in [BrowserScope::Own, BrowserScope::Mullvad] {
            assert!(build_browser_rows(&peers, scope, "", "", "").is_empty());
        }
        assert!(build_browser_rows(&peers, BrowserScope::All, "elsewhere", "", "").is_empty());
        assert_eq!(
            build_browser_rows(&peers, BrowserScope::All, "friend", "", "").len(),
            2
        );
    }

    #[test]
    fn browser_filters_by_scope_country_city_and_search_query() {
        let peers = vec![
            own_exit("nHome", "homelab", true, false),
            mullvad_exit(
                "nZrh",
                "ch-zrh-wg-001",
                "Switzerland",
                "CH",
                "Zurich",
                100,
                true,
            ),
            mullvad_exit(
                "nGva",
                "ch-gva-wg-001",
                "Switzerland",
                "CH",
                "Geneva",
                100,
                true,
            ),
            mullvad_exit(
                "nChi",
                "us-chi-wg-001",
                "United States",
                "US",
                "Chicago",
                100,
                true,
            ),
        ];

        let own_only = build_browser_rows(&peers, BrowserScope::Own, "", "", "");
        assert_eq!(own_only.len(), 2);

        let swiss_zurich = build_browser_rows(&peers, BrowserScope::Mullvad, "", "ch", "zur");
        let node_ids: Vec<&str> = swiss_zurich
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer } => Some(peer.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(node_ids, ["nZrh"]);

        let by_query = build_browser_rows(&peers, BrowserScope::All, "geneva", "", "");
        let query_ids: Vec<&str> = by_query
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer } => Some(peer.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(query_ids, ["nGva"]);
    }

    #[test]
    fn parse_tags_splits_and_deduplicates_case_insensitively() {
        assert_eq!(
            parse_tags_input("tag:exit, tag:prod  TAG:EXIT , "),
            vec!["tag:exit", "tag:prod"]
        );
    }

    #[test]
    fn group_draft_adds_unique_rules_and_toggles_pins() {
        let mut draft = GroupDraft::new_empty();
        draft.add_rule("ch", "Zurich", "tag:fast");
        draft.add_rule("ch", "Zurich", "tag:fast");
        assert_eq!(draft.rules.len(), 1);

        let pin = PinnedNode::new(NodeId::new("nHome"), "homelab");
        draft.toggle_pin(pin.clone());
        assert_eq!(draft.pinned.len(), 1);
        draft.toggle_pin(pin);
        assert!(draft.pinned.is_empty());
    }
}
