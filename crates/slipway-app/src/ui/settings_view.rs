//! Rotation controls share the same config and controller as the tray.

use std::time::Duration;

use super::{Choice, Tailnet, style};
use crate::state::{TailnetState, device_name};
use crate::{autostart, config_store::ConfigStore, state::Action};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath,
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
    SharedString, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
    rems,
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

type Strategies = Vec<Choice<RotationStrategy>>;

pub struct SettingsView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    schedule: Entity<InputState>,
    saved_feedback: Option<Task<()>>,
    group: Entity<SelectState<Vec<GroupOption>>>,
    strategy: Entity<SelectState<Strategies>>,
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
        .min_h(rems(3.5))
        .border_t_1()
        .border_color(cx.theme().border)
        .child(label)
        .child(style::info(label, help, cx))
        .child(div().flex_1())
        .child(control)
}

// Select fills its parent and applies its own width only to the inner trigger.
// Give each field the same footprint so it centers on the right of the row.
fn field(control: impl IntoElement) -> Div {
    div().flex_none().w(rems(16.)).h_8().child(control)
}

fn section(label: &'static str, cx: &App) -> Div {
    style::card(cx).flex_none().child(
        h_flex()
            .px(px(16.))
            .h(rems(3.))
            .child(style::heading(label)),
    )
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
        let selected_strategy = settings.rotation.strategy;
        let group = cx.new(|cx| SelectState::new(items, selected, window, cx));
        let strategy = cx.new(|cx| {
            let items = vec![
                Choice {
                    value: RotationStrategy::Random,
                    label: "Random",
                },
                Choice {
                    value: RotationStrategy::RoundRobin,
                    label: "Round robin",
                },
            ];
            let mut state = SelectState::new(items, None, window, cx);
            state.set_selected_value(&selected_strategy, window, cx);
            state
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
            cx.subscribe(&strategy, |view, _, event: &SelectEvent<Strategies>, cx| {
                if let SelectEvent::Confirm(Some(strategy)) = event {
                    view.save(cx, |s| s.rotation.strategy = *strategy);
                }
            }),
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.observe_in(&config, window, |view, config, window, cx| {
                let settings = config.read(cx).config();
                let items = groups(settings);
                let selected = group_index(settings);
                let strategy = settings.rotation.strategy;
                view.group.update(cx, |state, cx| {
                    state.set_items(items, window, cx);
                    state.set_selected_index(selected, window, cx);
                });
                view.strategy.update(cx, |state, cx| {
                    state.set_selected_value(&strategy, window, cx)
                });
                cx.notify();
            }),
            cx.subscribe(&schedule, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.saved_feedback = None;
                    cx.notify();
                }
            }),
        ];
        let login = if cx.has_global::<autostart::Managed>() {
            Ok(true)
        } else {
            autostart::entry().and_then(|path| Ok(autostart::enabled(&path)?))
        };
        Self {
            autostart: login.as_ref().is_ok_and(|enabled| *enabled),
            autostart_error: login.err().map(|err| err.to_string()),
            tailnet,
            config,
            schedule,
            saved_feedback: None,
            group,
            strategy,
            _subscriptions: subscriptions,
        }
    }

    fn draft(&self, cx: &Context<Self>) -> RotationConfig {
        let raw = self.schedule.read(cx).value();
        with_schedule(self.config.read(cx).config().rotation.clone(), raw.trim())
    }

    fn save(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut SlipwayConfig)) -> bool {
        let result = self.config.update(cx, |store, cx| {
            let result = store.edit_settings(change);
            cx.notify();
            result
        });
        cx.notify();
        if let Err(error) = result {
            log::warn!("Cannot update settings: {error}");
            return false;
        }
        true
    }

    fn save_schedule(&mut self, draft: RotationConfig, cx: &mut Context<Self>) {
        self.saved_feedback = None;
        if !self.save(cx, |settings| settings.rotation = draft) {
            return;
        }
        let timer = cx.background_executor().timer(Duration::from_secs(2));
        self.saved_feedback = Some(cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |view, cx| {
                view.saved_feedback = None;
                cx.notify();
            });
        }));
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
                style::warning_soft(cx)
            })
            .child(style::fact(
                "Next rotation",
                schedule_status(rotation, state),
                cx,
            ))
            .child(style::fact("Last switch", last, cx))
            .child(
                Button::new("pause-rotation")
                    .disabled(!rotation.enabled)
                    .label(pause_label(rotation, state))
                    .on_click(move |_, _, _| {
                        let _ = actions.try_send(Action::PauseRotation(!paused));
                    }),
            )
            .child(
                Button::new("rotate-now")
                    .label("Rotate now")
                    .disabled(!store.can_save() || state.operator_required)
                    .on_click(move |_, _, _| {
                        let _ = rotate.try_send(Action::RotateNow);
                    }),
            )
    }

    fn rotation_switch(
        &self,
        store: &ConfigStore,
        preview: &Result<Timestamp, String>,
        cx: &Context<Self>,
    ) -> Switch {
        let rotation = &store.config().rotation;
        Switch::new("enable-rotation")
            .accessibility_label("Scheduled rotation")
            .checked(rotation.enabled)
            .disabled(!store.can_save() || (!rotation.enabled && preview.is_err()))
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
            }))
    }

    fn schedule_footer(
        &self,
        draft: RotationConfig,
        preview: Result<Timestamp, String>,
        store: &ConfigStore,
        cx: &Context<Self>,
    ) -> Div {
        let validation = match &preview {
            Ok(next) => format!("Schedule preview: next run {}", local_time(*next)),
            Err(message) => message.clone(),
        };
        h_flex()
            .min_h(rems(3.5))
            .px(px(16.))
            .border_t_1()
            .border_color(cx.theme().border)
            .gap_2()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(if preview.is_ok() {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().danger
                    })
                    .child(validation),
            )
            .child(
                Button::new("apply-schedule")
                    .primary()
                    .min_w(rems(8.))
                    .label(if self.saved_feedback.is_some() {
                        "Saved"
                    } else {
                        "Save schedule"
                    })
                    .disabled(!store.can_save() || preview.is_err())
                    .on_click(
                        cx.listener(move |view, _, _, cx| view.save_schedule(draft.clone(), cx)),
                    ),
            )
    }

    fn rotation(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let settings = store.config();
        let rotation = &settings.rotation;
        let writable = store.can_save();
        let draft = self.draft(cx);
        let preview = Schedule::parse(&draft).and_then(|s| s.next(Timestamp::now()));
        let enable = self.rotation_switch(store, &preview, cx);
        let last_status = self.tailnet.state.read(cx).rotation.last_status.clone();
        let group = field(
            Select::new(&self.group)
                .accessibility_label("Exit node group")
                .placeholder("Choose group")
                .disabled(!writable),
        );
        let strategy = field(
            Select::new(&self.strategy)
                .accessibility_label("Strategy")
                .disabled(!writable),
        );
        let schedule = field(style::input(&self.schedule, cx))
            .font_family(cx.theme().mono_font_family.clone());
        style::card(cx)
            .flex_none()
            .child(
                h_flex()
                    .px(px(16.))
                    .min_h(rems(3.5))
                    .justify_between()
                    .child(style::heading("Scheduled rotation"))
                    .child(enable),
            )
            .child(
                div()
                    .px(px(16.))
                    .pb(px(16.))
                    .child(self.rotation_status(store, cx)),
            )
            .when_some(last_status, |card, text| {
                card.child(
                    div()
                        .px(px(16.))
                        .pb(px(8.))
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
            })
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
                concat!(
                    "An interval like 15m or 1h 30m, or a five-field cron in local time ",
                    "(minute hour day month weekday). 0 */2 * * * = every 2 hours, on the hour.",
                ),
                schedule,
                cx,
            ))
            .child(row(
                "Strategy",
                "Random picks any online node. Round robin goes through the group in order.",
                strategy,
                cx,
            ))
            .child(self.schedule_footer(draft, preview, store, cx))
    }

    fn app(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let tray = Switch::new("tray-icon")
            .accessibility_label("Show tray icon")
            .checked(store.config().tray_enabled)
            .disabled(!store.can_save())
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.tray_enabled = *enabled);
            }));
        let managed = cx.has_global::<autostart::Managed>();
        let login = Switch::new("autostart")
            .accessibility_label("Start Slipway at login")
            .checked(self.autostart)
            .disabled(managed)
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
                if managed {
                    "Login startup is managed outside Slipway."
                } else {
                    "Launches minimized to the tray, so rotation starts without opening the window."
                },
                login,
                cx,
            ))
            .children(self.autostart_error.clone())
    }

    fn appearance(&self, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let settings = store.config();
        let themes = [
            (Appearance::System, "System"),
            (Appearance::Light, "Light"),
            (Appearance::Dark, "Dark"),
        ];
        let theme = TabBar::new("theme")
            .pill()
            .children(themes.map(|(_, label)| Tab::new().label(label).disabled(!store.can_save())))
            .selected_index(
                themes
                    .iter()
                    .position(|(theme, _)| *theme == settings.theme)
                    .unwrap_or_default(),
            )
            .on_click(cx.listener(move |view, index: &usize, _, cx| {
                view.save(cx, |s| s.theme = themes[*index].0);
            }));
        let compact = Switch::new("compact")
            .accessibility_label("Compact lists")
            .checked(settings.compact_lists)
            .disabled(!store.can_save())
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.compact_lists = *enabled);
            }));
        section("Appearance", cx)
            .child(row(
                "Theme",
                "System follows your Plasma light/dark setting.",
                div().w(rems(15.)).rounded(px(10.)).bg(cx.theme().sidebar).child(theme),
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
        let disabled = !store.can_save() || !prefs.enabled;
        let enabled = Switch::new("enabled")
            .accessibility_label("Desktop notifications")
            .checked(prefs.enabled)
            .disabled(!store.can_save())
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.notifications.enabled = *enabled);
            }));
        let failure = Switch::new("failure")
            .accessibility_label("Errors and skipped rotations")
            .checked(prefs.on_failure)
            .disabled(disabled)
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.notifications.on_failure = *enabled);
            }));
        let success = Switch::new("success")
            .accessibility_label("Successful rotations")
            .checked(prefs.on_rotation)
            .disabled(disabled)
            .on_change(cx.listener(|view, enabled: &bool, _, cx| {
                view.save(cx, |s| s.notifications.on_rotation = *enabled);
            }));

        style::card(cx)
            .flex_none()
            .child(
                h_flex()
                    .px(px(16.))
                    .h(rems(3.))
                    .justify_between()
                    .child(style::heading("Desktop notifications"))
                    .child(enabled),
            )
            .child(row(
                "Errors and skipped rotations",
                "Tell me when a rotation fails or a group has no online nodes.",
                failure,
                cx,
            ))
            .child(row(
                "Successful rotations",
                "A quiet note each time Slipway switches exit nodes.",
                success,
                cx,
            ))
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.config.read(cx);
        let form = v_flex()
            .w_full()
            .max_w(rems(62.))
            .flex_none()
            .p(px(24.))
            .gap(px(20.))
            .child(style::title("Rotation & Settings"))
            .children(store.load_error().map(str::to_owned))
            .children(store.save_error().map(str::to_owned))
            .child(self.rotation(store, cx))
            .child(self.app(store, cx))
            .child(self.appearance(store, cx))
            .child(self.notifications(store, cx));
        v_flex()
            .size_full()
            .items_center()
            .child(form)
            .overflow_y_scrollbar()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_view(
        cx: &mut gpui::TestAppContext,
        path: std::path::PathBuf,
    ) -> (gpui::Entity<SettingsView>, &mut gpui::VisualTestContext) {
        let config = cx.new(|_| ConfigStore::load_from(path));
        let tailnet = Tailnet {
            state: cx.new(|_| TailnetState::default()),
            actions: async_channel::unbounded().0,
        };
        cx.add_window_view(|window, cx| SettingsView::new(tailnet, config, window, cx))
    }

    #[gpui::test]
    fn managed_login_shows_as_enabled_without_a_desktop_entry(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_global(autostart::Managed));
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = settings_view(cx, dir.path().join("config.toml"));
        view.read_with(cx, |view, _| {
            assert!(view.autostart);
            assert!(view.autostart_error.is_none());
        });
    }

    #[gpui::test]
    fn schedule_confirmation_only_follows_a_successful_write(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let (view, cx) = settings_view(cx, path.clone());
        view.update(cx, |view, cx| view.save_schedule(view.draft(cx), cx));
        assert!(path.is_file());
        assert!(view.read_with(cx, |view, _| view.saved_feedback.is_some()));
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.saved_feedback.is_none()));

        // Replacing the file with a directory makes the next atomic rename fail.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        view.update(cx, |view, cx| {
            view.save_schedule(view.draft(cx), cx);
            assert!(view.config.read(cx).save_error().is_some());
            assert!(view.saved_feedback.is_none());
        });
    }

    #[gpui::test]
    fn rotation_select_sits_centered_at_the_right_edge(cx: &mut gpui::TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        struct GroupRow {
            group: Entity<SelectState<Vec<GroupOption>>>,
            bounds: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
        }

        impl Render for GroupRow {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let bounds = self.bounds.clone();
                let control = field(Select::new(&self.group));
                v_flex().size_full().child(
                    row("Exit node group", "Group", control, cx)
                        .w(px(740.))
                        .on_children_prepainted(move |children, _, _| {
                            bounds.set(children.last().copied());
                        }),
                )
            }
        }

        cx.update(gpui_kit::init);
        let bounds = Rc::new(Cell::new(None));
        let (_view, cx) = cx.add_window_view(|window, cx| GroupRow {
            group: cx.new(|cx| {
                SelectState::new(vec![GroupOption(None)], Some(IndexPath::new(0)), window, cx)
            }),
            bounds: bounds.clone(),
        });
        cx.run_until_parked();
        let control = bounds.get().expect("group field was laid out");
        assert_eq!(control.right(), px(740. - 16.));
        assert_eq!(control.size.height, px(32.));
        assert!((control.center().y - px(28.)).abs() <= px(1.));
    }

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
