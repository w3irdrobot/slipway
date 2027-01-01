//! Slipway: a Linux tray and desktop app for a Tailscale tailnet.

mod autostart;
mod cli;
mod config_store;
mod icon;
mod notifier;
mod state;
mod tailscale_runner;
mod tray;
mod ui;

use std::{cell::RefCell, rc::Rc};

use clap::Parser as _;
use gpui_kit::{App, AppContext as _, AsyncApp, Entity, QuitMode};
use log::error;
use slipway_core::ipc::{self, Launch};
use tokio::sync::watch;

use crate::config_store::ConfigStore;
use crate::state::{Daemon, TailnetState};
use crate::tray::{Router, TrayAction};

// Slipway uses Lucide icons outside the default GPUI component set.
fn app_assets() -> impl gpui_kit::AssetSource {
    gpui_kit::assets::AllAssets
}

fn main() -> Result<(), String> {
    // gpui reports window and renderer failures through the `log` crate;
    // without a listener they vanish, and a window that never opens looks
    // like a silent no-op. Default to `warn` so startup stays quiet but
    // failures print; `RUST_LOG` overrides.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let cli = cli::Cli::parse();

    let command = match cli.command {
        Some(cli::Command::Rotate) => ipc::Command::RotateNow,
        None => ipc::Command::OpenWindow,
    };
    let Launch::Primary(instance) = ipc::launch(command).map_err(|err| err.to_string())? else {
        return Ok(());
    };
    if command == ipc::Command::RotateNow {
        return tailscale_runner::rotation::standalone();
    }

    // Keep the instance lock for the GUI lifetime even if the controller exits.
    let listener = instance.listen().map_err(|err| err.to_string())?;
    gpui_kit::application()
        .with_assets(app_assets())
        .run(move |cx: &mut App| {
            ui::style::init(cx);
            if cli.autostart_managed {
                cx.set_global(autostart::Managed);
            }

            let (actions, action_rx) = async_channel::unbounded();
            let (commands, command_rx) = async_channel::unbounded();
            let mut config_store = ConfigStore::load_default();
            config_store.watch_changes(actions.clone());
            let updates =
                tailscale_runner::start(action_rx, &config_store, listener, commands.clone());
            let config = cx.new(|_| config_store);
            let initial_state = match &updates {
                Ok(_) => TailnetState::default(),
                Err(error) => {
                    error!("could not start the Tailscale controller: {error}");
                    TailnetState {
                        daemon: Daemon::Unavailable,
                        problem: Some("Could not start the Tailscale controller."),
                        ..TailnetState::default()
                    }
                }
            };
            let tailnet = ui::Tailnet {
                state: cx.new(|_| initial_state),
                actions,
            };

            let state = tailnet.state.clone();
            let tray_updates = updates.as_ref().ok().cloned();
            let mut handle = None;
            let mut tray_sync = None;
            let mut configure_tray = move |config: Entity<ConfigStore>, cx: &mut App| {
                let enabled = config.read(cx).config().tray_enabled;
                let backend = tray::KsniTray::new(state.read(cx), commands.clone());
                let mode = tray::configure(&mut handle, enabled, backend);
                cx.set_quit_mode(mode);
                if !enabled {
                    tray_sync.take();
                } else if tray_sync.is_none()
                    && let (Some(handle), Some(updates)) = (&handle, &tray_updates)
                {
                    tray_sync = Some(
                        cx.background_executor()
                            .spawn(tray::sync_connection(handle.clone(), updates.clone())),
                    );
                }
                mode
            };

            let mode = configure_tray(config.clone(), cx);
            let show_window = tray::show_at_startup(cli.minimized, mode);
            let router = Rc::new(RefCell::new(Router::new(show_window)));
            let closing_router = router.clone();
            cx.on_window_closed(move |_, _| {
                closing_router.borrow_mut().window_closed();
            })
            .detach();
            cx.observe(&config, move |config, cx| {
                configure_tray(config, cx);
            })
            .detach();

            if show_window {
                let on_failure = if mode == QuitMode::Explicit {
                    OpenFailure::KeepRunning
                } else {
                    OpenFailure::Exit
                };
                open_window_or_recover(&tailnet, &config, &router, on_failure, cx);
            }

            if let Ok(updates) = updates {
                let state = tailnet.state.clone();
                let config_updates = config.clone();
                cx.spawn(async move |cx| {
                    apply_tailscale_updates(updates, state, config_updates, cx).await
                })
                .detach();
            }
            cx.spawn(async move |cx| {
                dispatch_tray_commands(command_rx, router, tailnet, config, cx).await
            })
            .detach();
        });
    Ok(())
}

