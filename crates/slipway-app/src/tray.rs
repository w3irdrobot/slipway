//! The status-area tray: a platform seam (decision D-004) plus the Linux
//! `ksni` backend, and the router that turns tray commands into app actions.

use async_channel::Sender;
use gpui_kit::QuitMode;
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};
use slipway_core::tailscale::BackendState;
use slipway_core::{Result, SlipwayError};
use tokio::sync::watch;

use crate::state::{Action, Daemon, TailnetState, exit_node_label, local_time};

/// A choice the user made in the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// Connect or disconnect Tailscale.
    ToggleConnect(Action),
    /// Rotate to the next exit node in the active group.
    RotateNow,
    /// Show the main window.
    OpenWindow,
    /// Shut the tray down and exit the app.
    Quit,
}

/// What the app loop should do in response to a [`TrayCommand`].
#[derive(Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// Open the main window (it is currently closed to the tray).
    OpenWindow,
    /// Bring the already-open main window to the foreground.
    FocusWindow,
    /// Apply the connection action shown in the menu.
    ToggleConnection(Action),
    /// Request a switch through the controller.
    RotateNow,
    /// Shut the tray down and exit.
    Quit,
}

/// Tracks whether the main window is open and turns tray commands into
/// [`TrayAction`]s the app loop can execute.
///
/// This is the single source of truth for "the window is open". It stays
/// in step with reality because every close path — title bar button,
/// Alt+F4, taskbar Close — removes the window, and the app-wide
/// `on_window_closed` observer main installs calls [`Router::window_closed`].
#[derive(Debug, Default)]
pub struct Router {
    window_open: bool,
}

impl Router {
    /// `window_open` reflects whether the window is showing at startup
    /// (`slipway --minimized` starts with it closed).
    pub fn new(window_open: bool) -> Self {
        Self { window_open }
    }

    /// Record that the user closed the main window; the app lives on in the
    /// tray.
    pub fn window_closed(&mut self) {
        self.window_open = false;
    }

    pub fn apply(&mut self, command: TrayCommand) -> TrayAction {
        match command {
            TrayCommand::OpenWindow => {
                if self.window_open {
                    TrayAction::FocusWindow
                } else {
                    self.window_open = true;
                    TrayAction::OpenWindow
                }
            }
            TrayCommand::Quit => TrayAction::Quit,
            TrayCommand::ToggleConnect(action) => TrayAction::ToggleConnection(action),
            TrayCommand::RotateNow => TrayAction::RotateNow,
        }
    }
}

/// A platform status-area tray. Linux builds use [`KsniTray`]; other
/// platforms plug in here later.
pub trait TrayBackend: Send + Sized + 'static {
    /// Handle to the running backend, used to shut the tray down on quit.
    type Handle: Send;

    /// Register the icon with the desktop shell and start delivering menu
    /// choices. Commands are sent on the channel the backend was constructed
    /// with.
    fn spawn(self) -> Result<Self::Handle>;
    /// Unregister the item before another one can be started.
    fn shutdown(handle: Self::Handle);
}

pub fn configure<B: TrayBackend>(
    handle: &mut Option<B::Handle>,
    enabled: bool,
    backend: B,
) -> QuitMode {
    if enabled && handle.is_none() {
        match backend.spawn() {
            Ok(running) => *handle = Some(running),
            Err(error) => log::error!("tray icon unavailable: {error}"),
        }
    } else if !enabled && let Some(running) = handle.take() {
        B::shutdown(running);
    }
    if handle.is_some() {
        QuitMode::Explicit
    } else {
        QuitMode::LastWindowClosed
    }
}

pub fn show_at_startup(minimized: bool, mode: QuitMode) -> bool {
    if minimized && mode == QuitMode::Explicit {
        return false;
    }
    if minimized {
        log::warn!("--minimized requires a tray icon. Opening Slipway instead.");
    }
    true
}

/// The Linux tray: a `StatusNotifierItem` with a `DBusMenu`, served over
/// session D-Bus by `ksni` (pure Rust on top of `zbus`, no GTK).
pub struct KsniTray {
    connection: TrayConnection,
    commands: Sender<TrayCommand>,
}

impl KsniTray {
    pub fn new(state: &TailnetState, commands: Sender<TrayCommand>) -> Self {
        Self {
            connection: TrayConnection::from(state),
            commands,
        }
    }

