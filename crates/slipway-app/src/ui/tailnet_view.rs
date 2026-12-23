use std::time::Duration;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    tag::Tag,
    v_flex,
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Div, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _,
};
use jiff::Timestamp;
use slipway_core::tailscale::{PeerInfo, TailnetSnapshot};

use super::Tailnet;
use crate::state::{
    Action, Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name, filter_peers,
    format_last_seen,
};

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

pub(super) struct TailnetView {
    tailnet: Tailnet,
    search: Entity<InputState>,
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
        let button = Button::new("connection-action")
            .primary()
            .label(action_label)
            .disabled(!state.allows(action))
            .on_click(move |_, _, _| {
                let _ = actions.try_send(action);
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

    fn peer_list(&self, snapshot: &TailnetSnapshot, cx: &Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value();
        let mut peers = filter_peers(&snapshot.peers, &query).peekable();
        let now = Timestamp::now();
        let mut list = v_flex().id("peer-list").flex_1().min_h_0();
        if peers.peek().is_none() {
            let message = if query.trim().is_empty() {
                "No peers to display."
            } else {
                "No peers match your search."
            };
            list = list.child(
                div()
                    .p_2()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            );
        }

        list.children(peers.map(|peer| self.peer_row(peer, now, cx)))
            .overflow_y_scrollbar()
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

fn exit_node_label(snapshot: &TailnetSnapshot) -> Option<String> {
    let exit = snapshot.exit_node.as_ref()?;
    let name = snapshot
        .peers
        .iter()
        .find(|peer| peer.id == exit.id)
        .map_or(exit.id.as_str(), device_name);
    let availability = if exit.online { "" } else { " (offline)" };
    Some(format!("Exit node: {name}{availability}"))
}
