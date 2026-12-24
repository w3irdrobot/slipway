//! The main window shell.

mod exit_nodes_view;
mod tailnet_view;

use gpui_kit::component::{
    ActiveTheme as _, Theme, TitleBar,
    label::Label,
    tab::{Tab, TabBar},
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
pub struct Tailnet {
    pub state: Entity<TailnetState>,
    pub actions: async_channel::Sender<Action>,
}

/// Window size for the compact shell.
const WINDOW_SIZE: Size<Pixels> = size(px(720.), px(520.));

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

    fn index(self) -> usize {
        match self {
            Self::Tailnet => 0,
            Self::ExitNodes => 1,
            Self::RotationSettings => 2,
        }
    }

    fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Tailnet => unreachable!("Tailnet has a live view"),
            Self::ExitNodes => unreachable!("Exit Nodes has a live view"),
            Self::RotationSettings => "Rotation schedules and settings land here.",
        }
    }
}

/// The root view of the main window.
pub struct Shell {
    tab: ShellTab,
    tailnet: Entity<TailnetView>,
    exit_nodes: Entity<ExitNodesView>,
    /// Re-syncs the theme when the system light/dark mode changes.
    _appearance: Subscription,
}

impl Shell {
    fn new(
        tailnet: Tailnet,
        config: Entity<ConfigStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Follow the system light/dark theme, now and on every change.
        Theme::sync_system_appearance(Some(window), cx);
        let appearance = window.observe_window_appearance(|window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });

        let exit_nodes = cx.new(|cx| ExitNodesView::new(tailnet.clone(), config, window, cx));
        let tailnet = cx.new(|cx| TailnetView::new(tailnet, window, cx));

        Self {
            tab: ShellTab::default(),
            tailnet,
            exit_nodes,
            _appearance: appearance,
        }
    }

    fn render_title_bar(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        // The default close button removes the window. Whether that quits
        // the app or leaves it running in the tray is decided by the quit
        // mode main sets (see main.rs), so every close path — title bar
        // button, Alt+F4, taskbar Close — behaves the same.
        TitleBar::new().child(SharedString::from("Slipway"))
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("shell-tabs")
            .children(
                ShellTab::ALL
                    .iter()
                    .map(|tab| Tab::new().label(tab.label())),
            )
            .selected_index(self.tab.index())
            .on_click(cx.listener(|this, index: &usize, _window, cx| {
                if let Some(tab) = ShellTab::from_index(*index) {
                    this.tab = tab;
                    cx.notify();
                }
            }))
    }

    fn render_active_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = v_flex().flex_1().min_h_0().overflow_hidden();
        match self.tab {
            ShellTab::Tailnet => content.child(self.tailnet.clone()),
            ShellTab::ExitNodes => content.child(self.exit_nodes.clone()),
            tab => content
                .items_center()
                .justify_center()
                .text_color(cx.theme().foreground)
                .child(Label::new(tab.placeholder())),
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
            .child(self.render_title_bar(cx))
            .child(self.render_tab_bar(cx))
            .child(self.render_active_tab(cx))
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
