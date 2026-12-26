//! Rotation controls share the same config and controller as the tray.

use super::{Tailnet, style};
use crate::state::{TailnetState, device_name};
use crate::{autostart, config_store::ConfigStore, state::Action};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    scroll::ScrollableElement as _,
    select::{Select, SelectEvent, SelectItem, SelectState},
    switch::Switch,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use jiff::Timestamp;
use slipway_core::config::{Appearance, RotationConfig, RotationStrategy, SlipwayConfig};
use slipway_core::rotation::Schedule;

#[derive(Clone)]
struct GroupOption(Option<String>);

impl SelectItem for GroupOption {
    type Value = Option<String>;
    fn title(&self) -> SharedString {
        self.0
            .clone()
            .unwrap_or_else(|| "All exit nodes".into())
            .into()
    }
    fn value(&self) -> &Self::Value {
        &self.0
    }
}

fn groups(settings: &SlipwayConfig) -> Vec<GroupOption> {
    std::iter::once(GroupOption(None))
        .chain(
            settings
                .exit_node_groups
                .iter()
                .map(|group| GroupOption(Some(group.name.clone()))),
        )
        .collect()
}

fn group_index(settings: &SlipwayConfig) -> Option<IndexPath> {
    match &settings.rotation.group {
        None => Some(IndexPath::new(0)),
        Some(name) => settings
            .exit_node_groups
            .iter()
            .position(|g| g.name.eq_ignore_ascii_case(name))
            .map(|i| IndexPath::new(i + 1)),
    }
}

fn strategy_index(strategy: RotationStrategy) -> IndexPath {
    IndexPath::new(match strategy {
        RotationStrategy::Random => 0,
        RotationStrategy::RoundRobin => 1,
    })
}

pub struct SettingsView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    schedule: Entity<InputState>,
    group: Entity<SelectState<Vec<GroupOption>>>,
    strategy: Entity<SelectState<Vec<String>>>,
    autostart: bool,
    autostart_error: Option<String>,
    _subscriptions: [Subscription; 5],
}

fn with_schedule(mut rotation: RotationConfig, value: &str) -> RotationConfig {
    rotation.interval = Some(value.to_owned());
    rotation.cron = None;
    if value.contains(char::is_whitespace) && Schedule::parse(&rotation).is_err() {
        rotation.cron = rotation.interval.take();
    }
    rotation
}

fn pause_label(rotation: &RotationConfig, state: &TailnetState) -> &'static str {
    if rotation.enabled && state.rotation.paused {
        "Resume"
    } else {
        "Pause"
    }
}

fn local_time(timestamp: Timestamp) -> String {
    let local = timestamp.to_zoned_datetime(jiff::tz::TimeZone::system());
    let today = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .date();
    local
        .strftime(if local.date() == today {
            "Today %H:%M"
        } else {
            "%b %d %H:%M"
        })
        .to_string()
}

fn schedule_status(rotation: &RotationConfig, state: &TailnetState) -> String {
    if !rotation.enabled {
        return "Off".into();
    }
    if state.rotation.paused {
        return "Rotation paused".into();
    }
    let Some(next) = state.next_rotation else {
        return "Off".into();
    };
    let time = local_time(next);
    if super::connected(state) {
        time
    } else {
        format!("{time} · skipped while disconnected")
    }
}

fn row(label: &'static str, help: &'static str, control: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .gap_1()
        .px(px(16.))
        .min_h(px(52.))
        .border_t_1()
        .border_color(cx.theme().border)
        .child(label)
        .child(style::info(label, help, cx))
        .child(div().flex_1())
        .child(control)
}

