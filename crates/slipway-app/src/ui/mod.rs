//! The main window shell.

mod exit_nodes_view;
mod settings_view;
pub(crate) mod style;
mod tailnet_view;

use crate::state::device_name;
use gpui_kit::base::StyledExt as _;
use gpui_kit::rems;
use gpui_kit::{assets::IconName, div, img, prelude::FluentBuilder as _};
use slipway_core::tailscale::BackendState;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    sidebar::{Sidebar, SidebarMenu, SidebarMenuItem},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Pixels, Render,
    Result, SharedString, Size, Styled as _, Subscription, Task, Window, WindowBounds,
    WindowOptions, px, size,
};

use crate::config_store::ConfigStore;
use crate::state::{Action, TailnetState};
use exit_nodes_view::ExitNodesView;
use tailnet_view::TailnetView;

#[derive(Clone)]
struct Choice<T> {
    value: T,
    label: &'static str,
}

impl<T: Clone + PartialEq> gpui_kit::component::select::SelectItem for Choice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

#[derive(Clone)]
pub struct Tailnet {
    pub state: Entity<TailnetState>,
    pub actions: async_channel::Sender<Action>,
}

/// Window size for the compact shell.
const WINDOW_SIZE: Size<Pixels> = size(px(1000.), px(680.));

/// The three top-level views of the app, in tab order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ShellTab {
    #[default]
    Tailnet,
    ExitNodes,
    RotationSettings,
}

impl ShellTab {
    const ALL: [Self; 3] = [Self::Tailnet, Self::ExitNodes, Self::RotationSettings];

    fn label(self) -> &'static str {
        match self {
            Self::Tailnet => "Tailnet",
            Self::ExitNodes => "Exit Nodes",
            Self::RotationSettings => "Rotation & Settings",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Tailnet => IconName::Network,
            Self::ExitNodes => IconName::Globe,
            Self::RotationSettings => IconName::RefreshCw,
        }
    }
}

fn connected(state: &TailnetState) -> bool {
    state
        .snapshot()
        .is_some_and(|s| s.backend_state == BackendState::Running)
}

fn status(state: &TailnetState) -> &'static str {
    if state.needs_login() {
        return "Signed out";
    }
    match state.snapshot().map(|s| s.backend_state) {
        Some(BackendState::Running) => "Connected",
        Some(BackendState::Stopped) => "Disconnected",
        _ => state.status_label(),
    }
}

fn sidebar_detail(state: &TailnetState) -> String {
    let Some(snapshot) = state.snapshot() else {
        return String::new();
    };
    match snapshot.backend_state {
        BackendState::Running => {
            let Some(id) = state.active_exit_node_id() else {
                return "Direct · no exit node".into();
            };
            let peer = snapshot.peers.iter().find(|peer| &peer.id == id);
            let name = peer.map_or(id.as_str(), device_name);
            format!("via {name}")
        }
        BackendState::Stopped => "Tailscale is turned off".into(),
        _ if state.needs_login() => "Sign in to reach your tailnet".into(),
        _ => snapshot.tailnet_name.clone().unwrap_or_default(),
    }
}

impl Tailnet {
    fn connection_button(&self, state: &TailnetState) -> Button {
        let action = if state.needs_login() {
            Action::SignIn
        } else {
            state.connection_action()
        };
        let label = action.label();
        self.action_button("connection-action", action, label, state)
    }

    fn action_button(
        &self,
        id: &'static str,
        action: Action,
        label: &'static str,
        state: &TailnetState,
    ) -> Button {
        let actions = self.actions.clone();
        Button::new(id)
            .label(label)
            .disabled(!state.allows(&action))
            .when(action == Action::Disconnect, |b| b.outline())
            .when(action != Action::Disconnect, |b| b.primary())
            .on_click(move |_, _, _| {
                let _ = actions.try_send(action.clone());
            })
    }
}

/// The root view of the main window.
pub struct Shell {
    tab: ShellTab,
    tailnet: Entity<TailnetView>,
    exit_nodes: Entity<ExitNodesView>,
    settings: Entity<settings_view::SettingsView>,
    /// Re-syncs the theme when the system light/dark mode changes.
    _appearance: Subscription,
    _subscriptions: [Subscription; 3],
    live: Tailnet,
    marks: [std::sync::Arc<gpui_kit::RenderImage>; 2],
}

impl Shell {
    fn new(
        tailnet: Tailnet,
        config: Entity<ConfigStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let preference = config.read(cx).config().theme;
        style::apply(preference, window, cx);
        let observed = config.clone();
        let appearance = window.observe_window_appearance(move |window, cx| {
            style::apply(observed.read(cx).config().theme, window, cx);
        });
        let mut current = preference;
        let subscriptions = [
            cx.observe_window_bounds(window, |_, window, cx| style::resize(window, cx)),
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.observe_in(&config, window, move |_, store, window, cx| {
                let theme = store.read(cx).config().theme;
                if theme != current {
                    current = theme;
                    style::apply(theme, window, cx);
                }
            }),
        ];
        let live = tailnet.clone();
        let settings = cx.new(|cx| {
            settings_view::SettingsView::new(tailnet.clone(), config.clone(), window, cx)
        });
        let exit_nodes =
            cx.new(|cx| ExitNodesView::new(tailnet.clone(), config.clone(), window, cx));
        let tailnet = cx.new(|cx| TailnetView::new(tailnet, config, window, cx));

        Self {
            tab: ShellTab::default(),
            tailnet,
            exit_nodes,
            settings,
            _appearance: appearance,
            live,
            marks: [
                crate::icon::small("#1D5FD6", [56])[0].clone(),
                crate::icon::small("#4B8BF7", [56])[0].clone(),
            ],
            _subscriptions: subscriptions,
        }
    }

