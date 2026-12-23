//! The main window shell: title bar, navigation tabs, and placeholder views.

use gpui_kit::component::{
    ActiveTheme as _, Theme, TitleBar,
    label::Label,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, Size, Styled as _, Subscription, TaskExt, Window, WindowBounds, WindowOptions,
    px, size,
};

use slipway_core::ConnectionState;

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
            Self::Tailnet => "Tailnet peers and connection controls land here.",
            Self::ExitNodes => "Exit-node groups and the node browser land here.",
            Self::RotationSettings => "Rotation schedules and settings land here.",
        }
    }
}

/// The root view of the main window.
pub struct Shell {
    tab: ShellTab,
    /// Placeholder for the status line the Tailnet view will show once the
    /// LocalAPI integration lands (ticket 002).
    connection: ConnectionState,
    /// Re-syncs the theme when the system light/dark mode changes.
    _appearance: Subscription,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Follow the system light/dark theme, now and on every change.
        Theme::sync_system_appearance(Some(window), cx);
        let appearance = window.observe_window_appearance(|window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });

        Self {
            tab: ShellTab::default(),
            connection: ConnectionState::Disconnected,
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
        let theme = cx.theme();
        let mut content = v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(theme.foreground)
            .child(Label::new(self.tab.placeholder()));

        if self.tab == ShellTab::Tailnet {
            content = content.child(Label::new(self.connection.label()));
        }
        content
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
pub fn open_main_window(cx: &mut App) {
    let bounds = Bounds::centered(None, WINDOW_SIZE, cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..TitleBar::window_options()
    };

    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Shell::new(window, cx))
    })
    .detach_and_log_err(cx);
}

/// Brings the open main window to the foreground.
pub fn activate_main_window(cx: &mut App) {
    for window in cx.windows() {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
}
