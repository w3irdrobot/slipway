//! Rotation controls share the same config and controller as the tray.

use super::Tailnet;
use crate::state::{TailnetState, local_time};
use crate::{autostart, config_store::ConfigStore, state::Action};
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, prelude::FluentBuilder as _,
};
use jiff::Timestamp;
use slipway_core::config::{RotationConfig, RotationStrategy, SlipwayConfig};
use slipway_core::rotation::Schedule;

pub struct SettingsView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    schedule: Entity<InputState>,
    autostart: bool,
    autostart_error: Option<String>,
    _subscriptions: [Subscription; 3],
}

fn with_schedule(mut rotation: RotationConfig, value: &str) -> RotationConfig {
    rotation.interval = Some(value.to_owned());
    rotation.cron = None;
    if value.contains(char::is_whitespace) && Schedule::parse(&rotation).is_err() {
        rotation.cron = rotation.interval.take();
    }
    rotation
}

/// A pause saved before rotation was disabled stays in state.toml, so it only
/// shows while rotation is enabled.
fn schedule_status(rotation: &RotationConfig, state: &TailnetState) -> String {
    if rotation.enabled && state.rotation.paused {
        return "Rotation paused".to_owned();
    }
    let next = state
        .next_rotation
        .map(local_time)
        .unwrap_or_else(|| "Off".into());
    format!("Next rotation: {next}")
}

