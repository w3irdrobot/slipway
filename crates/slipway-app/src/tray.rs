//! The status-area tray: a platform seam (decision D-004) plus the Linux
//! `ksni` backend, and the router that turns tray commands into app actions.

use async_channel::Sender;
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};
use slipway_core::tailscale::BackendState;
use slipway_core::{ConnectionState, Result, SlipwayError};
use tokio::sync::watch;

use crate::state::{Action, TailnetState};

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
    /// Placeholder until the rotation engine lands (ticket 004).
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
}

impl ksni::Tray for KsniTray {
    fn id(&self) -> String {
        "slipway".into()
    }

    fn title(&self) -> String {
        "Slipway".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Slipway".into(),
            description: self.connection.status.into(),
            ..Default::default()
        }
    }

    fn icon_name(&self) -> String {
        let name = match self.connection.state {
            ConnectionState::Disconnected => "network-disconnect",
            ConnectionState::Connected => "network-vpn",
            ConnectionState::ExitNodeActive => "security-high",
        };
        name.into()
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let command = TrayCommand::ToggleConnect(self.connection.action.clone());
        let mut connection = standard_item(self.connection.action.label(), command);
        connection.enabled = self.connection.enabled;
        vec![
            MenuItem::Standard(connection),
            menu_item("Rotate Now", TrayCommand::RotateNow),
            menu_item("Open Slipway", TrayCommand::OpenWindow),
            menu_item("Quit", TrayCommand::Quit),
        ]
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

#[derive(Clone, PartialEq, Eq)]
struct TrayConnection {
    state: ConnectionState,
    action: Action,
    enabled: bool,
    status: &'static str,
}

impl From<&TailnetState> for TrayConnection {
    fn from(state: &TailnetState) -> Self {
        let action = state.connection_action();
        let enabled = state.allows(&action);
        let running = state
            .snapshot()
            .filter(|snapshot| snapshot.backend_state == BackendState::Running);
        let connection_state = match running {
            Some(snapshot) if snapshot.exit_node.is_some() => ConnectionState::ExitNodeActive,
            Some(_) => ConnectionState::Connected,
            None => ConnectionState::Disconnected,
        };
        Self {
            state: connection_state,
            action,
            enabled,
            status: state.status_label(),
        }
    }
}

pub async fn sync_connection(
    handle: ksni::blocking::Handle<KsniTray>,
    mut updates: watch::Receiver<TailnetState>,
) {
    let mut previous = TrayConnection::from(&TailnetState::default());
    while updates.changed().await.is_ok() {
        let connection = TrayConnection::from(&*updates.borrow_and_update());
        if connection != previous {
            let next = connection.clone();
            if handle.update(|tray| tray.connection = next).is_none() {
                break;
            }
            previous = connection;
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

    #[test]
    fn menu_lists_exactly_the_four_planned_entries() {
        let (commands, _rx) = unbounded();
        let tray = KsniTray::new(&TailnetState::default(), commands);

        let labels: Vec<String> = ksni::Tray::menu(&tray)
            .into_iter()
            .map(|item| match item {
                MenuItem::Standard(item) => item.label,
                MenuItem::Separator => panic!("separator in the menu"),
                MenuItem::Checkmark(_) => panic!("checkmark in the menu"),
                MenuItem::SubMenu(_) => panic!("submenu in the menu"),
                MenuItem::RadioGroup(_) => panic!("radio group in the menu"),
            })
            .collect();

        assert_eq!(labels, ["Connect", "Rotate Now", "Open Slipway", "Quit"]);
    }

    #[test]
    fn activating_each_menu_entry_sends_its_command() {
        let (commands, received) = unbounded();
        let mut tray = KsniTray::new(&TailnetState::default(), commands);

        for item in ksni::Tray::menu(&tray) {
            let MenuItem::Standard(item) = item else {
                panic!("unexpected non-standard menu entry");
            };
            (item.activate)(&mut tray);
        }

        let mut dispatched = Vec::new();
        while let Ok(command) = received.try_recv() {
            dispatched.push(command);
        }
        assert_eq!(
            dispatched,
            [
                TrayCommand::ToggleConnect(Action::Connect),
                TrayCommand::RotateNow,
                TrayCommand::OpenWindow,
                TrayCommand::Quit
            ]
        );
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
        assert_eq!(ksni::Tray::icon_name(&tray), "network-disconnect");

        status.backend_state = BackendState::Running;
        state.daemon = Daemon::Ready(status.clone().into());
        state.want_running = Some(true);
        tray.connection = TrayConnection::from(&state);
        assert_eq!(ksni::Tray::icon_name(&tray), "network-vpn");

        status.exit_node = Some(ActiveExitNode {
            id: NodeId::new("exit-node"),
            online: true,
        });
        state.daemon = Daemon::Ready(status.into());
        let with_exit_node = TrayConnection::from(&state);
        assert!(with_exit_node != tray.connection);
        tray.connection = with_exit_node;
        assert_eq!(ksni::Tray::icon_name(&tray), "security-high");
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

        let MenuItem::Standard(connection) = &ksni::Tray::menu(&tray)[0] else {
            panic!("expected connection menu item");
        };
        assert_eq!(connection.label, "Disconnect");
        assert!(!connection.enabled);
        assert_eq!(ksni::Tray::tool_tip(&tray).description, "Running");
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
            })
        }
    }

    struct MockHandle {
        commands: Sender<TrayCommand>,
    }

    impl MockHandle {
        /// Simulate the user picking `command` from the menu.
        fn choose(&self, command: TrayCommand) {
            self.commands.try_send(command).ok();
        }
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
