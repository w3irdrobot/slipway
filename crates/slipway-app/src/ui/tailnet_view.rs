use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, VirtualListScrollHandle,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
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

use super::Tailnet;
use crate::state::{
    Action, Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name, exit_node_label,
    filter_tailnet_peers, format_last_seen,
};

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
const PEER_ROW_BASE_HEIGHT: Pixels = px(84.);
const PEER_DNS_LINE_HEIGHT: Pixels = px(20.);
const PEER_IPS_LINE_HEIGHT: Pixels = px(36.);
const PEER_EXTRA_TAGS_HEIGHT: Pixels = px(28.);

pub(super) struct TailnetView {
    tailnet: Tailnet,
    search: Entity<InputState>,
    peer_scroll: VirtualListScrollHandle,
    copied: Option<ElementId>,
    copy_timer: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl TailnetView {
    pub fn new(tailnet: Tailnet, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search peers"));
        let subscriptions = [
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];

        Self {
            tailnet,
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
        tooltip: &'static str,
        cx: &Context<Self>,
    ) -> Button {
        let id = id.into();
        let label = if self.copied.as_ref() == Some(&id) {
            "Copied"
        } else {
            label
        };
        Button::new(id.clone())
            .outline()
            .small()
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
        let mut identity = v_flex().gap_1().min_w_0();
        if let Some(device) = snapshot.and_then(|snapshot| snapshot.self_node.as_ref()) {
            identity = identity.child(
                div()
                    .truncate()
                    .text_lg()
                    .child(device_name(device).to_owned()),
            );
        }
        if let Some(tailnet) = snapshot.and_then(|snapshot| snapshot.tailnet_name.as_ref()) {
            identity = identity.child(
                div()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tailnet.clone()),
            );
        }
        identity = identity.child(Label::new(state.status_label()));

        let action = if state.needs_login() {
            Action::SignIn
        } else {
            state.connection_action()
        };
        let action_label = if state.login_pending {
            "Waiting for sign-in link…"
        } else {
            action.label()
        };
        let actions = self.tailnet.actions.clone();
        let button_action = action.clone();
        let button = Button::new("connection-action")
            .primary()
            .label(action_label)
            .disabled(!state.allows(&action))
            .on_click(move |_, _, _| {
                let _ = actions.try_send(button_action.clone());
            });

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(identity)
                    .child(button),
            )
            .when_some(snapshot.and_then(exit_node_label), |header, label| {
                header.child(Tag::info().small().child(label))
            })
    }

    fn operator_banner(&self, cx: &Context<Self>) -> Div {
        let command = OPERATOR_SETUP_COMMAND;
        v_flex()
            .gap_2()
            .child(Alert::warning(
                "operator-required",
                "Read-only. Run this command in a terminal to let Slipway change Tailscale settings.",
            ))
            .child(
                h_flex().items_center().flex_wrap().gap_2()
                    .child(div().font_family(cx.theme().mono_font_family.clone()).text_sm().child(command))
                    .child(self.copy_button("copy-operator", command.into(), "Copy command", "Copy operator setup command", cx)),
            )
    }

    fn peer_list(&self, snapshot: &TailnetSnapshot, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).value();
        let peers: Rc<Vec<PeerInfo>> = Rc::new(
            filter_tailnet_peers(&snapshot.peers, &query)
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

        let item_sizes: Rc<Vec<Size<Pixels>>> = Rc::new(
            peers
                .iter()
                .map(|peer| size(px(0.), peer_row_height(peer)))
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
                        view.peer_row(peer, now, cx).into_any_element()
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

    fn peer_row(&self, peer: &PeerInfo, now: Timestamp, cx: &Context<Self>) -> impl IntoElement {
        let availability = if peer.online {
            Tag::success().small().child("Online")
        } else {
            Tag::secondary().small().child("Offline")
        };

        let details = h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(availability)
            .when(!peer.online, |row| {
                row.child(Label::new(format_last_seen(peer.last_seen, now)))
            })
            .when(!peer.os.is_empty(), |row| {
                row.child(Label::new(peer.os.clone()))
            })
            .when(
                peer.is_exit_node_option || peer.is_active_exit_node,
                |row| {
                    let label = if peer.is_active_exit_node {
                        "Active exit node"
                    } else {
                        "Exit node"
                    };
                    row.child(Tag::info().small().child(label))
                },
            )
            .when(peer.is_subnet_router, |row| {
                row.child(Tag::info().small().child("Subnet router"))
            })
            .children(
                peer.tags
                    .iter()
                    .map(|tag| Tag::secondary().small().child(tag.clone())),
            );

        let addresses = h_flex()
            .flex_wrap()
            .gap_2()
            .children(peer.tailscale_ips.iter().map(|ip| {
                let address = ip.to_string();
                let id = format!("peer-ip:{}:{address}", peer.id);
                self.copy_button(id, address.clone(), &address, "Copy Tailscale IP", cx)
            }));

        let name = device_name(peer);
        v_flex()
            .w_full()
            .h(peer_row_height(peer))
            .border_t_1()
            .border_color(cx.theme().border)
            .px_2()
            .py_3()
            .gap_2()
            .child(div().font_semibold().truncate().child(name.to_owned()))
            .when(!peer.dns_name.is_empty() && peer.dns_name != name, |row| {
                row.child(
                    div()
                        .text_sm()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(peer.dns_name.clone()),
                )
            })
            .child(details)
            .when(!peer.tailscale_ips.is_empty(), |row| row.child(addresses))
    }
}

fn peer_row_height(peer: &PeerInfo) -> Pixels {
    let name = device_name(peer);
    let mut height = PEER_ROW_BASE_HEIGHT;
    if !peer.dns_name.is_empty() && peer.dns_name != name {
        height += PEER_DNS_LINE_HEIGHT;
    }
    if !peer.tailscale_ips.is_empty() {
        height += PEER_IPS_LINE_HEIGHT;
    }
    if peer.tags.len() > 3 {
        height += PEER_EXTRA_TAGS_HEIGHT;
    }
    height
}

impl Render for TailnetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.tailnet.state.read(cx);
        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .child(self.header(state, cx))
            .when(state.daemon == Daemon::Unavailable, |view| {
                view.child(Alert::warning(
                    "daemon-unavailable",
                    "Slipway can’t reach tailscaled. Check that the service is running. Slipway will retry automatically.",
                ))
            })
            .when(state.snapshot().is_some() && state.want_running.is_none() && !state.operator_required, |view| {
                view.child(Alert::warning("prefs-unavailable", "Could not read Tailscale preferences. Slipway will retry automatically."))
            })
            .when(state.operator_required, |view| view.child(self.operator_banner(cx)))
            .when_some(state.problem, |view, problem| {
                view.child(Alert::error("tailscale-problem", problem))
            })
            .when(state.needs_login(), |view| {
                view.child(Alert::info("login-required", "Sign in to Tailscale in your browser to see your tailnet."))
            })
            .when_some(state.snapshot(), |view, snapshot| {
                view.child(Input::new(&self.search).cleanable(true))
                    .child(self.peer_list(snapshot, cx))
            })
    }
}
