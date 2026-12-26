//! Best-effort desktop feedback. A missing session bus never undoes a switch.

use std::collections::HashMap;
use std::time::Duration;

use slipway_core::config::NotificationConfig;

pub trait Notifier {
    async fn notify(&self, message: &str);
}

pub struct Desktop;

impl Notifier for Desktop {
    async fn notify(&self, message: &str) {
        match tokio::time::timeout(Duration::from_secs(2), send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::warn!("Desktop notification failed: {error}"),
            Err(_) => log::warn!("Desktop notification timed out"),
        }
    }
}

async fn send(message: &str) -> zbus::Result<()> {
    let bus = zbus::Connection::session().await?;
    let service = "org.freedesktop.Notifications";
    let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    let body = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    bus.call_method(
        Some(service),
        "/org/freedesktop/Notifications",
        Some(service),
        "Notify",
        &(
            "Slipway",
            0u32,
            "",
            "Exit node rotation",
            body,
            Vec::<String>::new(),
            hints,
            -1i32,
        ),
    )
    .await?;
    Ok(())
}

pub async fn report(
    notifier: &impl Notifier,
    settings: &NotificationConfig,
    outcome: &Result<String, String>,
) {
    let (enabled, message) = match outcome {
        Ok(message) => (settings.on_rotation, message),
        Err(error) => {
            log::warn!("Exit node rotation: {error}");
            (settings.on_failure, error)
        }
    };
    if settings.enabled && enabled {
        notifier.notify(message).await;
    }
}