    fn send_command(&self, command: TrayCommand) {
        // Unbounded channels only fail when the receiver is gone, which
        // means the app is shutting down and the command no longer matters.
        let _ = self.commands.try_send(command);
    }
}

impl TrayBackend for KsniTray {
    type Handle = ksni::blocking::Handle<Self>;

    fn spawn(self) -> Result<Self::Handle> {
        // Runs the D-Bus service on its own thread; `ksni`'s async-io
        // executor keeps it independent of the GPUI event loop.
        TrayMethods::spawn(self).map_err(|error| SlipwayError::Tray(error.to_string()))
    }

    fn shutdown(handle: Self::Handle) {
        handle.shutdown().wait();
    }
}

impl ksni::Tray for KsniTray {
    // ksni derives the SNI `ItemIsMenu` property from this, so Plasma opens
    // the menu on a plain left click instead of calling `activate`.
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "slipway".into()
    }

    fn title(&self) -> String {
        "Slipway".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Slipway".into(),
            description: self.connection.status.clone(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.connection.state.icons()
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let command = TrayCommand::ToggleConnect(self.connection.action.clone());
        let mut connection = standard_item(self.connection.action.label(), command);
        connection.enabled = self.connection.enabled;
        let mut items = vec![menu_item("Open Slipway", TrayCommand::OpenWindow)];
        if self.connection.show_rotate {
            items.push(menu_item("Rotate Now", TrayCommand::RotateNow));
        }
        items.push(MenuItem::Standard(connection));
        items.push(MenuItem::Separator);
        items.push(menu_item("Quit", TrayCommand::Quit));
        items
    }
}

fn menu_item(label: &str, command: TrayCommand) -> MenuItem<KsniTray> {
    MenuItem::Standard(standard_item(label, command))
}

