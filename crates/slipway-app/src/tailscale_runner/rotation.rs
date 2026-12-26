//! Serialize scheduled, tray, UI and IPC switches with manual LocalAPI writes.

use std::path::PathBuf;

use super::{
    Controller, Desktop, LocalUser, SlipwayConfig, TailscaleClient, Timestamp, UnixLocalApiClient,
    Url, open_browser, state_store,
};
use crate::notifier::{self, Notifier};
use crate::state::device_name;
use slipway_core::config::RotationStrategy;
use slipway_core::rotation::{self, RotationOutcome};
use slipway_core::tailscale::BackendState;

pub fn standalone() -> Result<(), String> {
    let settings = slipway_core::config::default_config_path()
        .and_then(|path| slipway_core::config::load(&path))
        .map_err(|err| err.to_string())?;
    let mut controller = Controller::new(
        UnixLocalApiClient::from_env(),
        LocalUser::current(),
        open_browser,
        settings.allow_lan_access.then_some(true),
    );
    controller.initialize_rotation(settings, state_store::default_path());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?
        .block_on(controller.rotate(&Desktop))
        .map(|_| ())
}

impl<C, B> Controller<C, B>
where
    C: TailscaleClient,
    B: FnMut(&Url) -> std::io::Result<()>,
{
    pub(super) fn initialize_rotation(
        &mut self,
        settings: SlipwayConfig,
        path: slipway_core::Result<PathBuf>,
    ) {
        self.settings = settings;
        self.state.rotation_enabled = self.settings.rotation.enabled;
        let loaded = path.and_then(|path| state_store::load(&path).map(|state| (state, path)));
        match loaded {
            Ok((state, path)) => {
                self.state_path = Some(path);
                self.state.rotation = state;
                if self
                    .state
                    .rotation
                    .scheduled_from
                    .or(self.state.rotation.last_rotated_at)
                    .is_some()
                {
                    self.reset_schedule();
                } else {
                    self.restart_interval();
                }
            }
            Err(err) => {
                self.state.rotation.last_failed = true;
                self.state.rotation.last_status =
                    Some(format!("Cannot load rotation state: {err}"));
                self.state.rotation.paused = true;
            }
        }
    }

    pub(super) fn rotation_due(&mut self, wall: Timestamp, mono: std::time::Instant) -> bool {
        let connected = self
            .state
            .snapshot()
            .is_some_and(|snapshot| snapshot.backend_state == BackendState::Running);
        self.scheduler.due(wall, mono, connected)
    }

    pub(super) fn restart_interval(&mut self) {
        self.state.rotation.scheduled_from = Some(Timestamp::now());
        self.reset_schedule();
        if self.scheduler.next().is_some()
            && let Err(error) = self.save_rotation()
        {
            self.state.rotation.last_failed = true;
            self.state.rotation.last_status = Some(error);
        }
    }

    fn reset_schedule(&mut self) {
        let result = self.scheduler.reset(
            &self.settings.rotation,
            &self.state.rotation,
            Timestamp::now(),
        );
        match result {
            Ok(()) => self.clear_schedule_error(),
            Err(error) => {
                self.state.rotation.last_failed = true;
                self.state.rotation.last_status = Some(error.clone());
                self.schedule_error = Some(error);
            }
        }
        self.state.next_rotation = self.scheduler.next();
    }

    /// Drops the warning a bad schedule left behind, unless something newer,
    /// such as a failed state save, has replaced it.
    fn clear_schedule_error(&mut self) {
        let Some(error) = self.schedule_error.take() else {
            return;
        };
        let still_shown = self.state.rotation.last_status.as_ref() == Some(&error);
        if still_shown {
            self.state.rotation.last_failed = false;
            self.state.rotation.last_status = None;
        }
    }

    fn save_rotation(&self) -> Result<(), String> {
        let path = self
            .state_path
            .as_ref()
            .ok_or("Cannot write rotation state. Check state.toml.")?;
        state_store::save(path, &self.state.rotation)
            .map_err(|err| format!("Cannot save rotation state: {err}"))
    }

    pub(super) fn set_paused(&mut self, paused: bool) -> bool {
        self.state.rotation.paused = paused;
        if !paused {
            self.state.rotation.scheduled_from = Some(Timestamp::now());
        }
        if let Err(err) = self.save_rotation() {
            self.state.rotation.paused = true;
            self.state.rotation.last_failed = true;
            self.state.rotation.last_status = Some(err);
            self.state.problem = Some("Could not save rotation state. Check Rotation & Settings.");
            self.reset_schedule();
            return false;
        }
        self.reset_schedule();
        true
    }

    pub(super) async fn rotate(&mut self, sink: &impl Notifier) -> Result<String, String> {
        let result = self.switch_candidate().await;
        let message = match &result {
            Ok(message) | Err(message) => message.clone(),
        };
        self.state.rotation.last_failed = result.is_err();
        self.state.rotation.last_status = Some(message.clone());
        // Advance past a failed tick as well, without claiming a successful switch.
        self.state.rotation.scheduled_from = Some(Timestamp::now());
        let result = match self.save_rotation() {
            Ok(()) => result,
            Err(error) => {
                let warning = format!("{message} {error}");
                self.state.rotation.last_failed = true;
                self.state.rotation.last_status = Some(warning.clone());
                Err(warning)
            }
        };
        self.reset_schedule();
        notifier::report(sink, &self.settings.notifications, &result).await;
        result
    }

    async fn switch_candidate(&mut self) -> Result<String, String> {
        if !self.settings_valid {
            return Err("Fix config.toml and reload before rotating.".into());
        }
        if self.state_path.is_none() {
            return Err("Cannot read rotation state. Check state.toml.".into());
        }
        self.state.problem = None;
        self.refresh().await;
        let snapshot = self.state.snapshot().ok_or("Tailscale is unavailable.")?;
        let outcome = rotation::select(
            &self.settings,
            &self.state.rotation,
            snapshot,
            self.state.exit_node_id.as_ref(),
        );
        let (id, next_index) = match outcome {
            RotationOutcome::SkippedNoOnlineCandidates => {
                return Err(
                    "No online exit nodes in the selected group. Kept the current exit node."
                        .into(),
                );
            }
            RotationOutcome::SkippedDisconnected => {
                return Err("Tailscale is disconnected. Rotation skipped.".into());
            }
            RotationOutcome::Selected { id, next_index } => (id, next_index),
        };
        let name = snapshot
            .peers
            .iter()
            .find(|peer| peer.id == id)
            .map_or(id.as_str(), device_name)
            .to_owned();
        if !self.state.allows_exit_node_switch() {
            return Err("Check Tailscale operator access and connection status.".into());
        }
        let desired = self.desired_allow_lan_access();
        let switched = self.select_exit_node_preserving_lan(&id, desired).await;
        if let Err(reason) = switched {
            // Prefer the more specific problem, such as a timeout, when there is one.
            return Err(self.state.problem.unwrap_or(reason).into());
        }
        if self.state.exit_node_id.as_ref() != Some(&id) {
            return Err("Tailscale did not confirm the exit node switch.".into());
        }
        self.state.rotation.last_rotated_at = Some(Timestamp::now());
        self.state.rotation.last_node_id = Some(id.clone());
        if self.settings.rotation.strategy == RotationStrategy::RoundRobin {
            self.state.rotation.round_robin_index = next_index;
        }
        Ok(format!("Switched to {name}"))
    }
}
