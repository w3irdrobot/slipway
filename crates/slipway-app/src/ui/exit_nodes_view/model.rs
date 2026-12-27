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
        /// Index into the snapshot retained by the virtual list.
        peer_index: usize,
    },
}

#[derive(Clone, Debug)]
pub(super) struct GroupDraft {
    /// `None` when creating a new group; `Some(original_name)` when editing.
    pub(super) original_name: Option<String>,
    pub(super) pinned: Vec<PinnedNode>,
    pub(super) rules: Vec<GroupRule>,
    pub(super) new_rule_kind: RuleKind,
    pub(super) invalid_country: bool,
    pub(super) error: Option<String>,
}

impl GroupDraft {
    pub(super) fn new_empty() -> Self {
        Self {
            original_name: None,
            pinned: Vec::new(),
            rules: Vec::new(),
            new_rule_kind: RuleKind::Mullvad,
            invalid_country: false,
            error: None,
        }
    }

    pub(super) fn from_group(group: &ExitNodeGroup) -> Self {
        Self {
            original_name: Some(group.name.clone()),
            pinned: group.pinned.clone(),
            rules: group.rules.clone(),
            new_rule_kind: RuleKind::Mullvad,
            invalid_country: false,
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

impl LocationChoice {
    pub(super) fn label(&self) -> String {
        if self.code.is_empty() || self.code == self.name {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, self.code)
        }
    }
}

pub(super) fn matching_countries(countries: &[LocationChoice], query: &str) -> Vec<LocationChoice> {
    let query = query.trim().to_lowercase();
    let mut matches: Vec<_> = countries
        .iter()
        .filter(|country| {
            !country.code.is_empty()
                && (country.name.to_lowercase().contains(&query)
                    || country.code.to_lowercase().starts_with(&query))
        })
        .cloned()
        .collect();
    // For "ch", offer Switzerland before Chile.
    matches.sort_by_key(|country| !country.code.eq_ignore_ascii_case(&query));
    matches
}

/// A typed name needs the same code as a selection. Allow manual codes
/// even when there are no exit nodes for that country in this snapshot.
pub(super) fn rule_country_code<'a>(
    input: &'a str,
    countries: impl IntoIterator<Item = &'a LocationChoice>,
) -> Option<&'a str> {
    let input = input.trim();
    if input.is_empty() || (input.len() == 2 && input.bytes().all(|b| b.is_ascii_alphabetic())) {
        return Some(input);
    }
    let name = input.to_lowercase();
    countries
        .into_iter()
        .find(|country| {
            !country.code.is_empty()
                && (country.name.to_lowercase() == name || country.label().to_lowercase() == name)
        })
        .map(|country| country.code.as_str())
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

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ScopeCounts {
    pub all: usize,
    pub own: usize,
    pub mullvad: usize,
}

pub(super) struct Browser {
    pub counts: ScopeCounts,
    pub rows: Vec<BrowserRow>,
}

pub(super) fn build_browser(
    peers: &[PeerInfo],
    scope: BrowserScope,
    query: &str,
    country_filter: &str,
    city_filter: &str,
) -> Browser {
    let query = query.trim().to_ascii_lowercase();
    let country_filter = country_filter.trim().to_ascii_lowercase();
    let city_filter = city_filter.trim().to_ascii_lowercase();

    let mut counts = ScopeCounts::default();
    let mut shared = Vec::new();
    let mut own = Vec::new();
    let mut mullvad = Vec::new();

    // Scope totals include all exit nodes, even when the search hides them.
    for (index, peer) in peers.iter().enumerate() {
        if !peer.is_exit_node_option {
            continue;
        }
        counts.all += 1;
        let section = match peer.exit_node_kind {
            ExitNodeKind::Owned if peer.is_sharee_node => &mut shared,
            ExitNodeKind::Owned => {
                counts.own += 1;
                &mut own
            }
            ExitNodeKind::Mullvad => {
                counts.mullvad += 1;
                &mut mullvad
            }
        };
        if matches_browser_filters(peer, &query, &country_filter, &city_filter) {
            section.push((index, peer));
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
        nodes.sort_by(|(_, a), (_, b)| {
            b.online
                .cmp(&a.online)
                .then_with(|| device_name(a).cmp(device_name(b)))
                .then_with(|| a.id.cmp(&b.id))
        });
        rows.push(BrowserRow::SectionHeader {
            title: title.into(),
            count: nodes.len(),
        });
        for (peer_index, _) in nodes {
            rows.push(BrowserRow::Node { peer_index });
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
        for (index, peer) in mullvad {
            let (country, city) = mullvad_location_key(peer);
            countries
                .entry(country)
                .or_default()
                .entry(city)
                .or_default()
                .push((index, peer));
        }
        for ((name, code), cities) in countries {
            rows.push(BrowserRow::Country {
                name,
                code,
                count: cities.values().map(Vec::len).sum(),
            });
            for (city, mut bucket) in cities {
                bucket.sort_by(|(_, a), (_, b)| {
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
                for (peer_index, _) in bucket {
                    rows.push(BrowserRow::Node { peer_index });
                }
            }
        }
    }
    Browser { counts, rows }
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
            parts.push(crate::state::os_name(peer).to_owned());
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
mod tests {
    use slipway_core::tailscale::NodeId;

    use super::super::tests::{mullvad_exit, own_exit};
    use super::*;

    #[test]
    fn browser_splits_own_and_mullvad_and_groups_mullvad_by_location() {
        use BrowserRow::{City, Country, SectionHeader};

        let mut non_exit = own_exit("nLaptop", "laptop", true, false);
        non_exit.is_exit_node_option = false;

        let peers = vec![
            non_exit,
            own_exit("nHomeOff", "cabin", false, false),
            own_exit("nHomeOn", "homelab", true, false),
            own_exit("nSharee", "friend-exit", true, true),
            mullvad_exit(
                "nZrhLow",
                "ch-zrh-wg-001",
                "Switzerland",
                "CH",
                "Zurich",
                50,
                true,
            ),
            mullvad_exit(
                "nZrhHigh",
                "ch-zrh-wg-002",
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

        let browser = build_browser(&peers, BrowserScope::All, "", "", "");
        let node = |id: &str| BrowserRow::Node {
            peer_index: peers
                .iter()
                .position(|peer| peer.id.as_str() == id)
                .unwrap(),
        };

        assert_eq!(
            browser.rows,
            [
                SectionHeader {
                    title: "Your exit nodes".into(),
                    count: 2
                },
                node("nHomeOn"),
                node("nHomeOff"),
                SectionHeader {
                    title: "Shared with you".into(),
                    count: 1
                },
                node("nSharee"),
                SectionHeader {
                    title: "Mullvad".into(),
                    count: 3
                },
                Country {
                    name: "Switzerland".into(),
                    code: "CH".into(),
                    count: 2
                },
                City {
                    name: "Zurich".into(),
                    count: 2
                },
                node("nZrhHigh"),
                node("nZrhLow"),
                Country {
                    name: "United States".into(),
                    code: "US".into(),
                    count: 1
                },
                City {
                    name: "Chicago".into(),
                    count: 1
                },
                node("nChi"),
            ]
        );
    }

    #[test]
    fn scope_counts_include_hidden_nodes_and_count_shared_only_in_all() {
        let mut laptop = own_exit("laptop", "laptop", true, false);
        laptop.is_exit_node_option = false;
        let peers = [
            laptop,
            own_exit("home", "home", true, false),
            own_exit("shared", "friend", true, true),
            mullvad_exit("zrh", "ch-zrh", "Switzerland", "CH", "Zurich", 50, true),
        ];
        let browser = build_browser(&peers, BrowserScope::Own, "missing", "", "");

        assert!(browser.rows.is_empty());
        assert_eq!(
            browser.counts,
            ScopeCounts {
                all: 3,
                own: 1,
                mullvad: 1
            }
        );
    }

    #[test]
    fn shared_nodes_only_appear_in_all_and_still_respect_search() {
        let peers = [own_exit("nShared", "friend", false, true)];
        for scope in [BrowserScope::Own, BrowserScope::Mullvad] {
            assert!(build_browser(&peers, scope, "", "", "").rows.is_empty());
        }
        assert!(
            build_browser(&peers, BrowserScope::All, "elsewhere", "", "")
                .rows
                .is_empty()
        );
        assert_eq!(
            build_browser(&peers, BrowserScope::All, "friend", "", "")
                .rows
                .len(),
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

        let own_only = build_browser(&peers, BrowserScope::Own, "", "", "").rows;
        assert_eq!(own_only.len(), 2);

        let swiss_zurich = build_browser(&peers, BrowserScope::Mullvad, "", "ch", "zur").rows;
        let node_ids: Vec<&str> = swiss_zurich
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer_index } => Some(peers[*peer_index].id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(node_ids, ["nZrh"]);

        let by_query = build_browser(&peers, BrowserScope::All, "geneva", "", "").rows;
        let query_ids: Vec<&str> = by_query
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer_index } => Some(peers[*peer_index].id.as_str()),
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
    fn rule_country_accepts_names_manual_codes_and_blank_but_not_partial_names() {
        let countries = [LocationChoice {
            name: "Switzerland".into(),
            code: "CH".into(),
        }];
        assert_eq!(rule_country_code(" switzerland ", &countries), Some("CH"));
        assert_eq!(
            rule_country_code(" Switzerland (CH) ", &countries),
            Some("CH")
        );
        assert_eq!(rule_country_code("Switzerland (CL)", &countries), None);
        assert_eq!(rule_country_code("Switz", &countries), None);
        assert_eq!(rule_country_code(" us ", &[]), Some("us"));
        assert_eq!(rule_country_code(" ", &[]), Some(""));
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
