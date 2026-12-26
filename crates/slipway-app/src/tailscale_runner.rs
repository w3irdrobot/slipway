//! Runs the LocalAPI client on Tokio and publishes the latest state to GPUI.

pub(crate) mod rotation;

use std::future::{Future, pending};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use futures_util::StreamExt as _;
use jiff::Timestamp;
use slipway_core::scheduler::Scheduler;
use slipway_core::tailscale::{
    IpnEvent, LocalUser, NodeId, PrefsSnapshot, TailscaleClient, TailscaleError,
    UnixLocalApiClient, check_operator_access,
};
use slipway_core::{config::SlipwayConfig, ipc, state_store};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use url::Url;

use crate::notifier::Desktop;
use crate::state::{Action, Daemon, TailnetState, validate_auth_url};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_RETRY: Duration = Duration::from_secs(2);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_URL_MISSING: &str = "Tailscale did not send a sign-in link. Try signing in again.";
const WATCH_UPDATE_MISSED: &str = "Missed a Tailscale update. Refreshing status.";
const NO_SUGGESTED_EXIT_NODE: &str = "Tailscale could not suggest an exit node right now.";
const EXIT_NODE_SWITCH_FAILED: &str = "Tailscale could not switch exit nodes. Try again.";
const LAN_ACCESS_RESTORE_FAILED: &str =
    "Switched exit nodes, but could not restore Allow LAN Access.";

pub fn start(
    actions: Receiver<Action>,
    settings: &crate::config_store::ConfigStore,
    listener: std::os::unix::net::UnixListener,
    commands: async_channel::Sender<crate::tray::TrayCommand>,
) -> std::io::Result<watch::Receiver<TailnetState>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let initial_allow_lan = settings.initial_allow_lan_access();
    let valid = settings.can_save();
    let settings = settings.config().clone();
    let (updates, state) = watch::channel(TailnetState::default());
    std::thread::Builder::new()
        .name("slipway-tailscale".into())
        .spawn(move || {
            let mut controller = Controller::new(
                UnixLocalApiClient::from_env(),
                LocalUser::current(),
                open_browser,
                initial_allow_lan,
            );
            controller.initialize_rotation(settings, state_store::default_path());
            controller.settings_valid = valid;
            runtime.block_on(async {
                let (requests, received) = async_channel::bounded(4);
                tokio::spawn(serve(listener, commands, requests));
                controller.run(actions, updates, received).await
            });
        })?;
    Ok(state)
}

async fn serve(
    listener: std::os::unix::net::UnixListener,
    commands: async_channel::Sender<crate::tray::TrayCommand>,
    requests: async_channel::Sender<ipc::Request>,
) {
    let listener = match tokio::net::UnixListener::from_std(listener) {
        Ok(listener) => listener,
        Err(err) => {
            log::error!("IPC unavailable: {err}");
            return;
        }
    };
    loop {
        match ipc::Request::accept(&listener).await {
            Ok(request) if request.command == ipc::Command::OpenWindow => {
                let opened = commands
                    .try_send(crate::tray::TrayCommand::OpenWindow)
                    .is_ok();
                let _ = request.reply(opened).await;
            }
            Ok(request) => {
                if requests.send(request).await.is_err() {
                    break;
                }
            }
            Err(err) => log::warn!("IPC request failed: {err}"),
        }
    }
}

struct Controller<C, B> {
    settings: SlipwayConfig,
    settings_valid: bool,
    scheduler: Scheduler,
    /// The schedule error last put in rotation status, so a valid schedule
    /// can clear it.
    schedule_error: Option<String>,
    state_path: Option<std::path::PathBuf>,
    client: C,
    user: LocalUser,
    browser: B,
    state: TailnetState,
    prefs: Option<PrefsSnapshot>,
    preferred_allow_lan_access: Option<bool>,
    write_denied: bool,
    retry_at: Option<Instant>,
    login_deadline: Option<Instant>,
}

