use std::path::PathBuf;
use std::sync::Mutex;

use futures_util::stream;
use slipway_core::tailscale::{
    ActiveExitNode, BackendState, ExitNodeSuggestion, IpnEventStream, NodeId, TailnetSnapshot,
};

use super::*;
use crate::state::tests::snapshot;

struct MockDaemon {
    snapshot: Mutex<TailnetSnapshot>,
    prefs: Mutex<PrefsSnapshot>,
    writes: Mutex<Vec<Action>>,
    deny_writes: bool,
    reset_lan_on_exit_change: bool,
    suggestion: Mutex<Option<ExitNodeSuggestion>>,
    events: Receiver<Result<IpnEvent, TailscaleError>>,
}

impl MockDaemon {
    fn new(
        state: BackendState,
    ) -> (
        Self,
        async_channel::Sender<Result<IpnEvent, TailscaleError>>,
    ) {
        let (send, events) = async_channel::unbounded();
        let daemon = Self {
            snapshot: Mutex::new(snapshot(state)),
            prefs: Mutex::new(PrefsSnapshot {
                want_running: state == BackendState::Running,
                exit_node_id: None,
                allow_lan_access: false,
                operator_user: Some("operator".into()),
            }),
            writes: Mutex::new(Vec::new()),
            deny_writes: false,
            reset_lan_on_exit_change: false,
            suggestion: Mutex::new(None),
            events,
        };
        (daemon, send)
    }

    fn set_running(&self, action: Action) -> Result<PrefsSnapshot, TailscaleError> {
        self.writes.lock().unwrap().push(action.clone());
        if self.deny_writes {
            return Err(TailscaleError::OperatorRequired {
                user: "$USER".into(),
            });
        }

        let mut prefs = self.prefs.lock().unwrap();
        prefs.want_running = action == Action::Connect;
        self.snapshot.lock().unwrap().backend_state = if prefs.want_running {
            BackendState::Running
        } else {
            BackendState::Stopped
        };
        Ok(prefs.clone())
    }
}

impl TailscaleClient for MockDaemon {
    async fn status(&self) -> Result<TailnetSnapshot, TailscaleError> {
        Ok(self.snapshot.lock().unwrap().clone())
    }

    async fn prefs(&self) -> Result<PrefsSnapshot, TailscaleError> {
        Ok(self.prefs.lock().unwrap().clone())
    }

    async fn connect(&self) -> Result<PrefsSnapshot, TailscaleError> {
        self.set_running(Action::Connect)
    }

    async fn disconnect(&self) -> Result<PrefsSnapshot, TailscaleError> {
        self.set_running(Action::Disconnect)
    }

    async fn login_interactive(&self) -> Result<(), TailscaleError> {
        self.writes.lock().unwrap().push(Action::SignIn);
        Ok(())
    }

    fn watch_ipn_bus(&self) -> IpnEventStream {
        let events = self.events.clone();
        Box::pin(stream::unfold(events, |events| async move {
            let event = events.recv().await.ok()?;
            Some((event, events))
        }))
    }

    async fn set_exit_node(&self, node: &NodeId) -> Result<PrefsSnapshot, TailscaleError> {
        self.writes
            .lock()
            .unwrap()
            .push(Action::SetExitNode(node.clone()));
        if self.deny_writes {
            return Err(TailscaleError::OperatorRequired {
                user: "$USER".into(),
            });
        }

        let mut prefs = self.prefs.lock().unwrap();
        prefs.exit_node_id = Some(node.clone());
        if self.reset_lan_on_exit_change {
            prefs.allow_lan_access = false;
        }
        self.snapshot.lock().unwrap().exit_node = Some(ActiveExitNode {
            id: node.clone(),
            online: true,
        });
        Ok(prefs.clone())
    }