fn standard_item(label: &str, command: TrayCommand) -> StandardItem<KsniTray> {
    StandardItem {
        label: label.into(),
        activate: Box::new(move |tray: &mut KsniTray| tray.send_command(command.clone())),
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayVisualState {
    Disconnected,
    Connected,
    ExitNodeActive,
    Warning,
}

impl TrayVisualState {
    fn icons(self) -> Vec<ksni::Icon> {
        let color = match self {
            Self::Disconnected => "#A3ACB9",
            Self::Connected => "#18935A",
            Self::ExitNodeActive => "#1D5FD6",
            Self::Warning => "#D9730D",
        };
        let sizes = [32, 22, 16];
        sizes
            .into_iter()
            .zip(crate::icon::small(color, sizes))
            .map(|(edge, image)| {
                // Preserve the white stroke when converting GPUI BGRA to ksni network ARGB.
                let data = image
                    .as_bytes(0)
                    .expect("SVG frame")
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|pixel| [pixel[3], pixel[2], pixel[1], pixel[0]])
                    .collect();
                ksni::Icon {
                    width: edge,
                    height: edge,
                    data,
                }
            })
            .collect()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct TrayConnection {
    state: TrayVisualState,
    action: Action,
    enabled: bool,
    status: String,
    /// Rotate Now is offered only while connected and able to act, so the
    /// can't-act states read like the disconnected menu.
    show_rotate: bool,
}

impl From<&TailnetState> for TrayConnection {
    fn from(state: &TailnetState) -> Self {
        let action = state.connection_action();
        let enabled = state.allows(&action);
        let running = state
            .snapshot()
            .filter(|snapshot| snapshot.backend_state == BackendState::Running);
        let exit = running.and_then(|snapshot| snapshot.exit_node.as_ref());
        let mut lines = vec![state.status_label().to_owned()];
        if let Some(label) = running.and_then(exit_node_label) {
            lines.push(label);
        }
        if state.operator_required {
            lines.push("Tailscale operator access required".into());
        }
        if let Some(problem) = state.problem {
            lines.push(problem.into());
        }
        if state.rotation.last_failed
            && let Some(message) = &state.rotation.last_status
        {
            lines.push(message.clone());
        } else if state.rotation_paused() {
            lines.push("Rotation paused".into());
        } else if let Some(next) = state.next_rotation {
            lines.push(format!("Next rotation: {}", local_time(next)));
        }

        let warning = matches!(state.daemon, Daemon::Unavailable)
            || state.operator_required
            || state.problem.is_some()
            || state.rotation.last_failed
            || exit.is_some_and(|node| !node.online);
        let connection_state = if warning {
            TrayVisualState::Warning
        } else if exit.is_some() {
            TrayVisualState::ExitNodeActive
        } else if running.is_some() {
            TrayVisualState::Connected
        } else {
            TrayVisualState::Disconnected
        };
        let show_rotate = running.is_some() && enabled;
        Self {
            state: connection_state,
            action,
            enabled,
            status: lines.join("\n"),
            show_rotate,
        }
    }
}

pub async fn sync_connection(
    handle: ksni::blocking::Handle<KsniTray>,
    mut updates: watch::Receiver<TailnetState>,
) {
    let mut previous = None;
    loop {
        let connection = TrayConnection::from(&*updates.borrow_and_update());
        if previous.as_ref() != Some(&connection) {
            let next = connection.clone();
            if handle.update(|tray| tray.connection = next).is_none() {
                break;
            }
            previous = Some(connection);
        }
        if updates.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use async_channel::unbounded;

    use super::*;

    fn connected_state() -> TailnetState {
        TailnetState {
            daemon: Daemon::Ready(crate::state::tests::snapshot(BackendState::Running).into()),
            want_running: Some(true),
            ..TailnetState::default()
        }
    }

    fn disconnected_state() -> TailnetState {
        TailnetState {
            daemon: Daemon::Ready(crate::state::tests::snapshot(BackendState::Stopped).into()),
            want_running: Some(false),
            ..TailnetState::default()
        }
    }

    fn unavailable_state() -> TailnetState {
        TailnetState {
            daemon: Daemon::Unavailable,
            ..TailnetState::default()
        }
    }

    fn menu_labels(tray: &KsniTray) -> Vec<String> {
        ksni::Tray::menu(tray)
            .into_iter()
            .map(|item| match item {
                MenuItem::Standard(item) => item.label,
                MenuItem::Separator => "-".to_string(),
                MenuItem::Checkmark(_) | MenuItem::SubMenu(_) | MenuItem::RadioGroup(_) => {
                    panic!("unexpected menu entry")
                }
            })
            .collect()
    }

    fn standard_items(tray: &KsniTray) -> Vec<StandardItem<KsniTray>> {
        ksni::Tray::menu(tray)
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => Some(item),
                MenuItem::Separator => None,
                _ => panic!("unexpected menu entry"),
            })
            .collect()
    }

    fn activate_all(
        tray: &mut KsniTray,
        received: &async_channel::Receiver<TrayCommand>,
    ) -> Vec<TrayCommand> {
        for item in ksni::Tray::menu(tray) {
            if let MenuItem::Standard(item) = item {
                (item.activate)(tray);
            }
        }
        let mut dispatched = Vec::new();
        while let Ok(command) = received.try_recv() {
            dispatched.push(command);
        }
        dispatched
    }

    #[test]
    fn menu_connected_offers_rotate_now() {
        let (commands, _rx) = unbounded();
        let tray = KsniTray::new(&connected_state(), commands);

        assert_eq!(
            menu_labels(&tray),
            ["Open Slipway", "Rotate Now", "Disconnect", "-", "Quit"]
        );
        assert!(standard_items(&tray).iter().all(|item| item.enabled));
    }

    #[test]
    fn menu_disconnected_hides_rotate_now() {
        let (commands, _rx) = unbounded();
        let tray = KsniTray::new(&disconnected_state(), commands);

        assert_eq!(menu_labels(&tray), ["Open Slipway", "Connect", "-", "Quit"]);
        assert!(standard_items(&tray).iter().all(|item| item.enabled));
    }

    #[test]
    fn menu_unavailable_disables_connect_and_hides_rotate_now() {
        let (commands, _rx) = unbounded();
        let tray = KsniTray::new(&unavailable_state(), commands);

        assert_eq!(menu_labels(&tray), ["Open Slipway", "Connect", "-", "Quit"]);
        let connect = standard_items(&tray)
            .into_iter()
            .find(|item| item.label == "Connect")
            .expect("connect item");
        assert!(!connect.enabled);
    }

    #[test]
    fn activating_each_menu_entry_sends_its_command() {
        let cases = [
            (
                connected_state(),
                vec![
                    TrayCommand::OpenWindow,
                    TrayCommand::RotateNow,
                    TrayCommand::ToggleConnect(Action::Disconnect),
                    TrayCommand::Quit,
                ],
            ),
            (
                disconnected_state(),
                vec![
                    TrayCommand::OpenWindow,
                    TrayCommand::ToggleConnect(Action::Connect),
                    TrayCommand::Quit,
                ],
            ),
            (
                unavailable_state(),
                vec![
                    TrayCommand::OpenWindow,
                    TrayCommand::ToggleConnect(Action::Connect),
                    TrayCommand::Quit,
                ],
            ),
        ];

        for (state, expected) in cases {
            let (commands, received) = unbounded();
            let mut tray = KsniTray::new(&state, commands);
            assert_eq!(activate_all(&mut tray, &received), expected);
        }
    }

    #[test]
    fn each_panel_size_uses_the_state_color_in_network_argb() {
        for (state, color) in [
            (TrayVisualState::Disconnected, [255, 0xa3, 0xac, 0xb9]),
            (TrayVisualState::Connected, [255, 0x18, 0x93, 0x5a]),
            (TrayVisualState::ExitNodeActive, [255, 0x1d, 0x5f, 0xd6]),
            (TrayVisualState::Warning, [255, 0xd9, 0x73, 0x0d]),
        ] {
            for icon in state.icons() {
                let pixels = icon.data.as_chunks::<4>().0;
                assert!(pixels.contains(&color), "{state:?} at {}px", icon.width);
                if state != TrayVisualState::Warning {
                    assert!(
                        !pixels.contains(&[255, 0xd9, 0x73, 0x0d]),
                        "unexpected orange buoy"
                    );
                }
            }
        }
    }

    #[test]
    fn panel_sizes_keep_the_same_mark_across_states() {
        let reference = TrayVisualState::Disconnected.icons();
        assert_eq!(
            reference.iter().map(|icon| icon.width).collect::<Vec<_>>(),
            [32, 22, 16]
        );
        for state in [
            TrayVisualState::Connected,
            TrayVisualState::ExitNodeActive,
            TrayVisualState::Warning,
        ] {
            for (icon, base) in state.icons().iter().zip(&reference) {
                let alpha = icon.data.iter().step_by(4);
                assert!(alpha.clone().eq(base.data.iter().step_by(4)));
                assert!(alpha.clone().any(|&a| a == 255));
                assert!(alpha.clone().any(|&a| a == 0));
                assert_ne!(icon.data, base.data);
                assert!(
                    icon.data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|&[a, r, g, b]| a == 255 && r > 245 && g > 245 && b > 245),
                    "the white S disappeared at {}px",
                    icon.width
                );
            }
        }
    }

    #[test]
    fn icon_follows_the_live_connection_and_exit_node() {
        use slipway_core::tailscale::{ActiveExitNode, NodeId};

        use crate::state::{Daemon, tests::snapshot};

        let (commands, _rx) = unbounded();
        let mut status = snapshot(BackendState::Stopped);
        let mut state = TailnetState {
            daemon: Daemon::Ready(status.clone().into()),
            want_running: Some(false),
            ..TailnetState::default()
        };
        let mut tray = KsniTray::new(&state, commands);
        let disconnected = ksni::Tray::icon_pixmap(&tray).remove(0);
        assert_eq!(tray.connection.state, TrayVisualState::Disconnected);
        assert_eq!(ksni::Tray::tool_tip(&tray).description, "Stopped");

        status.backend_state = BackendState::Running;
        state.daemon = Daemon::Ready(status.clone().into());
        state.want_running = Some(true);
        tray.connection = TrayConnection::from(&state);
        let connected = ksni::Tray::icon_pixmap(&tray).remove(0);
        assert_eq!(tray.connection.state, TrayVisualState::Connected);
        assert_eq!(ksni::Tray::tool_tip(&tray).description, "Running");

        status.exit_node = Some(ActiveExitNode {
            id: NodeId::new("exit-node"),
            online: true,
        });
        state.daemon = Daemon::Ready(status.clone().into());
        tray.connection = TrayConnection::from(&state);
        let active = ksni::Tray::icon_pixmap(&tray).remove(0);
        assert_eq!(tray.connection.state, TrayVisualState::ExitNodeActive);
        assert_eq!(
            ksni::Tray::tool_tip(&tray).description,
            "Running\nExit node: exit-node"
        );

        status.exit_node.as_mut().unwrap().online = false;
        state.daemon = Daemon::Ready(status.into());
        tray.connection = TrayConnection::from(&state);
        let warning = ksni::Tray::icon_pixmap(&tray).remove(0);
        assert_eq!(tray.connection.state, TrayVisualState::Warning);
        assert!(
            ksni::Tray::tool_tip(&tray)
                .description
                .ends_with("(offline)")
        );

        let mut icons = std::collections::HashSet::new();
        for icon in [disconnected, connected, active, warning] {
            assert_eq!((icon.width, icon.height), (32, 32));
            assert_eq!(icon.data.len(), 32 * 32 * 4);
            assert!(icon.data.iter().step_by(4).any(|alpha| *alpha == 255));
            assert!(icons.insert(icon.data));
        }
    }

    #[test]
    fn rotation_failure_overrides_an_online_exit_node() {
        use slipway_core::tailscale::{ActiveExitNode, NodeId};
        let mut snapshot = crate::state::tests::snapshot(BackendState::Running);
        snapshot.exit_node = Some(ActiveExitNode {
            id: NodeId::new("exit"),
            online: true,
        });
        let mut state = TailnetState {
            daemon: Daemon::Ready(snapshot.into()),
            next_rotation: Some(jiff::Timestamp::UNIX_EPOCH),
            ..Default::default()
        };
        assert!(
            TrayConnection::from(&state)
                .status
                .contains("Next rotation:")
        );
        state.rotation.last_failed = true;
        state.rotation.last_status = Some("No online candidates".into());
        let connection = TrayConnection::from(&state);
        assert_eq!(connection.state, TrayVisualState::Warning);
        assert_eq!(
            connection.status,
            "Running\nExit node: exit\nNo online candidates"
        );
    }

    #[test]
    fn a_pause_left_over_from_before_disabling_rotation_is_not_shown() {
        let mut state = TailnetState {
            daemon: Daemon::Ready(crate::state::tests::snapshot(BackendState::Running).into()),
            rotation_enabled: true,
            ..Default::default()
        };
        state.rotation.paused = true;
        assert!(
            TrayConnection::from(&state)
                .status
                .contains("Rotation paused")
        );

        state.rotation_enabled = false;
        assert_eq!(TrayConnection::from(&state).status, "Running");
    }

    #[test]
    fn unavailable_daemon_explains_the_warning() {
        let state = TailnetState {
            daemon: Daemon::Unavailable,
            ..Default::default()
        };
        let connection = TrayConnection::from(&state);
        assert_eq!(connection.state, TrayVisualState::Warning);
        assert_eq!(connection.status, state.status_label());
    }

    #[test]
    fn read_only_menu_updates_the_label_and_disables_the_action() {
        let (commands, _rx) = unbounded();
        let mut tray = KsniTray::new(&TailnetState::default(), commands);
        let state = TailnetState {
            daemon: crate::state::Daemon::Ready(
                crate::state::tests::snapshot(slipway_core::tailscale::BackendState::Running)
                    .into(),
            ),
            want_running: Some(true),
            operator_required: true,
            ..TailnetState::default()
        };
        tray.connection = TrayConnection::from(&state);

        let connection = ksni::Tray::menu(&tray)
            .into_iter()
            .find_map(|item| match item {
                MenuItem::Standard(item) if item.label == "Disconnect" => Some(item),
                _ => None,
            })
            .expect("expected connection menu item");
        assert!(!connection.enabled);
        // Can't act, so the menu reads like the disconnected one: no Rotate Now.
        assert!(!menu_labels(&tray).iter().any(|label| label == "Rotate Now"));
        assert_eq!(tray.connection.state, TrayVisualState::Warning);
        assert!(
            ksni::Tray::tool_tip(&tray)
                .description
                .contains("operator access required")
        );
    }

    #[test]
    fn router_opens_focuses_and_quits() {
        let mut router = Router::new(false);

        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::OpenWindow
        );
        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::FocusWindow
        );

        router.window_closed();
        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::OpenWindow
        );

        assert_eq!(router.apply(TrayCommand::Quit), TrayAction::Quit);
    }

    #[test]
    fn window_manager_close_reopens_instead_of_focusing() {
        // Alt+F4 and the taskbar Close reach the app as a plain window
        // removal; main's on_window_closed observer calls window_closed()
        // for them just like the title bar button does.
        let mut router = Router::new(true);

        router.window_closed();

        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::OpenWindow
        );
    }

    #[test]
    fn a_failed_open_lets_the_tray_try_again() {
        // main's failure path reports the never-opened window as closed, so
        // the next Open Slipway must open rather than focus.
        let mut router = Router::new(false);

        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::OpenWindow
        );
        router.window_closed();

        assert_eq!(
            router.apply(TrayCommand::OpenWindow),
            TrayAction::OpenWindow
        );
    }

    #[test]
    fn router_passes_non_window_commands_through() {
        let mut router = Router::new(true);
        assert_eq!(
            router.apply(TrayCommand::ToggleConnect(Action::Connect)),
            TrayAction::ToggleConnection(Action::Connect)
        );
        assert_eq!(router.apply(TrayCommand::RotateNow), TrayAction::RotateNow);
        assert!(router.window_open);
    }

    /// A fake backend proving the app drives any `TrayBackend` through the
    /// same channel-and-router path, not just the ksni one.
    struct MockTray {
        commands: Sender<TrayCommand>,
        spawned: Arc<AtomicBool>,
    }

    impl TrayBackend for MockTray {
        type Handle = MockHandle;

        fn spawn(self) -> Result<Self::Handle> {
            self.spawned.store(true, Ordering::SeqCst);
            Ok(MockHandle {
                commands: self.commands,
                running: self.spawned,
            })
        }

        fn shutdown(handle: MockHandle) {
            handle.running.store(false, Ordering::SeqCst);
        }
    }

    struct MockHandle {
        running: Arc<AtomicBool>,
        commands: Sender<TrayCommand>,
    }

    impl MockHandle {
        /// Simulate the user picking `command` from the menu.
        fn choose(&self, command: TrayCommand) {
            self.commands.try_send(command).ok();
        }
    }

    #[test]
    fn saved_tray_preference_controls_registration_and_close_behavior() {
        use crate::config_store::ConfigStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut store = ConfigStore::load_from(path.clone());
        let (commands, _received) = unbounded();
        let running = Arc::new(AtomicBool::new(false));
        let mut handle = None;
        let mut toggle = |enabled| {
            store
                .edit_settings(|settings| settings.tray_enabled = enabled)
                .unwrap();
            let saved = ConfigStore::load_from(path.clone());
            assert_eq!(saved.config().tray_enabled, enabled);
            let backend = MockTray {
                commands: commands.clone(),
                spawned: running.clone(),
            };
            configure(&mut handle, saved.config().tray_enabled, backend)
        };

        assert_eq!(toggle(true), QuitMode::Explicit);
        assert!(running.load(Ordering::SeqCst));
        let disabled = toggle(false);
        assert_eq!(disabled, QuitMode::LastWindowClosed);
        assert!(!running.load(Ordering::SeqCst));
        assert!(show_at_startup(true, disabled));
        assert!(!show_at_startup(true, toggle(true)));
        assert!(running.load(Ordering::SeqCst));
    }

    #[test]
    fn commands_from_a_mock_backend_drive_the_router() {
        let (commands, received) = unbounded();
        let spawned = Arc::new(AtomicBool::new(false));
        let backend = MockTray {
            commands,
            spawned: spawned.clone(),
        };

        let handle = backend.spawn().unwrap();
        assert!(spawned.load(Ordering::SeqCst));

        handle.choose(TrayCommand::OpenWindow);
        handle.choose(TrayCommand::OpenWindow);
        handle.choose(TrayCommand::Quit);

        let mut router = Router::new(false);
        let mut actions = Vec::new();
        while let Ok(command) = received.try_recv() {
            actions.push(router.apply(command));
        }
        assert_eq!(
            actions,
            [
                TrayAction::OpenWindow,
                TrayAction::FocusWindow,
                TrayAction::Quit
            ]
        );
    }
}