/// What the app does when opening the main window fails.
#[derive(Clone, Copy)]
enum OpenFailure {
    /// Stay running: the tray can open the window again.
    KeepRunning,
    /// Exit: without a tray nothing can ever reopen the window, and the
    /// app would sit headless with no way to see or quit it.
    Exit,
}

/// Opens the main window; if that fails, says why and tells the router the
/// window is closed, so "Open Slipway" tries again instead of focusing a
/// window that does not exist.
fn open_window_or_recover(
    tailnet: &ui::Tailnet,
    config: &Entity<ConfigStore>,
    router: &Rc<RefCell<Router>>,
    on_failure: OpenFailure,
    cx: &mut App,
) {
    let open = ui::open_main_window(tailnet.clone(), config.clone(), cx);
    let router = router.clone();
    cx.spawn(async move |_| {
        if let Err(error) = open.await {
            error!("could not open the main window: {error}");
            router.borrow_mut().window_closed();
            if let OpenFailure::Exit = on_failure {
                std::process::exit(1);
            }
        }
    })
    .detach();
}

async fn apply_tailscale_updates(
    mut updates: watch::Receiver<TailnetState>,
    state: Entity<TailnetState>,
    config: Entity<ConfigStore>,
    cx: &mut AsyncApp,
) {
    while updates.changed().await.is_ok() {
        let latest = updates.borrow_and_update().clone();
        if let Some(allow) = latest.confirmed_lan_preference {
            config.update(cx, |store, cx| {
                if store.config().allow_lan_access != allow && store.can_save() {
                    store.set_allow_lan_access(allow);
                    cx.notify();
                }
            });
        }
        state.update(cx, |state, cx| {
            *state = latest;
            cx.notify();
        });
    }
}

async fn dispatch_tray_commands(
    commands: async_channel::Receiver<tray::TrayCommand>,
    router: Rc<RefCell<Router>>,
    tailnet: ui::Tailnet,
    config: Entity<ConfigStore>,
    cx: &mut AsyncApp,
) {
    while let Ok(command) = commands.recv().await {
        let action = router.borrow_mut().apply(command);
        match action {
            TrayAction::OpenWindow => {
                cx.update(|cx| {
                    open_window_or_recover(&tailnet, &config, &router, OpenFailure::KeepRunning, cx)
                });
            }
            TrayAction::FocusWindow => {
                cx.update(ui::activate_main_window);
            }
            TrayAction::ToggleConnection(action) => {
                let _ = tailnet.actions.try_send(action);
            }
            TrayAction::RotateNow => {
                let _ = tailnet.actions.try_send(crate::state::Action::RotateNow);
            }
            TrayAction::Quit => {
                cx.update(|cx| cx.quit());
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AssetSource as _, assets::IconName};

    #[test]
    fn the_window_can_load_group_and_connection_icons() {
        let assets = super::app_assets();
        for icon in [
            IconName::Pin,
            IconName::Pencil,
            IconName::Trash,
            IconName::X,
            IconName::ShieldCheck,
            IconName::ShieldOff,
            IconName::LogIn,
        ] {
            let path = icon.path();
            assert!(assets.load(&path).unwrap().is_some(), "{path}");
        }
    }
}
