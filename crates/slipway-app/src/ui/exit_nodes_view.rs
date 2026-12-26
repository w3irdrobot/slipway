//! Virtualized exit node browser and group editor.
mod model;
mod rail;
use model::{
    BrowserRow, BrowserScope, GroupDraft, LocationChoice, build_browser_rows, node_subtitle,
};
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    label::Label,
    scroll::Scrollbar,
    switch::Switch,
    tag::Tag,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Size, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px, size,
};
use slipway_core::groups::{ExitNodeGroup, PinnedNode, RuleKind};
use slipway_core::tailscale::{NodeId, PeerInfo, TailnetSnapshot};

use super::{Tailnet, style};
use crate::config_store::ConfigStore;
use crate::state::{Action, Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    IndexPath,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    tab::{Tab, TabBar},
};

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
const GROUPS_HELP: &str = "Select a group to pin nodes to it. Pinned nodes are always members. Rules add any matching node.";
const RULES_HELP: &str =
    "All fields within one rule must match. A node matching any rule is included.";
const RULE_KINDS: [RuleKind; 3] = [RuleKind::Mullvad, RuleKind::Owned, RuleKind::Any];

impl SelectItem for LocationChoice {
    type Value = String;
    fn title(&self) -> gpui_kit::SharedString {
        if self.code.is_empty() || self.code == self.name {
            self.name.clone().into()
        } else {
            format!("{} ({})", self.name, self.code).into()
        }
    }
    fn value(&self) -> &String {
        &self.name
    }
}

type LocationSelect = SelectState<SearchableVec<LocationChoice>>;
const SECTION_HEADER_HEIGHT: Pixels = px(32.);
const LOCATION_HEADER_HEIGHT: Pixels = px(28.);

struct BrowserRowContext {
    compact: bool,
    active_id: Option<NodeId>,
    can_switch: bool,
    can_pin: bool,
    pinned_ids: HashSet<NodeId>,
}

impl BrowserRow {
    fn height(&self, compact: bool) -> Pixels {
        match self {
            Self::SectionHeader { .. } => SECTION_HEADER_HEIGHT,
            Self::Country { .. } | Self::City { .. } => LOCATION_HEADER_HEIGHT,
            Self::Node { .. } => style::row_height(compact),
        }
    }
}

pub(super) struct ExitNodesView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    scope: BrowserScope,
    search: Entity<InputState>,
    country_filter: Entity<LocationSelect>,
    city_filter: Entity<LocationSelect>,
    locations: [Vec<LocationChoice>; 2],
    rule_kind: Entity<SelectState<Vec<String>>>,
    member_scroll: VirtualListScrollHandle,
    browser_scroll: VirtualListScrollHandle,
    selected_group: Option<String>,
    editor: Option<GroupDraft>,
    editor_name: Entity<InputState>,
    rule_country: Entity<InputState>,
    rule_city: Entity<InputState>,
    rule_tags: Entity<InputState>,
    copied_operator: bool,
    copy_timer: Option<Task<()>>,
    _subscriptions: [Subscription; 7],
}