    fn render_title_bar(&self) -> impl IntoElement {
        // The default close button removes the window. Whether that quits
        // the app or leaves it running in the tray is decided by the quit
        // mode main sets (see main.rs), so every close path — title bar
        // button, Alt+F4, taskbar Close — behaves the same.
        TitleBar::new().child(SharedString::from("Slipway"))
    }

    fn sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        let state = self.live.state.read(cx);
        let detail = sidebar_detail(state);
        let color = if connected(state) {
            cx.theme().success
        } else if state.needs_login() {
            cx.theme().warning
        } else {
            cx.theme().muted_foreground
        };
        let footer = v_flex()
            .mx(px(12.))
            .px(px(8.))
            .py(px(16.))
            .gap(px(12.))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(
                        style::dot(connected(state), cx).when(state.needs_login(), |d| d.bg(color)),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().font_semibold().text_color(color).child(status(state)))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(rems(0.8125))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(detail),
                            ),
                    ),
            )
            .child(self.live.connection_button(state).w_full());
        let brand = h_flex()
            .p(px(20.))
            .gap(px(8.))
            .child(img(self.marks[usize::from(cx.theme().is_dark())].clone()).size(px(28.)))
            .child(div().font_semibold().text_size(px(17.)).child("Slipway"));
        Sidebar::new("navigation")
            .w(px(208.))
            .flex_none()
            .header(brand)
            .footer(footer)
            .child(
                SidebarMenu::new().children(ShellTab::ALL.into_iter().map(|tab| {
                    SidebarMenuItem::new(tab.label())
                        .icon(tab.icon())
                        .active(self.tab == tab)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tab = tab;
                            cx.notify();
                        }))
                })),
            )
    }

    fn render_active_tab(&self) -> impl IntoElement {
        let content = v_flex().flex_1().min_w_0().min_h_0().overflow_hidden();
        match self.tab {
            ShellTab::Tailnet => content.child(self.tailnet.clone()),
            ShellTab::ExitNodes => content.child(self.exit_nodes.clone()),
            ShellTab::RotationSettings => content.child(self.settings.clone()),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.render_title_bar())
            .font_family(theme.font_family.clone())
            .text_size(rems(0.9375))
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(cx))
                    .child(self.render_active_tab()),
            )
    }
}

/// Opens the main window. The router only routes `OpenWindow` here once it
/// has seen the window close, so there is at most one.
///
/// The window opens asynchronously; the returned task resolves once it is
/// open (or has failed). Dropping a pending task cancels the open, so
/// await it or detach it.
pub fn open_main_window(
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    cx: &mut App,
) -> Task<Result<()>> {
    let bounds = Bounds::centered(None, WINDOW_SIZE, cx);
    let options = WindowOptions {
        app_id: Some("slipway".into()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..TitleBar::window_options()
    };

    let open = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Shell::new(tailnet, config, window, cx))
    });
    cx.spawn(async move |_| open.await.map(|_| ()))
}

/// Brings the open main window to the foreground.
pub fn activate_main_window(cx: &mut App) {
    for window in cx.windows() {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Daemon, tests::snapshot};
    use gpui::TestAppContext;
    use slipway_core::config::Appearance;

    fn test_shell(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Shell>,
        Entity<ConfigStore>,
        tempfile::TempDir,
        &mut gpui::VisualTestContext,
    ) {
        cx.update(style::init);
        let dir = tempfile::tempdir().unwrap();
        let config = cx.new(|_| ConfigStore::load_from(dir.path().join("config.toml")));
        let live = Tailnet {
            state: cx.new(|_| TailnetState {
                daemon: Daemon::Ready(snapshot(BackendState::Running).into()),
                ..Default::default()
            }),
            actions: async_channel::unbounded().0,
        };
        let (shell, cx) =
            cx.add_window_view(|window, cx| Shell::new(live, config.clone(), window, cx));
        (shell, config, dir, cx)
    }

    #[gpui::test]
    fn settings_scale_up_and_back_down_with_the_window(cx: &mut TestAppContext) {
        let (shell, _config, _dir, cx) = test_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.tab = ShellTab::RotationSettings;
            cx.notify();
        });
        let maximized = size(px(1920.), px(1080.));
        for (bounds, expected) in [(WINDOW_SIZE, 16.), (maximized, 17.), (WINDOW_SIZE, 16.)] {
            cx.simulate_resize(bounds);
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(window.rem_size(), px(expected));
                assert_eq!(cx.theme().font_size, window.rem_size());
            });
        }
    }

    #[gpui::test]
    fn shell_tracks_config_across_views(cx: &mut TestAppContext) {
        let (shell, config, _dir, cx) = test_shell(cx);
        for (tab, theme, accent) in [
            (ShellTab::RotationSettings, Appearance::Dark, 0x4b8bf7),
            (ShellTab::ExitNodes, Appearance::Light, 0x1d5fd6),
        ] {
            shell.update(cx, |shell, cx| {
                shell.tab = tab;
                cx.notify();
            });
            config.update(cx, |store, cx| {
                store.edit_settings(|s| s.theme = theme).unwrap();
                cx.notify();
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                assert_eq!(
                    cx.theme().primary,
                    gpui_kit::Hsla::from(gpui_kit::rgb(accent))
                )
            });
        }
    }
}