    async fn clear_exit_node(&self) -> Result<PrefsSnapshot, TailscaleError> {
        self.writes.lock().unwrap().push(Action::ClearExitNode);
        if self.deny_writes {
            return Err(TailscaleError::OperatorRequired {
                user: "$USER".into(),
            });
        }

        let mut prefs = self.prefs.lock().unwrap();
        prefs.exit_node_id = None;
        if self.reset_lan_on_exit_change {
            prefs.allow_lan_access = false;
        }
        self.snapshot.lock().unwrap().exit_node = None;
        Ok(prefs.clone())
    }

    async fn set_allow_lan_access(&self, allow: bool) -> Result<PrefsSnapshot, TailscaleError> {
        self.writes
            .lock()
            .unwrap()
            .push(Action::SetAllowLanAccess(allow));
        if self.deny_writes {
            return Err(TailscaleError::OperatorRequired {
                user: "$USER".into(),
            });
        }

        let mut prefs = self.prefs.lock().unwrap();
        prefs.allow_lan_access = allow;
        Ok(prefs.clone())
    }

    async fn suggest_exit_node(&self) -> Result<ExitNodeSuggestion, TailscaleError> {
        self.writes
            .lock()
            .unwrap()
            .push(Action::UseSuggestedExitNode);
        if self.deny_writes {
            return Err(TailscaleError::OperatorRequired {
                user: "$USER".into(),
            });
        }

        self.suggestion
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| TailscaleError::HttpStatus {
                endpoint: "/localapi/v0/suggest-exit-node".into(),
                status: 500,
                body: "no suggestion available".into(),
            })
    }
}

fn user(name: Option<&str>) -> LocalUser {
    LocalUser {
        uid: 1234,
        name: name.map(str::to_owned),
    }
}

fn unexpected_browser(_: &Url) -> std::io::Result<()> {
    panic!("unexpected browser handoff")
}

#[tokio::test]
async fn connection_actions_use_the_daemon_and_publish_the_new_state() {
    let (daemon, _events) = MockDaemon::new(BackendState::Stopped);
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;

    assert_eq!(controller.state.status_label(), "Stopped");
    assert!(controller.state.allows(&Action::Connect));

    controller.on_action(Action::Connect).await;
    assert_eq!(controller.state.status_label(), "Running");
    assert!(controller.state.allows(&Action::Disconnect));

    // A queued duplicate Connect cannot reverse the first action.
    controller.on_action(Action::Connect).await;
    controller.on_action(Action::Disconnect).await;
    assert_eq!(controller.state.status_label(), "Stopped");
    assert_eq!(
        *controller.client.writes.lock().unwrap(),
        [Action::Connect, Action::Disconnect]
    );
}

#[tokio::test]
async fn missing_operator_disables_mutations_but_leaves_status_visible() {
    let (daemon, _events) = MockDaemon::new(BackendState::Stopped);
    let mut controller = Controller::new(daemon, user(Some("viewer")), unexpected_browser, None);
    controller.refresh().await;

    assert!(controller.state.operator_required);
    assert_eq!(controller.state.status_label(), "Stopped");
    controller.on_action(Action::Connect).await;
    controller
        .on_action(Action::SetExitNode(NodeId::new("nExit")))
        .await;
    controller.on_action(Action::ClearExitNode).await;
    controller.on_action(Action::UseSuggestedExitNode).await;
    controller.on_action(Action::SetAllowLanAccess(true)).await;
    assert!(controller.client.writes.lock().unwrap().is_empty());

    let mut prefs = controller.client.prefs().await.unwrap();
    prefs.operator_user = Some("viewer".into());
    *controller.client.prefs.lock().unwrap() = prefs.clone();
    controller
        .on_event(IpnEvent {
            prefs: Some(prefs),
            ..IpnEvent::default()
        })
        .await;
    assert!(controller.state.allows(&Action::Connect));
    assert!(
        controller
            .state
            .allows(&Action::SetExitNode(NodeId::new("nExit")))
    );
}

