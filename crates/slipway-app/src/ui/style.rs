//! Slipway palette and shared desktop controls.
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, Theme, ThemeMode, ThemeRegistry,
    alert::Alert,
    h_flex,
    input::{Input, InputState},
    tag::Tag,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    App, Div, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};
use gpui_kit::{prelude::FluentBuilder as _, rems};
use slipway_core::config::Appearance;

pub fn init(cx: &mut App) {
    load_fonts(cx);
    // Kit probes the platform defaults during init, before the first window.
    let families = cx.text_system().all_font_names();
    let mut theme = Theme::default();
    for (slot, choices) in [
        (&mut theme.font_family, ["Plus Jakarta Sans", "Noto Sans"]),
        (
            &mut theme.mono_font_family,
            ["JetBrains Mono", "Noto Sans Mono"],
        ),
    ] {
        if let Some(name) = choices
            .into_iter()
            .find(|name| families.iter().any(|family| family == name))
        {
            *slot = name.into();
        }
    }
    cx.set_global(theme);
    gpui_kit::init(cx);

    // Supplying a theme early skips Kit's assignment of the registered presets.
    let registry = ThemeRegistry::global(cx);
    let light = registry.default_light_theme().clone();
    let dark = registry.default_dark_theme().clone();
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
    });
}

fn load_fonts(cx: &App) {
    let Some(paths) = std::env::var_os("SLIPWAY_FONTS") else {
        return;
    };
    let mut fonts = Vec::new();
    for name in [
        "PlusJakartaSans-Regular",
        "PlusJakartaSans-SemiBold",
        "PlusJakartaSans-Bold",
        "JetBrainsMono-Regular",
    ] {
        if let Some(data) = std::env::split_paths(&paths)
            .find_map(|dir| std::fs::read(dir.join(format!("{name}.ttf"))).ok())
        {
            fonts.push(data.into());
        }
    }
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        log::warn!("Cannot load Slipway fonts: {err}");
    }
}

fn tone(dark: bool, light: u32, night: u32) -> Hsla {
    rgb(if dark { night } else { light }).into()
}

// Keep controls readable at launch and cap growth on ultrawide displays.
fn base_size(width: Pixels) -> Pixels {
    if width >= px(1440.) { px(17.) } else { px(16.) }
}

pub fn resize(window: &mut Window, cx: &mut App) {
    let size = base_size(window.viewport_size().width);
    if cx.theme().font_size != size {
        Theme::update(cx, |theme| {
            theme.font_size = size;
            theme.mono_font_size = size * 0.875;
        });
    }
    window.set_rem_size(size);
}

