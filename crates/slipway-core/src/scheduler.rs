//! Tokio sleeps on a monotonic clock that stops during suspend on Linux.
//! Sample wall time while armed so a missed deadline doesn't wait for the
//! remaining pre-suspend timeout.

use std::time::{Duration, Instant};

pub const SETTLE_DELAY: Duration = Duration::from_secs(5);

use crate::config::RotationConfig;
use crate::rotation::Schedule;
use crate::state_store::RotationState;
use jiff::Timestamp;

#[derive(Default)]
pub struct Scheduler {
    next: Option<Timestamp>,
    sample: Option<(Timestamp, Instant)>,
    settling: Option<Instant>,
}

impl Scheduler {
    pub fn reset(
        &mut self,
        config: &RotationConfig,
        state: &RotationState,
        now: Timestamp,
    ) -> Result<(), String> {
        *self = Self::default();
        if config.enabled && !state.paused {
            let schedule = Schedule::parse(config)?;
            let anchor = state
                .scheduled_from
                .or(state.last_rotated_at)
                .filter(|last| *last <= now)
                .unwrap_or(now);
            self.next = Some(schedule.next(anchor)?);
        }
        Ok(())
    }

    pub fn next(&self) -> Option<Timestamp> {
        self.next
    }

    pub fn due(&mut self, wall: Timestamp, mono: Instant, connected: bool) -> bool {
        let Some(deadline) = self.next else {
            return false;
        };
        let previous = self.sample.replace((wall, mono));
        if wall < deadline {
            self.settling = None;
            return false;
        }
        let jumped = previous.is_none_or(|(then, instant)| {
            let elapsed = mono.saturating_duration_since(instant);
            wall.duration_since(then).as_secs_f64() > elapsed.as_secs_f64() + 1.0
        });
        if jumped || !connected {
            self.settling = Some(mono + SETTLE_DELAY);
        }
        if !connected || self.settling.is_some_and(|until| mono < until) {
            return false;
        }
        *self = Self::default();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> RotationConfig {
        RotationConfig {
            enabled: true,
            interval: Some("15m".into()),
            ..Default::default()
        }
    }

    #[test]
    fn normal_tick_runs_on_time_and_pausing_cancels_the_next_tick() {
        let mut timer = Scheduler::default();
        let wall = Timestamp::UNIX_EPOCH;
        let mono = Instant::now();
        let mut state = RotationState::default();
        timer.reset(&enabled(), &state, wall).unwrap();
        assert!(!timer.due(wall, mono, true));
        let interval = Duration::from_secs(900);
        assert!(timer.due(wall + interval, mono + interval, true));
        state.paused = true;
        timer.reset(&enabled(), &state, wall).unwrap();
        assert!(!timer.due(wall + interval, mono + interval, true));
    }

    #[test]
    fn missed_ticks_coalesce_after_wake() {
        let mut timer = Scheduler::default();
        let wall = Timestamp::UNIX_EPOCH;
        let mono = Instant::now();
        timer
            .reset(&enabled(), &RotationState::default(), wall)
            .unwrap();
        assert!(!timer.due(wall, mono, true));
        let wake = wall + Duration::from_secs(7200);
        assert!(!timer.due(wake, mono, true));
        assert!(!timer.due(
            wake + Duration::from_secs(4),
            mono + Duration::from_secs(4),
            true
        ));
        assert!(timer.due(wake + SETTLE_DELAY, mono + SETTLE_DELAY, true));
        assert!(!timer.due(wake + SETTLE_DELAY, mono + SETTLE_DELAY, true));
    }

    #[test]
    fn missed_restart_waits_for_connection_and_settles_once() {
        let mut timer = Scheduler::default();
        let state = RotationState {
            last_rotated_at: Some(Timestamp::UNIX_EPOCH),
            ..Default::default()
        };
        let now = Timestamp::UNIX_EPOCH + Duration::from_secs(3600);
        let mono = Instant::now();
        timer.reset(&enabled(), &state, now).unwrap();
        assert!(!timer.due(now, mono, false));
        assert!(!timer.due(now, mono, true));
        assert!(timer.due(now + SETTLE_DELAY, mono + SETTLE_DELAY, true));
        assert!(!timer.due(now + SETTLE_DELAY, mono + SETTLE_DELAY, true));
    }
}