#[tokio::test]
async fn a_daemon_refusal_keeps_mutations_disabled_after_a_status_refresh() {
    let (mut daemon, _events) = MockDaemon::new(BackendState::Stopped);
    daemon.deny_writes = true;
    let mut controller = Controller::new(daemon, user(None), unexpected_browser, None);
    controller.refresh().await;
    controller.on_action(Action::Connect).await;
    controller.refresh().await;
    controller.on_action(Action::Connect).await;

    assert!(controller.state.operator_required);
    assert_eq!(*controller.client.writes.lock().unwrap(), [Action::Connect]);
}

#[tokio::test]
async fn exit_node_selection_clear_and_suggested_update_state() {
    let (daemon, _events) = MockDaemon::new(BackendState::Running);
    *daemon.suggestion.lock().unwrap() = Some(ExitNodeSuggestion {
        id: NodeId::new("nSuggested"),
        name: "ch-zrh-wg-001.mullvad.ts.net".into(),
        location: None,
    });
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;

    let homelab = NodeId::new("nHomelab");
    controller
        .on_action(Action::SetExitNode(homelab.clone()))
        .await;
    assert_eq!(controller.state.active_exit_node_id(), Some(&homelab));

    controller.on_action(Action::UseSuggestedExitNode).await;
    assert_eq!(
        controller.state.active_exit_node_id(),
        Some(&NodeId::new("nSuggested"))
    );

    controller.on_action(Action::ClearExitNode).await;
    assert_eq!(controller.state.active_exit_node_id(), None);
}

#[tokio::test]
async fn allow_lan_access_is_preserved_across_exit_node_switches_and_clears() {
    let (mut daemon, _events) = MockDaemon::new(BackendState::Running);
    daemon.reset_lan_on_exit_change = true;
    *daemon.suggestion.lock().unwrap() = Some(ExitNodeSuggestion {
        id: NodeId::new("nSuggested"),
        name: "ch-zrh-wg-001.mullvad.ts.net".into(),
        location: None,
    });
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;

    controller.on_action(Action::SetAllowLanAccess(true)).await;
    assert_eq!(controller.state.allow_lan_access, Some(true));

    // Switching directly between exit nodes restores LAN access if the daemon dropped it.
    controller
        .on_action(Action::SetExitNode(NodeId::new("nFirst")))
        .await;
    assert_eq!(controller.state.allow_lan_access, Some(true));
    assert!(controller.client.prefs().await.unwrap().allow_lan_access);

    // Clearing the exit node and then picking a suggested node still restores LAN access.
    controller.on_action(Action::ClearExitNode).await;
    controller.on_action(Action::UseSuggestedExitNode).await;
    assert_eq!(controller.state.allow_lan_access, Some(true));
    assert!(controller.client.prefs().await.unwrap().allow_lan_access);
}

#[tokio::test]
async fn allow_lan_access_seeded_from_config_applies_on_exit_node_switch() {
    let (daemon, _events) = MockDaemon::new(BackendState::Running);
    let mut controller = Controller::new(
        daemon,
        user(Some("operator")),
        unexpected_browser,
        Some(true),
    );
    controller.refresh().await;

    controller
        .on_action(Action::SetExitNode(NodeId::new("nFirst")))
        .await;

    assert_eq!(controller.state.allow_lan_access, Some(true));
    assert!(controller.client.prefs().await.unwrap().allow_lan_access);
}

#[tokio::test]
async fn a_login_request_opens_one_valid_link_from_the_bus() {
    let (daemon, _events) = MockDaemon::new(BackendState::NeedsLogin);
    let mut opened = Vec::new();
    let mut controller = Controller::new(
        daemon,
        user(Some("operator")),
        |url: &Url| {
            opened.push(url.to_string());
            Ok(())
        },
        None,
    );
    controller.refresh().await;

    let event = IpnEvent {
        browse_to_url: Some("https://login.example.test/a/example".into()),
        ..IpnEvent::default()
    };

    controller.on_event(event.clone()).await;
    assert_eq!(controller.state.status_label(), "Sign-in required");
    controller.on_action(Action::SignIn).await;
    assert!(controller.state.login_pending);
    controller.on_event(event.clone()).await;
    controller.on_event(event).await;

    assert!(!controller.state.login_pending);
    assert_eq!(*controller.client.writes.lock().unwrap(), [Action::SignIn]);
    assert_eq!(opened, ["https://login.example.test/a/example"]);
}

