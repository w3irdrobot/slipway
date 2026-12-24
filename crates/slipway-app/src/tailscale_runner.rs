//! Runs the LocalAPI client on Tokio and publishes the latest state to GPUI.

use std::future::{Future, pending};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use futures_util::StreamExt as _;
use slipway_core::tailscale::{
    IpnEvent, LocalUser, NodeId, PrefsSnapshot, TailscaleClient, TailscaleError,
    UnixLocalApiClient, check_operator_access,
};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use url::Url;

use crate::state::{Action, Daemon, TailnetState, validate_auth_url};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_RETRY: Duration = Duration::from_secs(2);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_URL_MISSING: &str = "Tailscale did not send a sign-in link. Try signing in again.";
const WATCH_UPDATE_MISSED: &str = "Missed a Tailscale update. Refreshing status.";
const NO_SUGGESTED_EXIT_NODE: &str = "Tailscale could not suggest an exit node right now.";

/// Room for a few queued UI actions; an exit-node switch can enqueue a second
/// write (restoring LAN access) behind the first.
pub(crate) const ACTION_QUEUE_CAPACITY: usize = 8;

pub fn start(
    actions: Receiver<Action>,
    initial_allow_lan_access: Option<bool>,
) -> std::io::Result<watch::Receiver<TailnetState>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (updates, state) = watch::channel(TailnetState::default());
    std::thread::Builder::new()
        .name("slipway-tailscale".into())
        .spawn(move || {
            let mut controller = Controller::new(
                UnixLocalApiClient::from_env(),
                LocalUser::current(),
                open_browser,
                initial_allow_lan_access,
            );
            runtime.block_on(controller.run(actions, updates));
        })?;
    Ok(state)
}

struct Controller<C, B> {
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

    async fn run(&mut self, actions: Receiver<Action>, updates: watch::Sender<TailnetState>) {
        let mut events = self.client.watch_ipn_bus();
        loop {
            tokio::select! {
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
            let lan_changed = previous.allow_lan_access != prefs.allow_lan_access;
            if lan_changed && (prefs.exit_node_id.is_some() || prefs.allow_lan_access) {
                self.preferred_allow_lan_access = Some(prefs.allow_lan_access);
            }
        } else if prefs.allow_lan_access {
            self.preferred_allow_lan_access = Some(true);
        }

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

        self.state.problem = None;
        match action {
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
                self.select_exit_node_preserving_lan(&node_id, desired_lan)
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
                        self.select_exit_node_preserving_lan(&suggestion.id, desired_lan)
                            .await;
                    }
                    Err(error) => self.handle_write_error(error, NO_SUGGESTED_EXIT_NODE),
                }
            }
            Action::SetAllowLanAccess(allow) => {
                match request(self.client.set_allow_lan_access(allow)).await {
                    Ok(prefs) => {
                        self.preferred_allow_lan_access = Some(allow);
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

    async fn select_exit_node_preserving_lan(
        &mut self,
        node_id: &NodeId,
        desired_lan: Option<bool>,
    ) {
        let result = request(self.client.set_exit_node(node_id)).await;
        let prefs = match result {
            Ok(prefs) => prefs,
            Err(error) => {
                self.handle_write_error(error, "Tailscale could not switch exit nodes. Try again.");
                return;
            }
        };
        if let Some(desired) = desired_lan.filter(|&desired| prefs.allow_lan_access != desired) {
            match request(self.client.set_allow_lan_access(desired)).await {
                Ok(updated) => self.apply_prefs(updated),
                Err(error) => {
                    self.apply_prefs(prefs);
                    self.handle_write_error(
                        error,
                        "Switched exit nodes, but could not restore Allow LAN Access.",
                    );
                }
            }
        } else {
            self.apply_prefs(prefs);
        }
        self.refresh().await;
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
