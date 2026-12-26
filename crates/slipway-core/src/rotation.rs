//! Local schedules and group selection shared by the GUI and CLI.

use std::time::Duration;

use croner::Cron;
use jiff::{Timestamp, tz::TimeZone};

use crate::config::{RotationConfig, RotationStrategy, SlipwayConfig};
use crate::groups::{ExitNodeGroup, GroupRule};
use crate::state_store::RotationState;
use crate::tailscale::{BackendState, NodeId, TailnetSnapshot};

pub enum Schedule {
    Interval(Duration),
    Cron(Box<Cron>),
}

impl Schedule {
    pub fn parse(config: &RotationConfig) -> Result<Self, String> {
        match (&config.interval, &config.cron) {
            (Some(value), None) => {
                let duration = value
                    .trim()
                    .parse::<jiff::SignedDuration>()
                    .ok()
                    .and_then(|duration| Duration::try_from(duration).ok())
                    .filter(|duration| duration.as_secs() > 0)
                    .ok_or("Use a positive interval of at least one second, like 15m or 2h.")?;
                Ok(Self::Interval(duration))
            }
            (None, Some(value)) if value.split_whitespace().count() == 5 => value
                .parse::<Cron>()
                .map(Box::new)
                .map(Self::Cron)
                .map_err(|error| format!("Invalid cron schedule: {error}")),
            (None, Some(_)) => Err("Use five cron fields: minute hour day month weekday.".into()),
            _ => Err("Set either an interval or a five-field cron schedule.".into()),
        }
    }