#[tokio::test]
async fn an_invalid_login_url_is_never_passed_to_the_browser() {
    let (daemon, _events) = MockDaemon::new(BackendState::NeedsLogin);
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;
    controller.on_action(Action::SignIn).await;
    controller
        .on_event(IpnEvent {
            browse_to_url: Some("http://login.example.test".into()),
            ..IpnEvent::default()
        })
        .await;

    assert_eq!(
        controller.state.problem,
        Some("Tailscale sent an invalid HTTPS sign-in link.")
    );
    assert!(controller.state.allows(&Action::SignIn));
}

#[tokio::test]
async fn a_peer_change_notification_refreshes_the_exit_node_status() {
    let (daemon, _events) = MockDaemon::new(BackendState::Running);
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;

    let exit = ActiveExitNode {
        id: NodeId::new("exit-node"),
        online: true,
    };
    controller.client.snapshot.lock().unwrap().exit_node = Some(exit.clone());
    controller
        .on_event(IpnEvent {
            peers_changed: true,
            ..IpnEvent::default()
        })
        .await;

    assert_eq!(
        controller.state.snapshot().unwrap().exit_node.as_ref(),
        Some(&exit)
    );
}

#[tokio::test]
async fn malformed_watch_message_keeps_status_and_schedules_a_refresh() {
    let (daemon, _events) = MockDaemon::new(BackendState::Running);
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;
    let previous = controller.state.snapshot().unwrap().clone();

    let error = TailscaleError::MalformedResponse {
        endpoint: "/localapi/v0/watch-ipn-bus".into(),
        source: serde_json::from_str::<()>("{").unwrap_err(),
    };
    controller.on_watch_error(&error);

    assert_eq!(controller.state.snapshot(), Some(&previous));
    assert!(controller.state.allows(&Action::Disconnect));
    assert_eq!(controller.state.problem, Some(WATCH_UPDATE_MISSED));
    assert!(controller.retry_at.is_some());

    controller.refresh().await;
    assert_eq!(controller.state.problem, None);
    assert!(controller.retry_at.is_none());
}

#[tokio::test]
async fn watch_recovers_the_snapshot_after_the_daemon_returns() {
    let (daemon, events) = MockDaemon::new(BackendState::Running);
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    let (_actions, received_actions) = async_channel::bounded(1);
    let (publish, mut updates) = watch::channel(TailnetState::default());

    let node = tokio::spawn(async move {
        controller
            .run(received_actions, publish, async_channel::bounded(1).1)
            .await
    });
    let initial = IpnEvent {
        state: Some(BackendState::Running),
        ..IpnEvent::default()
    };
    events.send(Ok(initial.clone())).await.unwrap();
    assert_eq!(next_update(&mut updates).await.status_label(), "Running");

    events
        .send(Err(TailscaleError::DaemonUnavailable {
            socket: PathBuf::from("/mock/tailscaled.sock"),
            source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
        }))
        .await
        .unwrap();
    let unavailable = next_update(&mut updates).await;
    assert_eq!(unavailable.status_label(), "Daemon unavailable");
    assert!(!unavailable.allows(&Action::Disconnect));

    events.send(Ok(initial)).await.unwrap();
    let recovered = next_update(&mut updates).await;
    assert_eq!(recovered.status_label(), "Running");
    assert!(recovered.allows(&Action::Disconnect));

    drop(updates);
    node.await.unwrap();
}

async fn next_update(updates: &mut watch::Receiver<TailnetState>) -> TailnetState {
    timeout(Duration::from_secs(1), updates.changed())
        .await
        .expect("controller did not publish an update")
        .unwrap();
    updates.borrow_and_update().clone()
}