impl ExitNodesView {
    pub fn new(
        tailnet: Tailnet,
        config: Entity<ConfigStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search name, location, tag"));
        let locations = model::locations(tailnet.state.read(cx).snapshot());
        let [country_filter, city_filter] = locations.each_ref().map(|choices| {
            cx.new(|cx| {
                SelectState::new(SearchableVec::new(choices.clone()), None, window, cx)
                    .searchable(true)
            })
        });
        let kinds = RULE_KINDS.map(|k| k.label().to_owned()).to_vec();
        let rule_kind = cx.new(|cx| SelectState::new(kinds, Some(IndexPath::new(0)), window, cx));
        let editor_name = cx.new(|cx| InputState::new(window, cx).placeholder("Group name"));
        let rule_country = cx.new(|cx| InputState::new(window, cx).placeholder("Country code"));
        let rule_city = cx.new(|cx| InputState::new(window, cx).placeholder("City"));
        let rule_tags = cx.new(|cx| InputState::new(window, cx).placeholder("Tags"));

        let initial_selected = config
            .read(cx)
            .config()
            .exit_node_groups
            .first()
            .map(|group| group.name.clone());

        let subscriptions = [
            cx.observe_in(&tailnet.state, window, |this, state, window, cx| {
                let locations = model::locations(state.read(cx).snapshot());
                for ((previous, items), select) in this
                    .locations
                    .iter_mut()
                    .zip(locations)
                    .zip([&this.country_filter, &this.city_filter])
                {
                    if *previous != items {
                        *previous = items.clone();
                        select.update(cx, |s, cx| {
                            let selected = s.selected_value().cloned();
                            s.set_items(SearchableVec::new(items), window, cx);
                            if let Some(value) = selected {
                                s.set_selected_value(&value, window, cx);
                            }
                        });
                    }
                }
                cx.notify();
            }),
            cx.observe(&config, |this, config, cx| {
                this.sync_selected_group(config.read(cx));
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(
                &country_filter,
                |_, _, _: &SelectEvent<SearchableVec<LocationChoice>>, cx| cx.notify(),
            ),
            cx.subscribe(
                &city_filter,
                |_, _, _: &SelectEvent<SearchableVec<LocationChoice>>, cx| cx.notify(),
            ),
            cx.subscribe(
                &rule_kind,
                |view, _, event: &SelectEvent<Vec<String>>, cx| {
                    if let SelectEvent::Confirm(Some(label)) = event
                        && let Some(kind) =
                            RULE_KINDS.into_iter().find(|kind| kind.label() == label)
                        && let Some(draft) = view.editor.as_mut()
                    {
                        draft.new_rule_kind = kind;
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&editor_name, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];

        Self {
            tailnet,
            config,
            scope: BrowserScope::All,
            search,
            locations,
            rule_kind,
            member_scroll: VirtualListScrollHandle::new(),
            country_filter,
            city_filter,
            browser_scroll: VirtualListScrollHandle::new(),
            selected_group: initial_selected,
            editor: None,
            editor_name,
            rule_country,
            rule_city,
            rule_tags,
            copied_operator: false,
            copy_timer: None,
            _subscriptions: subscriptions,
        }
    }

    /// Changes the config and notifies its observers, such as this view's
    /// group selection and the tray setup. `Entity::update` does not notify on
    /// its own.
    fn edit_config<R>(
        &self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut ConfigStore) -> R,
    ) -> R {
        self.config.update(cx, |store, cx| {
            let result = edit(store);
            cx.notify();
            result
        })
    }

    fn sync_selected_group(&mut self, store: &ConfigStore) {
        let groups = &store.config().exit_node_groups;
        let still_present = self.selected_group.as_deref().is_some_and(|selected| {
            groups
                .iter()
                .any(|group| group.name.eq_ignore_ascii_case(selected))
        });
        if !still_present {
            self.selected_group = groups.first().map(|group| group.name.clone());
        }
    }

    fn start_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = Some(GroupDraft::new_empty());
        self.reset_editor_inputs("", window, cx);
        cx.notify();
    }

    fn start_edit_group(
        &mut self,
        group: &ExitNodeGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor = Some(GroupDraft::from_group(group));
        self.reset_editor_inputs(&group.name, window, cx);
        cx.notify();
    }

    fn reset_editor_inputs(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_kind.update(cx, |s, cx| {
            s.set_selected_index(Some(IndexPath::new(0)), window, cx)
        });
        let name = name.to_owned();
        self.editor_name
            .update(cx, |state, cx| state.set_value(name, window, cx));
        self.clear_rule_inputs(window, cx);
    }

    fn clear_rule_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_country
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.rule_city
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.rule_tags
            .update(cx, |state, cx| state.set_value("", window, cx));
    }

    fn save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.editor.as_ref() else {
            return;
        };
        let name = self.editor_name.read(cx).value().to_string();
        let group = draft.to_group(&name);
        let saved_name = group.name.clone();
        let original_name = draft.original_name.clone();

        let result = self.edit_config(cx, |store| {
            store.save_group(original_name.as_deref(), group)
        });

        match result {
            Ok(()) => {
                self.editor = None;
                self.selected_group = Some(saved_name);
            }
            Err(message) => {
                if let Some(draft) = self.editor.as_mut() {
                    draft.error = Some(message);
                }
            }
        }
        cx.notify();
    }

    fn toggle_pin_for_peer(&mut self, peer: &PeerInfo, cx: &mut Context<Self>) {
        let pin = PinnedNode::new(peer.id.clone(), device_name(peer));
        if let Some(draft) = self.editor.as_mut() {
            draft.toggle_pin(pin);
            cx.notify();
            return;
        }
        let Some(group_name) = self.selected_group.clone() else {
            return;
        };
        let _ = self.edit_config(cx, |store| store.toggle_pin(&group_name, pin));
    }

    fn delete_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let _ = self.edit_config(cx, |store| store.delete_group(name));
        cx.notify();
    }

