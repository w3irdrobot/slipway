//! Slipway: a Linux tray and desktop app for a Tailscale tailnet.

mod cli;
mod state;
mod tailscale_runner;
mod tray;
mod ui;

use std::{cell::RefCell, rc::Rc};

use clap::Parser as _;
use gpui_kit::{App, AppContext as _, AsyncApp, Entity, QuitMode};
use tokio::sync::watch;

use crate::state::{Daemon, TailnetState};
use crate::tray::{Router, TrayAction, TrayBackend as _};

fn main() {
    let cli = cli::Cli::parse();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);

            let (actions, action_rx) = async_channel::bounded(1);
            let updates = tailscale_runner::start(action_rx);
            let initial_state = match &updates {
                Ok(_) => TailnetState::default(),
                Err(error) => {
                    eprintln!("slipway: could not start the Tailscale controller ({error})");
                    TailnetState {
                        daemon: Daemon::Unavailable,
                        problem: Some("Could not start the Tailscale controller."),
                        ..TailnetState::default()
                    }
                }
            };
            let (commands, command_rx) = async_channel::unbounded();
            let tray = tray::KsniTray::new(&initial_state, commands);
            let tray_handle = match tray.spawn() {
                Ok(handle) => Some(handle),
                Err(error) => {
                    eprintln!("slipway: tray icon unavailable ({error}); running without it");
                    None
                }
            };
            let tailnet = ui::Tailnet {
                state: cx.new(|_| initial_state),
                actions,
            };

            // Without a tray there would be nothing to reopen the window.
            let tray_running = tray_handle.is_some();
            let show_window = !cli.minimized || !tray_running;
            let router = Rc::new(RefCell::new(Router::new(show_window)));
            if tray_running {
                cx.set_quit_mode(QuitMode::Explicit);
                let closing_router = router.clone();
                cx.on_window_closed(move |_, _| {
                    closing_router.borrow_mut().window_closed();
                })
                .detach();
            }

            if show_window {
                ui::open_main_window(tailnet.clone(), cx);
            }

            if let Ok(updates) = updates {
                let state = tailnet.state.clone();
                if let Some(tray) = tray_handle.clone() {
                    cx.background_executor()
                        .spawn(tray::sync_connection(tray, updates.clone()))
                        .detach();
                }
                cx.spawn(async move |cx| apply_tailscale_updates(updates, state, cx).await)
                    .detach();
            }
            cx.spawn(async move |cx| {
                dispatch_tray_commands(command_rx, router, tray_handle, tailnet, cx).await
            })
            .detach();
        });
}

async fn apply_tailscale_updates(
    mut updates: watch::Receiver<TailnetState>,
    state: Entity<TailnetState>,
    cx: &mut AsyncApp,
) {
    while updates.changed().await.is_ok() {
        let latest = updates.borrow_and_update().clone();
        state.update(cx, |state, cx| {
            *state = latest;
            cx.notify();
        });
    }
}

async fn dispatch_tray_commands(
    commands: async_channel::Receiver<tray::TrayCommand>,
    router: Rc<RefCell<Router>>,
    tray_handle: Option<ksni::blocking::Handle<tray::KsniTray>>,
    tailnet: ui::Tailnet,
    cx: &mut AsyncApp,
) {
    while let Ok(command) = commands.recv().await {
        let action = router.borrow_mut().apply(command);
        match action {
            TrayAction::OpenWindow => {
                cx.update(|cx| ui::open_main_window(tailnet.clone(), cx));
            }
            TrayAction::FocusWindow => {
                cx.update(ui::activate_main_window);
            }
            TrayAction::ToggleConnection(action) => {
                let _ = tailnet.actions.try_send(action);
            }
            TrayAction::RotateNow => {
                eprintln!("slipway: rotate-now lands with the rotation engine");
            }
            TrayAction::Quit => {
                if let Some(handle) = &tray_handle {
                    handle.shutdown();
                }
                cx.update(|cx| cx.quit());
                break;
            }
        }
    }
}
