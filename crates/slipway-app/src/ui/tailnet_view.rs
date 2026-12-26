use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    scroll::Scrollbar,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Div, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Size, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px, size,
};
use jiff::Timestamp;
use slipway_core::tailscale::{PeerInfo, TailnetSnapshot};

use super::{Tailnet, style};
use crate::config_store::ConfigStore;
use crate::state::{
    Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name, exit_node_label,
    filter_tailnet_peers, format_last_seen,
};

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
pub(super) struct TailnetView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    search: Entity<InputState>,
    peer_scroll: VirtualListScrollHandle,
    copied: Option<ElementId>,
    copy_timer: Option<Task<()>>,
    _subscriptions: [Subscription; 3],
}

impl TailnetView {
    pub fn new(
        tailnet: Tailnet,
        config: Entity<ConfigStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search peers"));
        let subscriptions = [
            cx.observe(&config, |_, _, cx| cx.notify()),
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];

        Self {
            tailnet,
            config,
            search,
            peer_scroll: VirtualListScrollHandle::new(),
            copied: None,
            copy_timer: None,
            _subscriptions: subscriptions,
        }
    }

    fn copy_button(
        &self,
        id: impl Into<ElementId>,
        value: String,
        label: &str,
        tooltip: impl Into<gpui_kit::SharedString>,
        cx: &Context<Self>,
    ) -> Button {
        let id = id.into();
        let label = if self.copied.as_ref() == Some(&id) {
            "Copied"
        } else {
            label
        };
        Button::new(id.clone())
            .ghost()
            .xsmall()
            .label(label.to_owned())
            .tooltip(tooltip)
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                view.copied = Some(id.clone());
                let timer = cx.background_executor().timer(COPY_FEEDBACK_DURATION);
                view.copy_timer = Some(cx.spawn(async move |view, cx| {
                    timer.await;
                    let _ = view.update(cx, |view, cx| {
                        view.copied = None;
                        cx.notify();
                    });
                }));
                cx.notify();
            }))
    }

    fn header(&self, state: &TailnetState, cx: &Context<Self>) -> Div {
        let snapshot = state.snapshot();
        let device = snapshot.and_then(|s| s.self_node.as_ref());
        let exit = snapshot.and_then(|s| {
            s.peers
                .iter()
                .find(|p| Some(&p.id) == state.active_exit_node_id())
        });
        let mut identity = v_flex().min_w_0();
        if let Some(peer) = device {
            identity = identity
                .child(div().truncate().child(device_name(peer).to_owned()))
                .child(self.addresses(peer, "device", cx));
        } else {
            identity = identity.child("—");
        }
        let label = snapshot
            .and_then(exit_node_label)
            .map(|text| text.trim_start_matches("Exit node: ").to_owned())
            .or_else(|| state.active_exit_node_id().map(ToString::to_string))
            .unwrap_or_else(|| "None".into());
        let route = v_flex().gap_1().child(div().truncate().child(label)).when(
            exit.is_some_and(|p| {
                p.exit_node_kind == slipway_core::tailscale::ExitNodeKind::Mullvad
            }),
            |col| col.child(style::accent_tag("Mullvad", cx)),
        );
        style::card(cx)
            .flex_none()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .p_1()
                            .rounded_full()
                            .when(super::connected(state), |ring| {
                                ring.bg(style::success_soft(cx))
                            })
                            .child(style::dot(super::connected(state), cx).size(px(12.))),
                    )
                    .child(
                        div()
                            .font_semibold()
                            .text_size(px(24.))
                            .child(super::status(state)),
                    )
                    .when_some(
                        snapshot.and_then(|s| s.tailnet_name.clone()),
                        |row, name| {
                            row.child(
                                div()
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(name),
                            )
                        },
                    ),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap_4()
                    .child(style::fact("This device", identity, cx))
                    .child(style::fact("Exit node", route, cx)),
            )
    }

    fn operator_banner(&self, cx: &Context<Self>) -> Div {
        style::operator_warning(
            self.copy_button(
                "copy-operator",
                OPERATOR_SETUP_COMMAND.into(),
                "Copy operator setup command",
                OPERATOR_SETUP_COMMAND,
                cx,
            )
            .outline()
            .small(),
            cx,
        )
    }

    fn addresses(&self, peer: &PeerInfo, scope: &str, cx: &Context<Self>) -> Div {
        h_flex()
            .text_color(cx.theme().muted_foreground)
            .font_family(cx.theme().mono_font_family.clone())
            .children(peer.tailscale_ips.iter().map(|ip| {
                let address = ip.to_string();
                let label = if ip.is_ipv6() { "IPv6" } else { &address };
                self.copy_button(
                    format!("{scope}:{}:{address}", peer.id),
                    address.clone(),
                    label,
                    format!("Copy {address}"),
                    cx,
                )
                .when(ip.is_ipv4(), |b| b.w(px(124.)))
            }))
    }

    fn peer_list(&self, snapshot: &TailnetSnapshot, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).value();
        let peers: Rc<Vec<PeerInfo>> = Rc::new(
            filter_tailnet_peers(snapshot.self_node.as_slice(), &query)
                .chain(filter_tailnet_peers(&snapshot.peers, &query))
                .cloned()
                .collect(),
        );
        if peers.is_empty() {
            let message = if query.trim().is_empty() {
                "No peers to display."
            } else {
                "No peers match your search."
            };
            return v_flex()
                .id("peer-list")
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .p_2()
                        .text_color(cx.theme().muted_foreground)
                        .child(message),
                )
                .into_any_element();
        }

        let compact = self.config.read(cx).config().compact_lists;
        let device = snapshot.self_node.as_ref().map(|p| p.id.clone());
        let item_sizes: Rc<Vec<Size<Pixels>>> = Rc::new(
            peers
                .iter()
                .map(|_| size(px(0.), style::row_height(compact)))
                .collect(),
        );
        let now = Timestamp::now();
        let list = v_virtual_list(
            cx.entity(),
            "peer-list",
            item_sizes,
            move |view, visible_range: Range<usize>, _window, cx| {
                visible_range
                    .map(|index| {
                        let Some(peer) = peers.get(index) else {
                            return div().into_any_element();
                        };
                        view.peer_row(peer, device.as_ref() == Some(&peer.id), compact, now, cx)
                            .into_any_element()
                    })
                    .collect::<Vec<AnyElement>>()
            },
        )
        .track_scroll(&self.peer_scroll);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(list)
            .child(Scrollbar::vertical(&self.peer_scroll).viewport_from_layout())
            .into_any_element()
    }

    fn peer_row(
        &self,
        peer: &PeerInfo,
        is_self: bool,
        compact: bool,
        now: Timestamp,
        cx: &Context<Self>,
    ) -> Div {
        let name = device_name(peer);
        let detail = std::iter::once(&peer.dns_name)
            .chain(&peer.tags)
            .filter(|s| !s.is_empty() && s.as_str() != name)
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        let identity = h_flex()
            .gap_1()
            .min_w_0()
            .child(div().truncate().font_semibold().child(name.to_owned()))
            .when(is_self, |r| r.child(style::accent_tag("You", cx)))
            .when(peer.is_active_exit_node || peer.is_exit_node_option, |r| {
                r.child(style::accent_tag(
                    if peer.is_active_exit_node {
                        "Active exit"
                    } else {
                        "Exit node"
                    },
                    cx,
                ))
            })
            .when(peer.is_subnet_router, |r| {
                r.child(style::accent_tag("Subnet router", cx))
            });
        let names = v_flex().flex_1().min_w_0().child(identity).when(
            !compact && !detail.is_empty(),
            |col| {
                col.child(
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground)
                        .child(detail.clone()),
                )
            },
        );
        let seen = if peer.online {
            "Online".into()
        } else {
            format_last_seen(peer.last_seen, now)
        };
        h_flex()
            .w_full()
            .h(style::row_height(compact))
            .border_t_1()
            .border_color(cx.theme().border)
            .hover(|row| row.bg(cx.theme().list_hover))
            .px_3()
            .gap_2()
            .child(style::dot(peer.online, cx))
            .child(names)
            .when(!detail.is_empty(), |row| {
                row.child(style::info(
                    format!("peer-{}", peer.id),
                    format!("{name} · {detail}"),
                    cx,
                ))
            })
            .child(div().w(px(176.)).child(self.addresses(peer, "peer", cx)))
            .child(
                div()
                    .truncate()
                    .w(px(78.))
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(peer.os.clone()),
            )
            .child(
                div()
                    .w(px(112.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(if peer.online {
                        cx.theme().success
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(seen),
            )
    }
}

impl Render for TailnetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.tailnet.state.read(cx);
        let mut pane = v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .child(style::title("Tailnet"));
        if !state.needs_login() {
            pane = pane.child(self.header(state, cx));
        }
        if state.daemon == Daemon::Unavailable {
            pane = pane.child(style::warning(
                cx,
                "daemon-unavailable",
                style::DAEMON_UNAVAILABLE,
            ));
        }
        if state.snapshot().is_some() && state.want_running.is_none() && !state.operator_required {
            pane = pane.child(style::warning(
                cx,
                "prefs-unavailable",
                "Could not read Tailscale preferences. Slipway will retry automatically.",
            ));
        }
        if state.operator_required {
            pane = pane.child(self.operator_banner(cx));
        }
        if let Some(problem) = state.problem {
            pane = pane.child(style::error(cx, "tailscale-problem", problem));
        }
        if state.needs_login() {
            return pane.child(
                v_flex()
                    .flex_1()
                    .justify_center()
                    .items_center()
                    .gap_4()
                    .child(
                        gpui_kit::svg()
                            .data(crate::APP_ICON)
                            .size(px(56.))
                            .text_color(cx.theme().primary),
                    )
                    .child(style::title("You’re signed out of Tailscale"))
                    .child(self.tailnet.connection_button("sign-in-browser", true, cx)),
            );
        }
        pane.when_some(state.snapshot(), |view, snapshot| {
            let search = style::input(&self.search, cx)
                .small()
                .prefix(IconName::Search)
                .cleanable(true);
            let header = h_flex()
                .p_3()
                .justify_between()
                .child(style::heading("My devices"))
                .child(div().w(px(240.)).child(search));
            view.child(
                style::card(cx)
                    .flex_1()
                    .min_h_0()
                    .child(header)
                    .child(self.peer_list(snapshot, cx)),
            )
        })
    }
}
