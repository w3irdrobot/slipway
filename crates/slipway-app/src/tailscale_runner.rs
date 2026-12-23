//! Runs the LocalAPI client on Tokio and publishes the latest state to GPUI.

use std::future::{Future, pending};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use futures_util::StreamExt as _;
use slipway_core::tailscale::{
    IpnEvent, LocalUser, PrefsSnapshot, TailscaleClient, TailscaleError, UnixLocalApiClient,
    check_operator_access,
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

pub fn start(actions: Receiver<Action>) -> std::io::Result<watch::Receiver<TailnetState>> {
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
    write_denied: bool,
    retry_at: Option<Instant>,
    login_deadline: Option<Instant>,
}

impl<C, B> Controller<C, B>
where
    C: TailscaleClient,
    B: FnMut(&Url) -> std::io::Result<()>,
{
    fn new(client: C, user: LocalUser, browser: B) -> Self {
        Self {
            client,
            user,
            browser,
            state: TailnetState::default(),
            prefs: None,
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
                self.state.operator_required |=
                    matches!(error, Some(TailscaleError::OperatorRequired { .. }));
            }
        }
    }

    fn apply_prefs(&mut self, prefs: PrefsSnapshot) {
        if let Some(previous) = &self.prefs
            && previous.operator_user != prefs.operator_user
        {
            self.write_denied = false;
        }

        self.state.want_running = Some(prefs.want_running);
        self.state.operator_required =
            self.write_denied || check_operator_access(&prefs, &self.user).is_err();
        self.prefs = Some(prefs);
    }

    async fn on_action(&mut self, action: Action) {
        if !self.state.allows(action) {
            return;
        }

        self.state.problem = None;
        let result = match action {
            Action::Connect => request(self.client.connect()).await.map(Some),
            Action::Disconnect => request(self.client.disconnect()).await.map(Some),
            Action::SignIn => request(self.client.login_interactive())
                .await
                .map(|()| None),
        };

        match result {
            Ok(Some(prefs)) => {
                self.apply_prefs(prefs);
                self.refresh().await;
            }
            Ok(None) => {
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
            Err(Some(TailscaleError::OperatorRequired { .. })) => {
                self.write_denied = true;
                self.state.operator_required = true;
            }
            Err(Some(
                TailscaleError::DaemonUnavailable { .. } | TailscaleError::Transport { .. },
            )) => {
                self.unavailable();
                self.retry_at = Some(Instant::now() + REFRESH_RETRY);
            }
            Err(None) => {
                self.state.want_running = None;
                self.state.problem = Some(
                    "Tailscale took too long to respond. Check the connection state before trying again.",
                );
                self.retry_at = Some(Instant::now() + REFRESH_RETRY);
            }
            Err(Some(_)) => {
                self.state.problem = Some("Tailscale could not complete the request. Try again.");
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