    fn remove_pin(&mut self, group_name: &str, node_id: &NodeId, cx: &mut Context<Self>) {
        let _ = self.edit_config(cx, |store| store.remove_pin(group_name, node_id));
        cx.notify();
    }

    fn reload_config(&mut self, cx: &mut Context<Self>) {
        self.edit_config(cx, ConfigStore::reload);
        cx.notify();
    }

    fn active_pin_target<'a>(
        &'a self,
        store: &'a ConfigStore,
    ) -> Option<(String, HashSet<NodeId>)> {
        if let Some(draft) = self.editor.as_ref() {
            let label = draft
                .original_name
                .clone()
                .unwrap_or_else(|| "New group".into());
            let ids = draft.pinned.iter().map(|pin| pin.node_id.clone()).collect();
            return Some((label, ids));
        }

        let selected = self.selected_group.as_deref()?;
        let group = store
            .config()
            .exit_node_groups
            .iter()
            .find(|group| group.name.eq_ignore_ascii_case(selected))?;
        let ids = group.pinned.iter().map(|pin| pin.node_id.clone()).collect();
        Some((group.name.clone(), ids))
    }

    fn render_quick_actions(&self, state: &TailnetState) -> Div {
        let has_active_exit = state.active_exit_node_id().is_some();

        let actions_clear = self.tailnet.actions.clone();
        let clear_button = Button::new("clear-exit-node")
            .ghost()
            .small()
            .label("Clear exit node")
            .tooltip("Clear the active exit node")
            .disabled(!has_active_exit || !state.allows(&Action::ClearExitNode))
            .on_click(move |_, _, _| {
                let _ = actions_clear.try_send(Action::ClearExitNode);
            });

        let actions_suggested = self.tailnet.actions.clone();
        let suggested_button = Button::new("use-suggested-exit-node")
            .outline()
            .small()
            .label("Use suggested")
            .tooltip("Select Tailscale's suggested exit node")
            .disabled(!state.allows(&Action::UseSuggestedExitNode))
            .on_click(move |_, _, _| {
                let _ = actions_suggested.try_send(Action::UseSuggestedExitNode);
            });

        h_flex()
            .gap_2()
            .child(style::title("Exit Nodes"))
            .child(div().flex_1())
            .when(has_active_exit, |r| r.child(clear_button))
            .child(suggested_button)
    }

    fn browser_footer(&self, state: &TailnetState, store: &ConfigStore, cx: &Context<Self>) -> Div {
        let allow_lan_checked = state
            .allow_lan_access
            .unwrap_or(store.config().allow_lan_access);
        let allow_lan_disabled = !state.allows(&Action::SetAllowLanAccess(true));
        let actions_lan = self.tailnet.actions.clone();
        let lan_switch = Switch::new("allow-lan-access")
            .small()
            .checked(allow_lan_checked)
            .disabled(allow_lan_disabled)
            .label("Allow LAN access")
            .on_change(move |checked, _, _| {
                let allow = *checked;
                let _ = actions_lan.try_send(Action::SetAllowLanAccess(allow));
            });

        v_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(h_flex().gap_1().child(lan_switch).child(style::info(
                "lan-help",
                "Allow access to devices on your local network while routing through an exit node.",
                cx,
            )))
            .child(
                Button::new("reload-config")
                    .small()
                    .ghost()
                    .label("Reload config")
                    .on_click(cx.listener(|view, _, _, cx| view.reload_config(cx))),
            )
    }

    fn render_operator_banner(&self, cx: &Context<Self>) -> Div {
        let label = if self.copied_operator {
            "Copied"
        } else {
            "Copy command"
        };
        let copy_button = Button::new("exit-copy-operator")
            .outline()
            .small()
            .label(label)
            .tooltip(OPERATOR_SETUP_COMMAND)
            .on_click(cx.listener(|view, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(OPERATOR_SETUP_COMMAND.into()));
                view.copied_operator = true;
                let timer = cx.background_executor().timer(COPY_FEEDBACK_DURATION);
                view.copy_timer = Some(cx.spawn(async move |view, cx| {
                    timer.await;
                    let _ = view.update(cx, |view, cx| {
                        view.copied_operator = false;
                        cx.notify();
                    });
                }));
                cx.notify();
            }));

        style::operator_warning(copy_button, cx)
    }

    fn render_browser_pane(
        &self,
        state: &TailnetState,
        store: &ConfigStore,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let pin_target = self.active_pin_target(store);
        let compact = store.config().compact_lists;
        let scopes = [BrowserScope::All, BrowserScope::Own, BrowserScope::Mullvad];
        let mut counts = [0usize; 3];
        if let Some(s) = snapshot {
            for peer in s.peers.iter().filter(|p| p.is_exit_node_option) {
                counts[0] += 1;
                if peer.exit_node_kind == slipway_core::tailscale::ExitNodeKind::Mullvad {
                    counts[2] += 1
                } else if !peer.is_sharee_node {
                    counts[1] += 1
                }
            }
        }
        let scope = TabBar::new("scope")
            .segmented()
            .small()
            .children(
                ["All", "Own", "Mullvad"]
                    .into_iter()
                    .zip(counts)
                    .map(|(label, count)| Tab::new().label(format!("{label} {count}"))),
            )
            .selected_index(
                scopes
                    .iter()
                    .position(|item| *item == self.scope)
                    .unwrap_or_default(),
            )
            .on_click(cx.listener(move |view, index: &usize, _, cx| {
                view.scope = scopes[*index];
                cx.notify();
            }));
        let filters = v_flex()
            .gap(px(12.))
            .px(px(16.))
            .py(px(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(240.)).child(scope))
                    .child(
                        div().flex_1().min_w_0().child(
                            style::input(&self.search, cx)
                                .prefix(IconName::Search)
                                .small()
                                .cleanable(true),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Select::new(&self.country_filter)
                                .placeholder("All countries")
                                .small()
                                .cleanable(true),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            Select::new(&self.city_filter)
                                .placeholder("All cities")
                                .small()
                                .cleanable(true),
                        ),
                    ),
            )
            .when(self.editor.is_some(), |col| {
                let name = self.editor_name.read(cx).value();
                let label = if name.trim().is_empty() {
                    "New group"
                } else {
                    name.trim()
                };
                col.child(
                    h_flex()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(cx.theme().list_active)
                        .child(div().truncate().child(format!("Pinning to {label}")))
                        .child(style::info("pin-target", GROUPS_HELP, cx)),
                )
            });
        let list_area = match snapshot {
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new("Waiting for Tailscale status…"))
                .into_any_element(),
            Some(snapshot) => {
                let query = self.search.read(cx).value();
                let country = self
                    .country_filter
                    .read(cx)
                    .selected_value()
                    .map_or("", String::as_str);
                let city = self
                    .city_filter
                    .read(cx)
                    .selected_value()
                    .map_or("", String::as_str);
                let rows = Rc::new(build_browser_rows(
                    &snapshot.peers,
                    self.scope,
                    &query,
                    country,
                    city,
                ));

                if rows.is_empty() {
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("No exit nodes match your filters."),
                        )
                        .into_any_element()
                } else {
                    let item_sizes = Rc::new(
                        rows.iter()
                            .map(|row| size(px(0.), row.height(compact)))
                            .collect::<Vec<Size<Pixels>>>(),
                    );
                    let row_ctx = BrowserRowContext {
                        compact,
                        active_id: state.active_exit_node_id().cloned(),
                        can_switch: state.allows_exit_node_switch(),
                        can_pin: pin_target.is_some()
                            && (self.editor.is_some() || store.can_save()),
                        pinned_ids: pin_target.map(|(_, ids)| ids).unwrap_or_default(),
                    };

                    let list = v_virtual_list(
                        cx.entity(),
                        "exit-node-browser",
                        item_sizes,
                        move |view, visible_range: Range<usize>, _window, cx| {
                            visible_range
                                .map(|index| {
                                    let Some(row) = rows.get(index) else {
                                        return div().into_any_element();
                                    };
                                    view.render_browser_row(index, row, &row_ctx, cx)
                                })
                                .collect::<Vec<AnyElement>>()
                        },
                    )
                    .track_scroll(&self.browser_scroll);

                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(list)
                        .child(Scrollbar::vertical(&self.browser_scroll).viewport_from_layout())
                        .into_any_element()
                }
            }
        };

        style::card(cx)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(filters)
            .child(list_area)
    }

    fn render_browser_row(
        &self,
        index: usize,
        row: &BrowserRow,
        row_ctx: &BrowserRowContext,
        cx: &Context<Self>,
    ) -> AnyElement {
        match row {
            BrowserRow::SectionHeader { title, count } => h_flex()
                .w_full()
                .h(SECTION_HEADER_HEIGHT)
                .px(px(24.))
                .gap_2()
                .child(style::caption(title, cx))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(style::faint(cx))
                        .child(count.to_string()),
                )
                .into_any_element(),
            BrowserRow::Country { name, code, count } => h_flex()
                .w_full()
                .h(LOCATION_HEADER_HEIGHT)
                .px(px(24.))
                .gap_2()
                .when(!code.is_empty(), |r| {
                    r.child(
                        div()
                            .rounded(px(4.))
                            .px_1()
                            .bg(cx.theme().sidebar)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .child(code.clone()),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .font_semibold()
                        .text_size(px(12.))
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(style::faint(cx))
                        .child(format!("{count} nodes")),
                )
                .into_any_element(),
            BrowserRow::City { name, count } => h_flex()
                .w_full()
                .h(LOCATION_HEADER_HEIGHT)
                .pl(px(46.))
                .pr(px(24.))
                .justify_between()
                .child(
                    div()
                        .truncate()
                        .font_semibold()
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground)
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(style::faint(cx))
                        .child(count.to_string()),
                )
                .into_any_element(),
            BrowserRow::Node { peer } => {
                let is_active = row_ctx.active_id.as_ref() == Some(&peer.id);
                let is_pinned = row_ctx.pinned_ids.contains(&peer.id);
                let name = device_name(peer).to_owned();
                let subtitle = node_subtitle(peer);
                let membership = self.editor.as_ref().and_then(|draft| {
                    if is_pinned {
                        Some("Pinned")
                    } else if draft.rules.iter().any(|rule| rule.matches(peer)) {
                        Some("via rule")
                    } else {
                        None
                    }
                });

                let actions = self.tailnet.actions.clone();
                let node_id = peer.id.clone();
                let use_button = Button::new(("browser-use", index))
                    .xsmall()
                    .outline()
                    .label("Use")
                    .disabled(is_active || !peer.online || !row_ctx.can_switch)
                    .on_click(move |_, _, _| {
                        let _ = actions.try_send(Action::SetExitNode(node_id.clone()));
                    });

                let pin_peer = peer.as_ref().clone();
                let pin_button = Button::new(("browser-pin", index))
                    .xsmall()
                    .icon(IconName::Pin)
                    .tooltip(if is_pinned {
                        "Unpin from group"
                    } else if row_ctx.can_pin {
                        "Pin to group"
                    } else {
                        "Create a group to pin nodes"
                    })
                    .ghost()
                    .text_color(if is_pinned {
                        cx.theme().primary
                    } else {
                        style::faint(cx)
                    })
                    .disabled(!row_ctx.can_pin)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.toggle_pin_for_peer(&pin_peer, cx);
                    }));

                let identity = h_flex()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .font_semibold()
                            .truncate()
                            .when(!peer.online, |d| d.text_color(cx.theme().muted_foreground))
                            .child(name),
                    )
                    .when(is_active, |r| r.child(style::accent_tag("Active", cx)))
                    .when_some(membership, |r, label| r.child(style::accent_tag(label, cx)))
                    .when(peer.is_sharee_node, |r| {
                        r.child(
                            Tag::secondary()
                                .outline()
                                .xsmall()
                                .rounded_full()
                                .child("Shared"),
                        )
                    });
                let details = if row_ctx.compact {
                    h_flex().gap_3()
                } else {
                    v_flex().gap(px(3.))
                };
                let details =
                    details
                        .flex_1()
                        .min_w_0()
                        .child(identity)
                        .when_some(subtitle, |r, text| {
                            r.child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(style::faint(cx))
                                    .child(text),
                            )
                        });
                let line = h_flex()
                    .size_full()
                    .rounded(px(10.))
                    .when(is_active, |r| {
                        r.bg(cx.theme().list_active)
                            .border_l(px(3.))
                            .border_color(cx.theme().primary)
                    })
                    .when(!is_active, |r| r.hover(|h| h.bg(cx.theme().list_hover)))
                    .gap(px(12.))
                    .px(px(16.))
                    .child(style::dot(peer.online, cx))
                    .child(details)
                    .child(pin_button)
                    .when(!is_active, |r| r.child(use_button));
                div()
                    .w_full()
                    .px(px(8.))
                    .h(style::row_height(row_ctx.compact))
                    .child(line)
                    .into_any_element()
            }
        }
    }
}