impl SettingsView {
    pub fn new(
        tailnet: Tailnet,
        config: Entity<ConfigStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rotation = &config.read(cx).config().rotation;
        let initial = rotation
            .interval
            .clone()
            .or_else(|| rotation.cron.clone())
            .unwrap_or_else(|| "15m".into());
        let schedule = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("15m or */15 * * * *")
                .default_value(initial)
        });
        let subscriptions = [
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.observe(&config, |_, _, cx| cx.notify()),
            cx.subscribe(&schedule, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let login = autostart::entry().and_then(|path| Ok(autostart::enabled(&path)?));
        Self {
            autostart: login.as_ref().is_ok_and(|enabled| *enabled),
            autostart_error: login.err().map(|err| err.to_string()),
            tailnet,
            config,
            schedule,
            _subscriptions: subscriptions,
        }
    }

    fn draft(&self, cx: &Context<Self>) -> RotationConfig {
        let raw = self.schedule.read(cx).value();
        with_schedule(self.config.read(cx).config().rotation.clone(), raw.trim())
    }

    fn save(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut SlipwayConfig)) {
        self.config.update(cx, |store, cx| {
            if let Err(error) = store.edit_settings(change) {
                log::warn!("Cannot update settings: {error}");
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.config.read(cx);
        let settings = store.config();
        let rotation = &settings.rotation;
        let state = self.tailnet.state.read(cx);
        let paused = state.rotation.paused;
        let actions = self.tailnet.actions.clone();
        let rotate = actions.clone();
        let draft = self.draft(cx);
        let preview = Schedule::parse(&draft).and_then(|schedule| schedule.next(Timestamp::now()));
        let validation = match &preview {
            Ok(next) => format!("Schedule preview: {}", local_time(*next)),
            Err(message) => message.clone(),
        };
        let writable = store.can_save();
        let mut groups = h_flex().flex_wrap().gap_1();
        let names = std::iter::once(None).chain(
            settings
                .exit_node_groups
                .iter()
                .map(|group| Some(group.name.clone())),
        );
        for (index, name) in names.enumerate() {
            groups = groups.child(
                Button::new(("rotation-group", index))
                    .small()
                    .outline()
                    .label(name.clone().unwrap_or_else(|| "All exit nodes".into()))
                    .when(rotation.group == name, |button| button.primary())
                    .disabled(!writable)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.save(cx, |config| config.rotation.group = name.clone())
                    })),
            );
        }
        let mut strategies = h_flex().gap_2().child("Selection");
        for (id, label, strategy) in [
            ("random", "Random", RotationStrategy::Random),
            ("round-robin", "Round robin", RotationStrategy::RoundRobin),
        ] {
            strategies = strategies.child(
                Button::new(id)
                    .small()
                    .outline()
                    .label(label)
                    .disabled(!writable)
                    .when(rotation.strategy == strategy, |button| button.primary())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.save(cx, |config| config.rotation.strategy = strategy);
                    })),
            );
        }
        let mut content = v_flex()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Switch::new("enable-rotation")
                            .small()
                            .label("Schedule rotation")
                            .checked(rotation.enabled)
                            .disabled(!writable || (!rotation.enabled && preview.is_err()))
                            .on_change(cx.listener(move |view, enabled: &bool, _, cx| {
                                let mut draft = view.draft(cx);
                                draft.enabled = *enabled;
                                view.save(cx, |settings| {
                                    if *enabled {
                                        settings.rotation = draft;
                                    } else {
                                        settings.rotation.enabled = false;
                                    }
                                });
                            })),
                    )
                    .child(
                        Button::new("pause-rotation")
                            .small()
                            .outline()
                            .disabled(!rotation.enabled && !paused)
                            .label(if paused { "Resume" } else { "Pause" })
                            .on_click(move |_, _, _| {
                                let _ = actions.try_send(Action::PauseRotation(!paused));
                            }),
                    )
                    .child(
                        Button::new("rotate-now")
                            .small()
                            .primary()
                            .label("Rotate Now")
                            .disabled(!writable || state.operator_required)
                            .on_click(move |_, _, _| {
                                let _ = rotate.try_send(Action::RotateNow);
                            }),
                    ),
            )
            .child(schedule_status(rotation, state))
            .children(
                rotation
                    .group
                    .as_ref()
                    .filter(|name| {
                        !settings
                            .exit_node_groups
                            .iter()
                            .any(|group| group.name.eq_ignore_ascii_case(name))
                    })
                    .map(|name| format!("Group {name} is missing. Select a group to rotate.")),
            )
            .child(format!(
                "Last switch: {}",
                state
                    .rotation
                    .last_rotated_at
                    .map(local_time)
                    .unwrap_or_else(|| "Never".into())
            ))
            .children(state.rotation.last_status.clone())
            .children(store.load_error().map(str::to_owned))
            .children(store.save_error().map(str::to_owned))
            .child("Exit node group")
            .child(groups)
            .child(strategies)
            .child("Interval (15m, 2h) or five-field cron in local time")
            .child(
                h_flex()
                    .gap_2()
                    .child(Input::new(&self.schedule).small())
                    .child(
                        Button::new("apply-schedule")
                            .small()
                            .label("Save schedule")
                            .disabled(!writable || preview.is_err())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.save(cx, |config| config.rotation = draft.clone())
                            })),
                    ),
            )
            .child(validation)
            .child("Desktop")
            .child(
                Switch::new("tray-icon")
                    .small()
                    .label("Show tray icon and keep running when closed")
                    .checked(settings.tray_enabled)
                    .disabled(!writable)
                    .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                        view.save(cx, |settings| settings.tray_enabled = *enabled);
                    })),
            )
            .child(
                Switch::new("autostart")
                    .small()
                    .label("Start Slipway at login")
                    .checked(self.autostart)
                    .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                        let result = autostart::entry()
                            .and_then(|path| Ok(autostart::set(&path, *enabled)?));
                        match result {
                            Ok(()) => {
                                view.autostart = *enabled;
                                view.autostart_error = None;
                            }
                            Err(err) => view.autostart_error = Some(err.to_string()),
                        }
                        cx.notify();
                    })),
            )
            .children(self.autostart_error.clone())
            .child("Desktop notifications");
        let prefs = &settings.notifications;
        for (id, label, checked) in [
            ("enabled", "Enable notifications", prefs.enabled),
            ("failure", "Errors and skipped rotations", prefs.on_failure),
            ("success", "Successful rotations", prefs.on_rotation),
        ] {
            content = content.child(
                Switch::new(id)
                    .small()
                    .label(label)
                    .checked(checked)
                    .disabled(!writable || (id != "enabled" && !prefs.enabled))
                    .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                        view.save(cx, |settings| {
                            let prefs = &mut settings.notifications;
                            match id {
                                "enabled" => prefs.enabled = *checked,
                                "failure" => prefs.on_failure = *checked,
                                _ => prefs.on_rotation = *checked,
                            }
                        })
                    })),
            );
        }
        content.size_full().overflow_y_scrollbar()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compound_intervals_and_cron_share_the_schedule_field() {
        let interval = with_schedule(RotationConfig::default(), "1h 30m");
        assert!(
            matches!(Schedule::parse(&interval), Ok(Schedule::Interval(duration)) if duration.as_secs() == 5400)
        );
        let cron = with_schedule(interval, "*/15 * * * *");
        assert!(matches!(Schedule::parse(&cron), Ok(Schedule::Cron(_))));
    }

    #[test]
    fn a_pause_left_over_from_before_disabling_rotation_shows_off() {
        let mut state = TailnetState::default();
        state.rotation.paused = true;
        let mut rotation = RotationConfig {
            enabled: true,
            ..RotationConfig::default()
        };
        assert_eq!(schedule_status(&rotation, &state), "Rotation paused");

        rotation.enabled = false;
        assert_eq!(schedule_status(&rotation, &state), "Next rotation: Off");
    }
}