    pub fn next(&self, after: Timestamp) -> Result<Timestamp, String> {
        match self {
            Self::Interval(duration) => after
                .checked_add(*duration)
                .map_err(|_| "Interval is too long.".into()),
            Self::Cron(cron) => {
                let local = after.to_zoned_datetime(TimeZone::system());
                cron.find_next_occurrence(&local, false)
                    .map(|next| next.timestamp())
                    .map_err(|error| format!("No upcoming cron match: {error}"))
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RotationOutcome {
    Selected { id: NodeId, next_index: usize },
    SkippedNoOnlineCandidates,
    SkippedDisconnected,
}

pub fn select(
    config: &SlipwayConfig,
    state: &RotationState,
    snapshot: &TailnetSnapshot,
    current: Option<&NodeId>,
) -> RotationOutcome {
    if snapshot.backend_state != BackendState::Running {
        return RotationOutcome::SkippedDisconnected;
    }
    let all = ExitNodeGroup {
        name: String::new(),
        pinned: vec![],
        rules: vec![GroupRule::default()],
    };
    let group = match &config.rotation.group {
        None => &all,
        Some(name) => {
            let Some(group) = config
                .exit_node_groups
                .iter()
                .find(|group| group.name.trim().eq_ignore_ascii_case(name.trim()))
            else {
                return RotationOutcome::SkippedNoOnlineCandidates;
            };
            group
        }
    };
    let mut candidates: Vec<_> = group
        .resolve(snapshot)
        .online
        .into_iter()
        .filter(|peer| !peer.id.as_str().is_empty())
        .map(|peer| peer.id)
        .collect();
    if candidates.is_empty() {
        return RotationOutcome::SkippedNoOnlineCandidates;
    }
    let active = snapshot
        .exit_node
        .as_ref()
        .map(|node| &node.id)
        .or(current)
        .or_else(|| {
            snapshot
                .peers
                .iter()
                .find(|peer| peer.is_active_exit_node)
                .map(|peer| &peer.id)
        });
    let index = match config.rotation.strategy {
        RotationStrategy::Random => {
            if candidates.len() > 1 {
                candidates.retain(|id| Some(id) != active);
            }
            fastrand::usize(..candidates.len())
        }
        RotationStrategy::RoundRobin => {
            candidates.sort();
            let previous = active.or(state.last_node_id.as_ref());
            let start = previous.map_or(state.round_robin_index, |id| {
                candidates.partition_point(|node| node <= id)
            });
            start % candidates.len()
        }
    };
    RotationOutcome::Selected {
        id: candidates.swap_remove(index),
        next_index: index + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::tests::{owned_peer, snapshot_with};

    #[test]
    fn random_avoids_the_active_node_even_if_prefs_are_missing() {
        let mut active = owned_peer("a", "active", true, true);
        active.is_active_exit_node = true;
        let snapshot = snapshot_with(vec![active, owned_peer("b", "other", true, true)]);
        let outcome = select(
            &SlipwayConfig::default(),
            &RotationState::default(),
            &snapshot,
            None,
        );
        assert!(matches!(outcome,RotationOutcome::Selected{id,..} if id.as_str()=="b"));
    }

    #[test]
    fn round_robin_orders_by_id_and_wraps_past_offline_nodes() {
        let snapshot = snapshot_with(vec![
            owned_peer("c", "first", true, true),
            owned_peer("a", "next", true, true),
            owned_peer("b", "offline", false, true),
        ]);
        let mut config = SlipwayConfig::default();
        config.rotation.strategy = RotationStrategy::RoundRobin;
        let state = RotationState::default();
        let a = NodeId::new("a");
        let c = NodeId::new("c");
        assert_eq!(
            select(&config, &state, &snapshot, Some(&a)),
            RotationOutcome::Selected {
                id: c.clone(),
                next_index: 2
            }
        );
        assert_eq!(
            select(&config, &state, &snapshot, Some(&c)),
            RotationOutcome::Selected {
                id: a,
                next_index: 1
            }
        );
    }

    #[test]
    fn empty_target_never_falls_back_to_all_nodes() {
        let snapshot = snapshot_with(vec![owned_peer("a", "first", true, true)]);
        let mut config = SlipwayConfig::default();
        config.rotation.group = Some("Private".into());
        config.exit_node_groups.push(ExitNodeGroup {
            name: "Private".into(),
            pinned: vec![],
            rules: vec![],
        });
        assert_eq!(
            select(&config, &RotationState::default(), &snapshot, None),
            RotationOutcome::SkippedNoOnlineCandidates
        );
    }

    #[test]
    fn disconnected_snapshot_skips_even_when_peers_are_still_listed() {
        let mut snapshot = snapshot_with(vec![owned_peer("n", "node", true, true)]);
        snapshot.backend_state = BackendState::Stopped;
        assert_eq!(
            select(
                &SlipwayConfig::default(),
                &RotationState::default(),
                &snapshot,
                None
            ),
            RotationOutcome::SkippedDisconnected
        );
    }

    #[test]
    fn interval_is_elapsed_time() {
        let config = RotationConfig {
            interval: Some("15m".into()),
            ..Default::default()
        };
        let schedule = Schedule::parse(&config).unwrap();
        let start = Timestamp::UNIX_EPOCH;
        assert_eq!(schedule.next(start).unwrap().as_second(), 900);
    }

    #[test]
    fn cron_advances_to_next_matching_local_minute() {
        let config = RotationConfig {
            cron: Some("*/15 8-10 * * MON-FRI".into()),
            ..Default::default()
        };
        let schedule = Schedule::parse(&config).unwrap();
        let start = "2026-12-25T10:45:00"
            .parse::<jiff::civil::DateTime>()
            .unwrap()
            .to_zoned_datetime(TimeZone::system())
            .unwrap();
        let next = schedule.next(start.timestamp()).unwrap();
        assert_eq!(
            next.to_zoned_datetime(TimeZone::system())
                .datetime()
                .to_string(),
            "2026-12-28T08:00:00"
        );
    }

    #[test]
    fn invalid_schedules_explain_the_format() {
        let mut config = RotationConfig {
            interval: Some("0m".into()),
            ..Default::default()
        };
        assert!(Schedule::parse(&config).err().unwrap().contains("positive"));
        config.interval = None;
        config.cron = Some("0 12 * *".into());
        assert!(Schedule::parse(&config).err().unwrap().contains("five"));
        config.cron = Some("65 12 * * *".into());
        assert!(Schedule::parse(&config).err().unwrap().contains("cron"));
    }
}