impl Render for ExitNodesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.tailnet.state.read(cx);
        let store = self.config.read(cx);
        let snapshot = state.snapshot();

        v_flex()
            .size_full()
            .px(px(24.))
            .pt(px(24.))
            .pb(px(16.))
            .gap(px(16.))
            .child(self.render_quick_actions(state))
            .when(state.daemon == Daemon::Unavailable, |view| {
                view.child(style::warning(
                    cx,
                    "exit-daemon-unavailable",
                    style::DAEMON_UNAVAILABLE,
                ))
            })
            .when(state.operator_required, |view| {
                view.child(self.render_operator_banner(cx))
            })
            .when_some(store.load_error(), |view, message| {
                view.child(style::error(
                    cx,
                    "config-load-error",
                    format!("Cannot load config. Saving is paused. {message}"),
                ))
            })
            .when_some(store.save_error(), |view, message| {
                view.child(style::error(
                    cx,
                    "config-save-error",
                    format!("Could not save config: {message}"),
                ))
            })
            .when_some(state.problem, |view, problem| {
                view.child(style::error(cx, "exit-tailscale-problem", problem))
            })
            .child(
                // `h_flex` centers its children on the cross axis, so the panes
                // keep their content height and their `flex_1` list areas
                // collapse to zero. Stretch them to fill the row instead.
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap(px(16.))
                    .child(self.render_browser_pane(state, store, snapshot, cx))
                    .child(self.render_groups_pane(state, store, snapshot, cx)),
            )
    }
}

#[cfg(test)]
mod tests;