#[derive(Default)]
struct Notifications(std::cell::RefCell<Vec<String>>);

impl crate::notifier::Notifier for Notifications {
    async fn notify(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

fn rotation_controller(
    dir: &tempfile::TempDir,
    backend: BackendState,
) -> Controller<MockDaemon, fn(&Url) -> std::io::Result<()>> {
    let (daemon, _events) = MockDaemon::new(backend);
    let mut controller = Controller::new(
        daemon,
        user(Some("operator")),
        unexpected_browser as fn(&Url) -> std::io::Result<()>,
        None,
    );
    let mut config = SlipwayConfig::default();
    config.rotation.enabled = true;
    config.rotation.interval = Some("1m".into());
    controller.initialize_rotation(config, Ok(dir.path().join("state.toml")));
    controller
}

#[tokio::test]
async fn empty_group_keeps_exit_and_reports_one_warning() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    let sink = Notifications::default();
    let active = NodeId::new("active");
    controller.client.prefs.lock().unwrap().exit_node_id = Some(active.clone());
    controller
        .client
        .snapshot
        .lock()
        .unwrap()
        .peers
        .push(crate::state::tests::owned_exit_node());
    controller.settings.rotation.group = Some("Empty".into());
    controller
        .settings
        .exit_node_groups
        .push(slipway_core::groups::ExitNodeGroup {
            name: "Empty".into(),
            pinned: vec![],
            rules: vec![],
        });
    let warning = controller.rotate(&sink).await.unwrap_err();
    assert!(warning.contains("No online"));
    assert_eq!(controller.state.exit_node_id, Some(active));
    assert!(controller.client.writes.lock().unwrap().is_empty());
    assert_eq!(
        controller.state.rotation.last_status.as_ref(),
        Some(&warning)
    );
    let saved = state_store::load(&dir.path().join("state.toml")).unwrap();
    assert!(saved.last_failed);
    assert_eq!(saved.last_status.as_ref(), Some(&warning));
    assert!(saved.last_rotated_at.is_none());
    assert_eq!(*sink.0.borrow(), [warning]);
}

#[tokio::test]
async fn disconnected_rotation_never_starts_tailscale() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Stopped);
    let sink = Notifications::default();
    assert!(
        controller
            .rotate(&sink)
            .await
            .unwrap_err()
            .contains("disconnected")
    );
    assert!(controller.client.writes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn manual_pick_survives_restart_and_blocks_ticks_until_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    controller.refresh().await;
    controller
        .on_action(Action::SetExitNode(NodeId::new("chosen")))
        .await;
    assert!(
        state_store::load(&dir.path().join("state.toml"))
            .unwrap()
            .paused
    );
    controller.unavailable();
    assert!(controller.state.rotation.paused);
    let mut restarted = rotation_controller(&dir, BackendState::Running);
    assert!(restarted.scheduler.next().is_none());
    restarted.on_action(Action::PauseRotation(false)).await;
    assert!(
        !state_store::load(&dir.path().join("state.toml"))
            .unwrap()
            .paused
    );
    assert!(restarted.scheduler.next().is_some());
}

#[tokio::test]
async fn random_skips_current_and_success_feedback_is_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    let sink = Notifications::default();
    let first = crate::state::tests::owned_exit_node();
    let mut second = first.clone();
    second.id = NodeId::new("other");
    controller.client.prefs.lock().unwrap().exit_node_id = Some(first.id.clone());
    controller.client.snapshot.lock().unwrap().peers = vec![first.clone(), second.clone()];
    controller.state.rotation.last_failed = true;
    controller.rotate(&sink).await.unwrap();
    assert!(!controller.state.rotation.last_failed);
    assert_eq!(controller.state.exit_node_id, Some(second.id.clone()));
    assert!(sink.0.borrow().is_empty());
    controller.settings.notifications.on_rotation = true;
    controller.rotate(&sink).await.unwrap();
    assert_eq!(controller.state.exit_node_id, Some(first.id));
    assert_eq!(sink.0.borrow().len(), 1);
}

