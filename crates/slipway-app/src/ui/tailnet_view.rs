use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    scroll::Scrollbar,
    tag::Tag,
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
    Action, Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name, filter_tailnet_peers,
    format_last_seen, format_location,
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
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search name, IP, OS, tag"));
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
        let mut identity = h_flex().min_w_0().gap_1().flex_wrap();
        if let Some(peer) = device {
            identity = identity
                .child(
                    div()
                        .truncate()
                        .font_semibold()
                        .child(device_name(peer).to_owned()),
                )
                .child(self.addresses(peer, "device", cx));
        } else {
            identity = identity.child("—");
        }
        let name = exit
            .map(|p| device_name(p).to_owned())
            .or_else(|| state.active_exit_node_id().map(ToString::to_string));
        let route = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .font_semibold()
                    .when(name.is_some(), |v| v.text_color(cx.theme().primary))
                    .child(name.unwrap_or_else(|| "None".into())),
            )
            .when_some(
                exit.and_then(|p| p.location.as_ref())
                    .and_then(format_location),
                |row, loc| row.child(div().text_color(cx.theme().muted_foreground).child(loc)),
            )
            .when(
                exit.is_some_and(|p| {
                    p.exit_node_kind == slipway_core::tailscale::ExitNodeKind::Mullvad
                }),
                |r| r.child(Tag::secondary().xsmall().rounded_full().child("Mullvad")),
            )
            .when(
                snapshot
                    .and_then(|s| s.exit_node.as_ref())
                    .is_some_and(|p| !p.online),
                |r| r.child(Tag::warning().xsmall().child("Offline")),
            );
        let online = super::connected(state);
        let shield = h_flex()
            .flex_none()
            .size(px(52.))
            .rounded(px(16.))
            .justify_center()
            .bg(if online {
                style::success_soft(cx)
            } else {
                cx.theme().sidebar
            })
            .text_color(if online {
                cx.theme().success
            } else {
                cx.theme().muted_foreground
            })
            .child(
                Icon::new(if online {
                    gpui_kit::assets::IconName::ShieldCheck
                } else {
                    gpui_kit::assets::IconName::ShieldOff
                })
                .size(px(24.)),
            );
        let facts = h_flex()
            .items_start()
            .gap(px(24.))
            .child(
                style::fact("This device", identity, cx)
                    .flex_none()
                    .max_w(px(254.)),
            )
            .child(style::fact("Exit node", route, cx));
        style::card(cx).flex_none().p(px(20.)).child(
            h_flex().gap(px(20.)).child(shield).child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .font_semibold()
                            .text_size(px(24.))
                            .child(super::status(state)),
                    )
                    .child(facts),
            ),
        )
    }

    fn signed_out(&self, state: &TailnetState, cx: &Context<Self>) -> Div {
        let label = if state.login_pending {
            "Waiting for sign-in link…"
        } else {
            "Sign in with browser"
        };
        let icon = h_flex()
            .justify_center()
            .size(px(64.))
            .rounded(px(20.))
            .bg(style::warning_soft(cx))
            .text_color(cx.theme().warning)
            .child(Icon::new(gpui_kit::assets::IconName::LogIn).size(px(28.)));
        let heading = h_flex()
            .gap_2()
            .child(div().font_semibold().text_size(px(24.)).child("You're signed out of Tailscale"))
            .child(style::info(
                "sign-in-info",
                "Sign in to Tailscale in your browser to see your tailnet. Slipway picks up the change by itself.",
                cx,
            ));
        style::card(cx)
            .flex_1()
            .justify_center()
            .items_center()
            .gap(px(16.))
            .child(icon)
            .child(heading)
            .child(
                self.tailnet
                    .action_button("sign-in-browser", Action::SignIn, label, state),
            )
    }

    fn operator_banner(&self, cx: &Context<Self>) -> Div {
        style::operator_warning(
            self.copy_button(
                "copy-operator",
                OPERATOR_SETUP_COMMAND.into(),
                "Copy command",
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

    fn peer_list(&self, snapshot: &TailnetSnapshot, cx: &Context<Self>) -> (usize, AnyElement) {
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
            return (
                0,
                v_flex()
                    .id("peer-list")
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .p_2()
                            .text_color(cx.theme().muted_foreground)
                            .child(message),
                    )
                    .into_any_element(),
            );
        }
        let count = peers.len();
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

        (
            count,
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(list)
                .child(Scrollbar::vertical(&self.peer_scroll).viewport_from_layout())
                .into_any_element(),
        )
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
        let detail = std::iter::once(&peer.os)
            .chain(&peer.tags)
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        let identity = h_flex()
            .gap_1()
            .min_w_0()
            .child(div().truncate().font_semibold().child(name.to_owned()))
            .when(is_self, |r| {
                r.child(
                    Tag::secondary()
                        .rounded_full()
                        .xsmall()
                        .child("This device"),
                )
            })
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
        let seen = if peer.online {
            "Online".into()
        } else {
            format_last_seen(peer.last_seen, now)
        };
        let metadata = h_flex()
            .gap(px(12.))
            .min_w_0()
            .child(self.addresses(peer, "peer", cx))
            .child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(style::faint(cx))
                    .child(detail.clone()),
            );
        let names = if compact {
            h_flex()
                .flex_1()
                .min_w_0()
                .child(identity.flex_1())
                .child(metadata.flex_1())
        } else {
            v_flex().flex_1().min_w_0().child(identity).child(metadata)
        };
        h_flex()
            .w_full()
            .h(style::row_height(compact))
            .rounded(px(10.))
            .hover(|row| row.bg(cx.theme().list_hover))
            .px(px(24.))
            .gap(px(12.))
            .child(style::dot(peer.online, cx))
            .child(names)
            .when(!peer.dns_name.is_empty() && peer.dns_name != name, |row| {
                row.child(style::info(
                    format!("peer-{}", peer.id),
                    format!("{} · {detail}", peer.dns_name),
                    cx,
                ))
            })
            .child(
                div()
                    .w(px(110.))
                    .text_right()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(if peer.online {
                        cx.theme().success
                    } else {
                        style::faint(cx)
                    })
                    .child(seen),
            )
    }
}

impl Render for TailnetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.tailnet.state.read(cx);
        let mut pane = v_flex().size_full().p(px(24.)).gap(px(16.)).child(
            h_flex()
                .gap(px(12.))
                .child(style::title("Tailnet"))
                .when_some(
                    state
                        .snapshot()
                        .filter(|_| !state.needs_login())
                        .and_then(|s| s.tailnet_name.clone()),
                    |line, name| {
                        line.child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(style::faint(cx))
                                .child(name),
                        )
                    },
                ),
        );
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
            return pane.child(self.signed_out(state, cx));
        }
        pane.when_some(state.snapshot(), |view, snapshot| {
            let search = style::input(&self.search, cx)
                .small()
                .prefix(IconName::Search)
                .cleanable(true);
            let (count, list) = self.peer_list(snapshot, cx);
            let header = h_flex()
                .h(px(60.))
                .flex_none()
                .px(px(16.))
                .gap(px(12.))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(style::heading("My devices"))
                .child(
                    Tag::secondary()
                        .rounded_full()
                        .xsmall()
                        .child(count.to_string()),
                )
                .child(div().flex_1())
                .child(div().w(px(240.)).child(search));
            view.child(style::card(cx).flex_1().min_h_0().child(header).child(list))
        })
    }
}