impl<C, B> Controller<C, B>
where
    C: TailscaleClient,
    B: FnMut(&Url) -> std::io::Result<()>,
{
    fn new(client: C, user: LocalUser, browser: B, initial_allow_lan_access: Option<bool>) -> Self {
        Self {
            settings: SlipwayConfig::default(),
            settings_valid: true,
            scheduler: Scheduler::default(),
            schedule_error: None,
            state_path: None,
            client,
            user,
            browser,
            state: TailnetState::default(),
            prefs: None,
            preferred_allow_lan_access: initial_allow_lan_access,
            write_denied: false,
            retry_at: None,
            login_deadline: None,
        }
    }

    async fn run(
        &mut self,
        actions: Receiver<Action>,
        updates: watch::Sender<TailnetState>,
        requests: Receiver<ipc::Request>,
    ) {
        let mut events = self.client.watch_ipn_bus();
        updates.send_replace(self.state.clone());
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                Ok(request) = requests.recv() => {
                    let success = self.rotate(&Desktop).await.is_ok();
                    let _ = request.reply(success).await;
                }
                _ = clock.tick(), if self.scheduler.next().is_some() => {
                    let wall = Timestamp::now();
                    let mono = std::time::Instant::now();
                    if self.rotation_due(wall, mono) {
                        let _ = self.rotate(&Desktop).await;
                    }
                }
                _ = updates.closed() => break,
                event = events.next() => match event {
                    Some(Ok(event)) => self.on_event(event).await,
                    Some(Err(error)) => self.on_watch_error(&error),
                    None => {
                        self.unavailable();
                        updates.send_replace(self.state.clone());
                        break;
                    }
                },
                action = actions.recv() => match action {
                    Ok(action) => self.on_action(action).await,
                    Err(_) => break,
                },
                _ = wait_until(self.retry_at) => self.refresh().await,
                _ = wait_until(self.login_deadline) => {
                    self.finish_login();
                    self.state.problem = Some(LOGIN_URL_MISSING);
                }
            }

            updates.send_if_modified(|state| {
                if *state == self.state {
                    return false;
                }
                *state = self.state.clone();
                true
            });
        }
    }

    fn on_watch_error(&mut self, error: &TailscaleError) {
        match error {
            TailscaleError::DaemonUnavailable { .. } | TailscaleError::Transport { .. } => {
                self.unavailable();
                self.retry_at = None;
            }
            _ => {
                self.state.problem.get_or_insert(WATCH_UPDATE_MISSED);
                self.retry_at
                    .get_or_insert_with(|| Instant::now() + REFRESH_RETRY);
            }
        }
    }

    async fn on_event(&mut self, event: IpnEvent) {
        if self.state.login_pending {
            if let Some(url) = &event.browse_to_url {
                self.handoff_login(url);
            } else if event.login_finished {
                self.finish_login();
            } else if event.error_message.is_some() {
                self.finish_login();
                self.state.problem = Some("Tailscale could not finish signing in.");
            }
        }

        if self.state.snapshot().is_none()
            || event.state.is_some()
            || event.peers_changed
            || event.prefs.is_some()
            || event.login_finished
        {
            self.refresh().await;
        }
    }

    async fn refresh(&mut self) {
        let (status, prefs) =
            tokio::join!(request(self.client.status()), request(self.client.prefs()));
        self.retry_at = None;
        if status.is_err() || prefs.is_err() {
            self.retry_at = Some(Instant::now() + REFRESH_RETRY);
        }

        let Ok(snapshot) = status else {
            self.unavailable();
            return;
        };
        self.state.daemon = Daemon::Ready(Arc::new(snapshot));
        match prefs {
            Ok(prefs) => {
                self.apply_prefs(prefs);
                if self.state.problem == Some(WATCH_UPDATE_MISSED) {
                    self.state.problem = None;
                }
            }
            Err(error) => {
                self.state.want_running = None;
                self.state.exit_node_id = None;
                self.state.allow_lan_access = None;
                self.state.operator_required |=
                    matches!(error, Some(TailscaleError::OperatorRequired { .. }));
            }
        }
    }

    fn apply_prefs(&mut self, prefs: PrefsSnapshot) {
        if let Some(previous) = &self.prefs {
            if previous.operator_user != prefs.operator_user {
                self.write_denied = false;
            }
            let clearing_exit = previous.exit_node_id.is_some() && prefs.exit_node_id.is_none();
            if previous.allow_lan_access != prefs.allow_lan_access
                && (!clearing_exit || prefs.allow_lan_access)
            {
                self.preferred_allow_lan_access = Some(prefs.allow_lan_access);
            }
        } else if prefs.allow_lan_access || prefs.exit_node_id.is_some() {
            // Clearing an exit node can clear LAN access as a side effect.
            // With a selected node, live prefs win even on the first read.
            self.preferred_allow_lan_access = Some(prefs.allow_lan_access);
        }

        self.state.confirmed_lan_preference = self.preferred_allow_lan_access;
        self.state.want_running = Some(prefs.want_running);
        self.state.exit_node_id = prefs.exit_node_id.clone();
        self.state.allow_lan_access = Some(prefs.allow_lan_access);
        self.state.operator_required =
            self.write_denied || check_operator_access(&prefs, &self.user).is_err();
        self.prefs = Some(prefs);
    }

    fn desired_allow_lan_access(&self) -> Option<bool> {
        self.preferred_allow_lan_access
            .or_else(|| self.prefs.as_ref().map(|prefs| prefs.allow_lan_access))
    }

    async fn on_action(&mut self, action: Action) {
        if !self.state.allows(&action) {
            return;
        }

        if matches!(
            action,
            Action::SetExitNode(_) | Action::ClearExitNode | Action::UseSuggestedExitNode
        ) && self.settings.rotation.enabled
            && !self.set_paused(true)
        {
            return;
        }
        self.state.problem = None;
        match action {
            Action::Settings(settings) => {
                let changed = self.settings.rotation != settings.rotation;
                self.settings = *settings;
                self.state.rotation_enabled = self.settings.rotation.enabled;
                self.settings_valid = true;
                if changed {
                    self.restart_interval();
                }
            }
            Action::RotateNow => {
                let _ = self.rotate(&Desktop).await;
            }
            Action::PauseRotation(paused) => {
                self.set_paused(paused);
            }
            Action::Connect => {
                self.apply_prefs_write(request(self.client.connect()).await)
                    .await
            }
            Action::Disconnect => {
                self.apply_prefs_write(request(self.client.disconnect()).await)
                    .await
            }
            Action::SignIn => self.start_login().await,
            Action::SetExitNode(node_id) => {
                let desired_lan = self.desired_allow_lan_access();
                // A failure is already reflected in `self.state`.
                let _ = self
                    .select_exit_node_preserving_lan(&node_id, desired_lan)
                    .await;
            }
            Action::ClearExitNode => {
                if let Some(allow) = self.desired_allow_lan_access() {
                    self.preferred_allow_lan_access = Some(allow);
                }
                self.apply_prefs_write(request(self.client.clear_exit_node()).await)
                    .await;
            }
            Action::UseSuggestedExitNode => {
                let desired_lan = self.desired_allow_lan_access();
                match request(self.client.suggest_exit_node()).await {
                    Ok(suggestion) if suggestion.id.as_str().is_empty() => {
                        self.state.problem = Some(NO_SUGGESTED_EXIT_NODE);
                    }
                    Ok(suggestion) => {
                        let _ = self
                            .select_exit_node_preserving_lan(&suggestion.id, desired_lan)
                            .await;
                    }
                    Err(error) => self.handle_write_error(error, NO_SUGGESTED_EXIT_NODE),
                }
            }
            Action::SetAllowLanAccess(allow) => {
                match request(self.client.set_allow_lan_access(allow)).await {
                    Ok(prefs) => {
                        self.preferred_allow_lan_access = Some(prefs.allow_lan_access);
                        self.apply_prefs(prefs);
                        self.refresh().await;
                    }
                    Err(error) => self.handle_write_error(
                        error,
                        "Tailscale could not update LAN access. Try again.",
                    ),
                }
            }
        }
    }

    /// Returns the user-facing reason when either write fails, including an
    /// operator refusal that leaves `problem` unset.
    async fn select_exit_node_preserving_lan(
        &mut self,
        node_id: &NodeId,
        desired_lan: Option<bool>,
    ) -> Result<(), &'static str> {
        let result = request(self.client.set_exit_node(node_id)).await;
        let prefs = match result {
            Ok(prefs) => prefs,
            Err(error) => {
                self.handle_write_error(error, EXIT_NODE_SWITCH_FAILED);
                return Err(EXIT_NODE_SWITCH_FAILED);
            }
        };
        let mut outcome = Ok(());
        if let Some(desired) = desired_lan.filter(|&desired| prefs.allow_lan_access != desired) {
            match request(self.client.set_allow_lan_access(desired)).await {
                Ok(updated) => self.apply_prefs(updated),
                Err(error) => {
                    self.apply_prefs(prefs);
                    self.handle_write_error(error, LAN_ACCESS_RESTORE_FAILED);
                    outcome = Err(LAN_ACCESS_RESTORE_FAILED);
                }
            }
        } else {
            self.apply_prefs(prefs);
        }
        self.refresh().await;
        outcome
    }

    async fn apply_prefs_write(&mut self, result: Result<PrefsSnapshot, Option<TailscaleError>>) {
        match result {
            Ok(prefs) => {
                self.apply_prefs(prefs);
                self.refresh().await;
            }
            Err(error) => self.handle_write_error(
                error,
                "Tailscale could not complete the request. Try again.",
            ),
        }
    }

    async fn start_login(&mut self) {
        match request(self.client.login_interactive()).await {
            Ok(()) => {
                self.state.login_pending = true;
                self.login_deadline = Some(Instant::now() + LOGIN_TIMEOUT);
                // The bus sends BrowseToURL. Status can also have a link ready
                // by the time login-interactive replies.
                if let Ok(snapshot) = request(self.client.status()).await
                    && let Some(url) = snapshot.auth_url
                {
                    self.handoff_login(&url);
                }
            }
            Err(error) => self.handle_write_error(
                error,
                "Tailscale could not complete the request. Try again.",
            ),
        }
    }

    fn handle_write_error(&mut self, error: Option<TailscaleError>, fallback: &'static str) {
        match error {
            Some(TailscaleError::OperatorRequired { .. }) => {
                self.write_denied = true;
                self.state.operator_required = true;
            }
            Some(TailscaleError::DaemonUnavailable { .. } | TailscaleError::Transport { .. }) => {
                self.unavailable();
                self.retry_at = Some(Instant::now() + REFRESH_RETRY);
            }
            None => {
                self.state.want_running = None;
                self.state.problem = Some(
                    "Tailscale took too long to respond. Check the connection state before trying again.",
                );
                self.retry_at = Some(Instant::now() + REFRESH_RETRY);
            }
            Some(_) => {
                self.state.problem = Some(fallback);
            }
        }
    }

    fn unavailable(&mut self) {
        self.state = TailnetState {
            daemon: Daemon::Unavailable,
            rotation: self.state.rotation.clone(),
            rotation_enabled: self.state.rotation_enabled,
            next_rotation: self.state.next_rotation,
            confirmed_lan_preference: self.state.confirmed_lan_preference,
            ..TailnetState::default()
        };
        self.prefs = None;
        self.write_denied = false;
        self.login_deadline = None;
    }

    fn finish_login(&mut self) {
        self.state.login_pending = false;
        self.login_deadline = None;
    }

    fn handoff_login(&mut self, raw_url: &str) {
        self.finish_login();
        match validate_auth_url(raw_url) {
            Some(url) => {
                if (self.browser)(&url).is_err() {
                    self.state.problem = Some(
                        "Could not open the default browser. Check that xdg-open is installed.",
                    );
                }
            }
            None => self.state.problem = Some("Tailscale sent an invalid HTTPS sign-in link."),
        }
    }
}

// A timed-out local read can be retried. A timed-out write may have reached
// tailscaled, so leave its result to the next status update.
async fn request<T>(
    call: impl Future<Output = Result<T, TailscaleError>>,
) -> Result<T, Option<TailscaleError>> {
    match timeout(REQUEST_TIMEOUT, call).await {
        Ok(result) => result.map_err(Some),
        Err(_) => Err(None),
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

fn open_browser(url: &Url) -> std::io::Result<()> {
    let mut child = Command::new("xdg-open")
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

#[cfg(test)]
mod tests;