fn section(label: &'static str, cx: &App) -> Div {
    style::card(cx)
        .flex_none()
        .child(h_flex().px(px(16.)).h(px(44.)).child(style::heading(label)))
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
        let settings = config.read(cx).config();
        let items = groups(settings);
        let selected = group_index(settings);
        let strategy_row = strategy_index(settings.rotation.strategy);
        let group = cx.new(|cx| SelectState::new(items, selected, window, cx));
        let strategy = cx.new(|cx| {
            SelectState::new(
                vec![String::from("Random"), String::from("Round robin")],
                Some(strategy_row),
                window,
                cx,
            )
        });
        let subscriptions = [
            cx.subscribe(
                &group,
                |view, _, event: &SelectEvent<Vec<GroupOption>>, cx| {
                    if let SelectEvent::Confirm(Some(name)) = event {
                        view.save(cx, |s| s.rotation.group = name.clone());
                    }
                },
            ),
            cx.subscribe(
                &strategy,
                |view, _, event: &SelectEvent<Vec<String>>, cx| {
                    if let SelectEvent::Confirm(Some(name)) = event {
                        view.save(cx, |s| {
                            s.rotation.strategy = if name == "Random" {
                                RotationStrategy::Random
                            } else {
                                RotationStrategy::RoundRobin
                            }
                        });
                    }
                },
            ),
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.observe_in(&config, window, |view, config, window, cx| {
                let settings = config.read(cx).config();
                let items = groups(settings);
                let selected = group_index(settings);
                let strategy = strategy_index(settings.rotation.strategy);
                view.group.update(cx, |state, cx| {
                    state.set_items(items, window, cx);
                    state.set_selected_index(selected, window, cx);
                });
                view.strategy.update(cx, |state, cx| {
                    state.set_selected_index(Some(strategy), window, cx)
                });
                cx.notify();
            }),
            cx.subscribe(&schedule, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let login = autostart::entry().and_then(|path| Ok(autostart::enabled(&path)?));
        Self {
            autostart: login.as_ref().is_ok_and(|enabled| *enabled),
            autostart_error: login.err().map(|err| err.to_string()),
            tailnet,
            config,
            schedule,
            group,
            strategy,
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
    fn rotation_status(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let rotation = &store.config().rotation;
        let state = self.tailnet.state.read(cx);
        let actions = self.tailnet.actions.clone();
        let rotate = actions.clone();
        let paused = state.rotation.paused;
        let mut last = state
            .rotation
            .last_rotated_at
            .map(local_time)
            .unwrap_or_else(|| "Never".into());
        if let Some(id) = &state.rotation.last_node_id
            && let Some(peer) = state
                .snapshot()
                .and_then(|s| s.peers.iter().find(|p| p.id == *id))
        {
            last.push_str(" · to ");
            last.push_str(device_name(peer));
        }
        h_flex()
            .gap_2()
            .rounded(px(10.))
            .p_3()
            .bg(if super::connected(state) {
                cx.theme().list_active
            } else {
                cx.theme().sidebar
            })
            .child(style::fact(
                "Next rotation",
                schedule_status(rotation, state),
                cx,
            ))
            .child(style::fact("Last switch", last, cx))
            .child(
                Button::new("pause-rotation")
                    .small()
                    .outline()
                    .disabled(!rotation.enabled)
                    .label(pause_label(rotation, state))
                    .on_click(move |_, _, _| {
                        let _ = actions.try_send(Action::PauseRotation(!paused));
                    }),
            )
            .child(
                Button::new("rotate-now")
                    .small()
                    .outline()
                    .label("Rotate now")
                    .disabled(!store.can_save() || state.operator_required)
                    .on_click(move |_, _, _| {
                        let _ = rotate.try_send(Action::RotateNow);
                    }),
            )
    }

    fn rotation(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let settings = store.config();
        let rotation = &settings.rotation;
        let writable = store.can_save();
        let draft = self.draft(cx);
        let preview = Schedule::parse(&draft).and_then(|s| s.next(Timestamp::now()));
        let validation = match &preview {
            Ok(next) => format!("Schedule preview: next run {}", local_time(*next)),
            Err(message) => message.clone(),
        };
        let enable = Switch::new("enable-rotation")
            .small()
            .accessibility_label("Scheduled rotation")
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
            }));
        let group = Select::new(&self.group)
            .small()
            .placeholder("Choose group")
            .disabled(!writable)
            .w(px(200.));
        let strategy = Select::new(&self.strategy)
            .small()
            .disabled(!writable)
            .w(px(200.));
        let schedule = div()
            .w(px(200.))
            .font_family(cx.theme().mono_font_family.clone())
            .child(style::input(&self.schedule, cx).small());
        style::card(cx)
            .flex_none()
            .child(
                h_flex().px(px(16.)).h(px(52.))
                    .justify_between()
                    .child(style::heading("Scheduled rotation"))
                    .child(enable),
            )
            .child(div().px(px(16.)).pb(px(16.)).child(self.rotation_status(store, cx)))
            .when_some(self.tailnet.state.read(cx).rotation.last_status.clone(),|card,text|card.child(div().px(px(16.)).pb(px(8.)).text_color(cx.theme().muted_foreground).child(text)))
            .child(row(
                "Exit node group",
                "Rotation picks from the online nodes in this group.",
                group,
                cx,
            ))
            .when(group_index(settings).is_none(), |col| {
                col.child(div().text_color(cx.theme().warning).child(format!(
                    "Group {} is missing. Select a group to rotate.",
                    rotation.group.as_deref().unwrap_or_default()
                )))
            })
            .child(row(
                "Schedule",
                "An interval like 15m or 1h 30m, or a five-field cron in local time (minute hour day month weekday). 0 */2 * * * = every 2 hours, on the hour.",
                schedule,
                cx,
            ))
            .child(row(
                "Strategy",
                "Random picks any online node. Round robin goes through the group in order.",
                strategy,
                cx,
            ))
            .child(
                h_flex().h(px(52.)).px(px(16.)).border_t_1().border_color(cx.theme().border)
                    .gap_2()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(if preview.is_ok() {
                                cx.theme().muted_foreground
                            } else {
                                cx.theme().danger
                            })
                            .child(validation),
                    )
                    .child(
                        Button::new("apply-schedule")
                            .small()
                            .primary()
                            .label("Save schedule")
                            .disabled(!writable || preview.is_err())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.save(cx, |s| s.rotation = draft.clone())
                            })),
                    ),
            )
    }

    fn app(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let tray = Switch::new("tray-icon")
            .small()
            .accessibility_label("Show tray icon")
            .checked(store.config().tray_enabled)
            .disabled(!store.can_save())
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.tray_enabled = *enabled)
            }));
        let login = Switch::new("autostart")
            .small()
            .accessibility_label("Start Slipway at login")
            .checked(self.autostart)
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                let result =
                    autostart::entry().and_then(|path| Ok(autostart::set(&path, *enabled)?));
                match result {
                    Ok(()) => {
                        view.autostart = *enabled;
                        view.autostart_error = None;
                    }
                    Err(err) => view.autostart_error = Some(err.to_string()),
                }
                cx.notify();
            }));
        section("App", cx)
            .child(row(
                "Show tray icon",
                "Keep Slipway running in the tray when you close the window. Off means closing quits.",
                tray,
                cx,
            ))
            .child(row(
                "Start Slipway at login",
                "Launches minimized to the tray, so rotation starts without opening the window.",
                login,
                cx,
            ))
            .children(self.autostart_error.clone())
    }

    fn appearance(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let settings = store.config();
        let themes = [Appearance::System, Appearance::Light, Appearance::Dark];
        let theme = TabBar::new("theme")
            .segmented()
            .small()
            .children(
                ["System", "Light", "Dark"]
                    .map(|s| Tab::new().label(s).disabled(!store.can_save())),
            )
            .selected_index(
                themes
                    .iter()
                    .position(|t| *t == settings.theme)
                    .unwrap_or_default(),
            )
            .on_click(cx.listener(move |view, index: &usize, _, cx| {
                view.save(cx, |s| s.theme = themes[*index]);
            }));
        let compact = Switch::new("compact")
            .small()
            .accessibility_label("Compact lists")
            .checked(settings.compact_lists)
            .disabled(!store.can_save())
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.compact_lists = *enabled)
            }));
        section("Appearance", cx)
            .child(row(
                "Theme",
                "System follows your Plasma light/dark setting.",
                div().w(px(182.)).child(theme),
                cx,
            ))
            .child(row(
                "Compact lists",
                "Single-line rows for devices and exit nodes. Handy with hundreds of Mullvad servers.",
                compact,
                cx,
            ))
    }

    fn notifications(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let prefs = &store.config().notifications;
        let mut content = style::card(cx).flex_none();
        for (id, label, checked, help) in [
            (
                "enabled",
                "Desktop notifications",
                prefs.enabled,
                "Turn desktop notifications on or off.",
            ),
            (
                "failure",
                "Errors and skipped rotations",
                prefs.on_failure,
                "Tell me when a rotation fails or a group has no online nodes.",
            ),
            (
                "success",
                "Successful rotations",
                prefs.on_rotation,
                "A quiet note each time Slipway switches exit nodes.",
            ),
        ] {
            let control = Switch::new(id)
                .small()
                .accessibility_label(label)
                .checked(checked)
                .disabled(!store.can_save() || (id != "enabled" && !prefs.enabled))
                .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                    view.save(cx, |settings| {
                        let prefs = &mut settings.notifications;
                        match id {
                            "enabled" => prefs.enabled = *checked,
                            "failure" => prefs.on_failure = *checked,
                            _ => prefs.on_rotation = *checked,
                        }
                    })
                }));
            content = content.child(if id == "enabled" {
                h_flex()
                    .px(px(16.))
                    .h(px(44.))
                    .justify_between()
                    .child(style::heading(label))
                    .child(control)
            } else {
                row(label, help, control, cx)
            });
        }
        content
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.config.read(cx);
        v_flex()
            .size_full()
            .p(px(24.))
            .gap(px(20.))
            .child(style::title("Rotation & Settings"))
            .children(store.load_error().map(str::to_owned))
            .children(store.save_error().map(str::to_owned))
            .child(self.rotation(store, cx))
            .child(self.app(store, cx))
            .child(self.appearance(store, cx))
            .child(self.notifications(store, cx))
            .overflow_y_scrollbar()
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

        assert_eq!(pause_label(&rotation, &state), "Resume");
        rotation.enabled = false;
        assert_eq!(pause_label(&rotation, &state), "Pause");
        assert_eq!(schedule_status(&rotation, &state), "Off");
    }
}