#[tokio::test]
async fn lan_changes_only_publish_after_confirmation_and_follow_external_changes() {
    let (mut daemon, _events) = MockDaemon::new(BackendState::Running);
    daemon.deny_writes = true;
    let mut controller = Controller::new(daemon, user(Some("operator")), unexpected_browser, None);
    controller.refresh().await;
    controller.on_action(Action::SetAllowLanAccess(true)).await;
    assert_ne!(controller.state.confirmed_lan_preference, Some(true));
    controller.client.prefs.lock().unwrap().allow_lan_access = true;
    controller.refresh().await;
    assert_eq!(controller.state.confirmed_lan_preference, Some(true));
}

#[tokio::test]
async fn restart_runs_one_overdue_switch_after_settling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let state = state_store::RotationState {
        last_rotated_at: Some(Timestamp::UNIX_EPOCH),
        ..Default::default()
    };
    state_store::save(&path, &state).unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    controller
        .client
        .snapshot
        .lock()
        .unwrap()
        .peers
        .push(crate::state::tests::owned_exit_node());
    controller.refresh().await;
    let now = Timestamp::now();
    let mono = std::time::Instant::now();
    let delay = slipway_core::scheduler::SETTLE_DELAY;
    assert!(!controller.rotation_due(now, mono));
    assert!(controller.rotation_due(now + delay, mono + delay));
    controller.rotate(&Notifications::default()).await.unwrap();
    assert!(!controller.rotation_due(now + delay, mono + delay));
    assert_eq!(controller.client.writes.lock().unwrap().len(), 1);
    assert!(state_store::load(&path).unwrap().last_rotated_at.unwrap() > Timestamp::UNIX_EPOCH);
}

#[tokio::test]
async fn a_valid_schedule_clears_the_warning_from_an_invalid_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    let mut settings = controller.settings.clone();
    settings.rotation.interval = Some("soon".into());
    controller
        .on_action(Action::Settings(Box::new(settings.clone())))
        .await;
    assert!(controller.state.rotation.last_failed);

    settings.rotation.interval = Some("5m".into());
    controller
        .on_action(Action::Settings(Box::new(settings)))
        .await;
    assert!(!controller.state.rotation.last_failed);
    assert_eq!(controller.state.rotation.last_status, None);
    assert!(controller.state.next_rotation.is_some());
}

#[tokio::test]
async fn rotation_status_names_the_device_instead_of_its_node_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    let exit = crate::state::tests::owned_exit_node();
    controller.client.snapshot.lock().unwrap().peers = vec![exit.clone()];

    let message = controller.rotate(&Notifications::default()).await.unwrap();
    assert_eq!(message, format!("Switched to {}", exit.hostname));
}

#[tokio::test]
async fn a_refused_switch_to_the_current_exit_node_is_not_reported_as_success() {
    let dir = tempfile::tempdir().unwrap();
    let mut controller = rotation_controller(&dir, BackendState::Running);
    // Without $USER or $LOGNAME, Slipway can't tell it lacks operator access
    // until tailscaled refuses the write.
    controller.user = user(None);
    controller.client.deny_writes = true;
    let exit = crate::state::tests::owned_exit_node();
    controller.client.prefs.lock().unwrap().exit_node_id = Some(exit.id.clone());
    controller.client.snapshot.lock().unwrap().peers = vec![exit];

    let sink = Notifications::default();
    let warning = controller.rotate(&sink).await.unwrap_err();
    assert_eq!(warning, EXIT_NODE_SWITCH_FAILED);
    assert!(controller.state.operator_required);
    assert!(controller.state.rotation.last_failed);
    assert!(controller.state.rotation.last_rotated_at.is_none());
    assert_eq!(*sink.0.borrow(), [warning]);
}