pub fn apply(preference: Appearance, window: &mut Window, cx: &mut App) {
    let mode = match preference {
        Appearance::System => window.appearance().into(),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    Theme::change(mode, Some(window), cx);
    Theme::update(cx, |theme| {
        theme.radius = px(10.);
        theme.radius_lg = px(14.);
        let color = |light, dark| tone(mode.is_dark(), light, dark);
        let c = &mut theme.colors;
        c.background = color(0xf2f5f9, 0x11151b);
        c.list = color(0xffffff, 0x1a2029);
        c.popover = c.list;
        c.sidebar = color(0xe7ecf3, 0x0c1015);
        c.tab_bar = c.sidebar;
        c.tab_bar_segmented = c.sidebar;
        c.tab_active = c.list;
        c.title_bar = c.background;
        c.list_hover = color(0xeef2f7, 0x222a35);
        c.secondary_hover = c.list_hover;
        c.border = color(0xdce2ea, 0x2a323e);
        c.sidebar_border = c.border;
        c.title_bar_border = c.border;
        c.input = c.border;
        c.foreground = color(0x152030, 0xe7ebf1);
        c.sidebar_foreground = c.foreground;
        c.popover_foreground = c.foreground;
        c.tab_active_foreground = c.foreground;
        c.muted_foreground = color(0x596678, 0xa3adbc);
        c.tab_foreground = c.muted_foreground;
        c.muted = c.sidebar;
        c.primary = color(0x1d5fd6, 0x4b8bf7);
        c.ring = c.primary;
        c.caret = c.primary;
        c.link = c.primary;
        c.info = c.primary;
        c.accent = c.primary;
        c.primary_hover = color(0x1750b8, 0x6a9ff8);
        c.primary_active = color(0x103d91, 0x93baff);
        c.list_active = color(0xe2ebfc, 0x1a2a47);
        c.sidebar_accent = c.list_active;
        c.sidebar_accent_foreground = c.primary;
        c.list_active_border = c.primary;
        c.primary_foreground = color(0xffffff, 0x0b1220);
        c.accent_foreground = c.primary_foreground;
        c.success = color(0x18935a, 0x3dc982);
        c.warning = color(0xd9730d, 0xf39b3d);
        c.danger = color(0xcf3636, 0xf06666);
        c.switch = color(0xa3acb9, 0x596372);
        c.switch_thumb = rgb(0xffffff).into();
        c.button_primary = c.primary;
        c.button_primary_foreground = c.primary_foreground;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_danger = c.danger;
        c.secondary = c.list;
        c.secondary_foreground = c.foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_foreground = c.foreground;
        c.button_secondary_hover = c.list_hover;
        c.button = c.list;
        c.button_foreground = c.foreground;
        c.button_hover = c.list_hover;
    });
    resize(window, cx);
}

pub fn row_height(compact: bool, cx: &App) -> Pixels {
    let height = if compact { 2.25 } else { 3.375 };
    (cx.theme().font_size * height).round()
}

pub fn list_page() -> Div {
    v_flex().size_full().max_w(px(1240.)).mx_auto()
}

pub fn card(cx: &App) -> Div {
    v_flex()
        .bg(cx.theme().colors.list)
        .border_1()
        .border_color(cx.theme().border)
        .rounded(px(14.))
        .overflow_hidden()
}

pub fn title(text: &'static str) -> Div {
    div().font_semibold().text_size(px(20.)).child(text)
}

pub fn heading(text: impl IntoElement) -> Div {
    div().font_semibold().text_base().child(text)
}

pub fn faint(cx: &App) -> Hsla {
    // Small text must remain legible on both hover and selection fills.
    if cx.theme().is_dark() {
        rgb(0x8996a9).into()
    } else {
        cx.theme().muted_foreground
    }
}
pub fn warning_soft(cx: &App) -> Hsla {
    tone(cx.theme().is_dark(), 0xfdefdd, 0x3a2713)
}
pub fn caption(text: &str, cx: &App) -> Div {
    div()
        .text_xs()
        .font_semibold()
        .text_color(faint(cx))
        .child(text.to_uppercase())
}

pub fn fact(label: &str, value: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(caption(label, cx))
        .child(value)
}

pub fn info(
    id: impl Into<ElementId>,
    text: impl Into<String>,
    cx: &App,
) -> gpui_kit::Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .flex_none()
        .text_color(cx.theme().muted_foreground)
        .child(Icon::new(IconName::Info).size(rems(1.)))
        .tooltip(move |window, cx| Tooltip::new(text.clone()).max_w(px(300.)).build(window, cx))
}

pub fn dot(online: bool, cx: &App) -> Div {
    let fill = if online {
        cx.theme().success
    } else {
        tone(cx.theme().is_dark(), 0xa3acb9, 0x596372)
    };
    div()
        .flex_none()
        .size(px(8.))
        .rounded_full()
        .bg(fill)
        .when(online, |dot| {
            dot.shadow(vec![
                gpui_kit::BoxShadow::new(px(0.), px(0.), success_soft(cx)).spread_radius(px(3.)),
            ])
        })
}

pub fn neutral_tag(label: impl IntoElement, cx: &App) -> Tag {
    let fill = cx.theme().sidebar;
    Tag::custom(fill, cx.theme().muted_foreground, fill)
        .xsmall()
        .rounded_full()
        .text_size(px(11.))
        .child(label)
}

pub fn accent_tag(label: &'static str, cx: &App) -> Tag {
    Tag::custom(
        cx.theme().list_active,
        cx.theme().primary,
        cx.theme().list_active,
    )
    .xsmall()
    .rounded_full()
    .text_size(px(11.))
    .child(label)
}

pub fn operator_warning(copy: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .rounded(px(10.))
        .px_3()
        .py_2()
        .bg(warning_soft(cx))
        .child(
            Icon::new(gpui_kit::assets::IconName::TriangleAlert)
                .text_color(cx.theme().warning)
                .size(px(18.)),
        )
        .child(
            div()
                .font_semibold()
                .child("Slipway can't change Tailscale settings yet"),
        )
        .child(info(
            "operator-info",
            "Run the copied command in a terminal to let Slipway change Tailscale settings.",
            cx,
        ))
        .child(div().flex_1())
        .child(copy)
}

pub const DAEMON_UNAVAILABLE: &str = "Slipway can’t reach tailscaled. Check that the service is running. Slipway will retry automatically.";

pub fn input(state: &Entity<InputState>, cx: &App) -> Input {
    Input::new(state).bg(cx.theme().colors.list).text_sm()
}

pub fn success_soft(cx: &App) -> Hsla {
    tone(cx.theme().is_dark(), 0xdff4e8, 0x132e21)
}

pub fn warning(cx: &App, id: &'static str, message: &'static str) -> Alert {
    Alert::warning(id, message).bg(warning_soft(cx))
}

pub fn error(cx: &App, id: &'static str, message: impl Into<String>) -> Alert {
    Alert::error(id, message.into()).bg(tone(cx.theme().is_dark(), 0xfbe5e5, 0x3a1a1c))
}
