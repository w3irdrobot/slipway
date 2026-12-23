//! Slipway: a Linux tray and desktop app for a Tailscale tailnet.
//!
//! Walking-skeleton scope (ticket 001): a gpui-kit window with three
//! placeholder views, a ksni tray with placeholder actions, and a verified
//! close-to-tray / reopen lifecycle. Tailscale integration lands in
//! ticket 002.

mod cli;
mod tray;
mod ui;

use std::{cell::RefCell, rc::Rc};

use clap::Parser as _;
use gpui_kit::{App, AsyncApp, QuitMode};
use slipway_core::ConnectionState;

use crate::tray::{Router, TrayAction, TrayBackend as _};

fn main() {
    let cli = cli::Cli::parse();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);

            let (commands, command_rx) = async_channel::unbounded::<tray::TrayCommand>();
            let tray = tray::KsniTray::new(ConnectionState::Disconnected, commands);
            let tray_handle = match tray.spawn() {
                Ok(handle) => Some(handle),
                Err(error) => {
                    eprintln!("slipway: tray icon unavailable ({error}); running without it");
                    None
                }
            };

            // Without a tray icon there is nothing to reopen the window from:
            // show the window even when --minimized, and let gpui's default
            // quit mode (quit when the last window closes) end the process.
            // With the tray running, the tray owns the lifecycle instead:
            // gpui's default would quit the app on the last window close,
            // killing the tray, so switch to explicit quits and keep the
            // process alive with zero open windows.
            let tray_running = tray_handle.is_some();
            // No tray means nothing can reopen the window, so --minimized
            // is ignored and closing the window quits the app.
            let show_window = !cli.minimized || !tray_running;
            let router = Rc::new(RefCell::new(Router::new(show_window)));

            if tray_running {
                cx.set_quit_mode(QuitMode::Explicit);
                // Every close path (title bar button, Alt+F4, taskbar
                // Close) removes the window and lands here, keeping the
                // router's window state in step with reality.
                let closing_router = router.clone();
                cx.on_window_closed(move |_, _| {
                    closing_router.borrow_mut().window_closed();
                })
                .detach();
            }

            if show_window {
                ui::open_main_window(cx);
            }

            let loop_router = router.clone();
            cx.spawn(async move |cx| {
                dispatch_tray_commands(command_rx, loop_router, tray_handle, cx).await
            })
            .detach();
        });
}

/// Runs on the main thread alongside the GPUI event loop, turning tray menu
/// choices into window and app actions.
async fn dispatch_tray_commands(
    commands: async_channel::Receiver<tray::TrayCommand>,
    router: Rc<RefCell<Router>>,
    tray_handle: Option<ksni::blocking::Handle<tray::KsniTray>>,
    cx: &mut AsyncApp,
) {
    while let Ok(command) = commands.recv().await {
        match router.borrow_mut().apply(command) {
            TrayAction::OpenWindow => {
                cx.update(ui::open_main_window);
            }
            TrayAction::FocusWindow => {
                cx.update(ui::activate_main_window);
            }
            TrayAction::ToggleConnection => {
                eprintln!("slipway: connect/disconnect lands with the tailscale integration");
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
