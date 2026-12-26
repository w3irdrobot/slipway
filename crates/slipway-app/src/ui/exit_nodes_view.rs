//! Exit Nodes view: quick actions, hybrid exit-node groups with an inline
//! editor, and a virtualized Own / Mullvad exit-node browser.

use std::collections::{BTreeMap, HashSet};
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
    scroll::{ScrollableElement as _, Scrollbar},
    switch::Switch,
    tag::Tag,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Size, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder as _, px, size,
};
use slipway_core::groups::{ExitNodeGroup, GroupRule, PinnedNode, RuleKind};
use slipway_core::tailscale::{ExitNodeKind, NodeId, PeerInfo, TailnetSnapshot};

use super::Tailnet;
use crate::config_store::ConfigStore;
use crate::state::{
    Action, Daemon, OPERATOR_SETUP_COMMAND, TailnetState, device_name, exit_node_label,
    format_location,
};

const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
const GROUPS_PANE_WIDTH: Pixels = px(270.);
const SECTION_HEADER_HEIGHT: Pixels = px(32.);
const LOCATION_HEADER_HEIGHT: Pixels = px(28.);
const NODE_ROW_HEIGHT: Pixels = px(56.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BrowserScope {
    #[default]
    All,
    Own,
    Mullvad,
}

#[derive(Clone, Debug, PartialEq)]
enum BrowserRow {
    SectionHeader { title: String, count: usize },
    LocationHeader { label: String, count: usize },
    Node { peer: Box<PeerInfo> },
}

struct BrowserRowContext {
    active_id: Option<NodeId>,
    can_switch: bool,
    can_pin: bool,
    pinned_ids: HashSet<NodeId>,
}

impl BrowserRow {
    fn height(&self) -> Pixels {
        match self {
            Self::SectionHeader { .. } => SECTION_HEADER_HEIGHT,
            Self::LocationHeader { .. } => LOCATION_HEADER_HEIGHT,
            Self::Node { .. } => NODE_ROW_HEIGHT,
        }
    }
}

#[derive(Clone, Debug)]
struct GroupDraft {
    /// `None` when creating a new group; `Some(original_name)` when editing.
    original_name: Option<String>,
    pinned: Vec<PinnedNode>,
    rules: Vec<GroupRule>,
    new_rule_kind: RuleKind,
    error: Option<String>,
}

impl GroupDraft {
    fn new_empty() -> Self {
        Self {
            original_name: None,
            pinned: Vec::new(),
            rules: Vec::new(),
            new_rule_kind: RuleKind::Mullvad,
            error: None,
        }
    }

    fn from_group(group: &ExitNodeGroup) -> Self {
        Self {
            original_name: Some(group.name.clone()),
            pinned: group.pinned.clone(),
            rules: group.rules.clone(),
            new_rule_kind: RuleKind::Mullvad,
            error: None,
        }
    }

    fn to_group(&self, name: &str) -> ExitNodeGroup {
        ExitNodeGroup {
            name: name.trim().to_owned(),
            pinned: self.pinned.clone(),
            rules: self.rules.clone(),
        }
    }

    fn toggle_pin(&mut self, pin: PinnedNode) {
        if let Some(index) = self
            .pinned
            .iter()
            .position(|existing| existing.node_id == pin.node_id)
        {
            self.pinned.remove(index);
        } else {
            self.pinned.push(pin);
        }
    }

    fn add_rule(&mut self, country_code: &str, city: &str, tags_raw: &str) {
        let country_code = non_empty_owned(country_code);
        let city = non_empty_owned(city);
        let tags = parse_tags_input(tags_raw);
        let rule = GroupRule {
            kind: self.new_rule_kind,
            country_code,
            city,
            tags,
        };
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        }
    }
}

pub(super) struct ExitNodesView {
    tailnet: Tailnet,
    config: Entity<ConfigStore>,
    scope: BrowserScope,
    search: Entity<InputState>,
    country_filter: Entity<InputState>,
    city_filter: Entity<InputState>,
    browser_scroll: VirtualListScrollHandle,
    selected_group: Option<String>,
    editor: Option<GroupDraft>,
    editor_name: Entity<InputState>,
    rule_country: Entity<InputState>,
    rule_city: Entity<InputState>,
    rule_tags: Entity<InputState>,
    copied_operator: bool,
    copy_timer: Option<Task<()>>,
    _subscriptions: [Subscription; 6],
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
        let country_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Country (e.g. CH)"));
        let city_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("City (e.g. Zurich)"));
        let editor_name = cx.new(|cx| InputState::new(window, cx).placeholder("Group name"));
        let rule_country =
            cx.new(|cx| InputState::new(window, cx).placeholder("Country code (e.g. CH)"));
        let rule_city = cx.new(|cx| InputState::new(window, cx).placeholder("City (e.g. Zurich)"));
        let rule_tags =
            cx.new(|cx| InputState::new(window, cx).placeholder("Tags (e.g. tag:exit)"));

        let initial_selected = config
            .read(cx)
            .config()
            .exit_node_groups
            .first()
            .map(|group| group.name.clone());

        let subscriptions = [
            cx.observe(&tailnet.state, |_, _, cx| cx.notify()),
            cx.observe(&config, |this, config, cx| {
                this.sync_selected_group(config.read(cx));
                cx.notify();
            }),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&country_filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&city_filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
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

    fn render_quick_actions(
        &self,
        state: &TailnetState,
        store: &ConfigStore,
        cx: &Context<Self>,
    ) -> Div {
        let active_summary = state
            .snapshot()
            .and_then(exit_node_label)
            .unwrap_or_else(|| "Exit node: None".into());
        let has_active_exit = state.active_exit_node_id().is_some();

        let actions_clear = self.tailnet.actions.clone();
        let clear_button = Button::new("clear-exit-node")
            .outline()
            .small()
            .label("None")
            .tooltip("Clear the active exit node")
            .disabled(!has_active_exit || !state.allows(&Action::ClearExitNode))
            .on_click(move |_, _, _| {
                let _ = actions_clear.try_send(Action::ClearExitNode);
            });

        let actions_suggested = self.tailnet.actions.clone();
        let suggested_button = Button::new("use-suggested-exit-node")
            .outline()
            .small()
            .label("Use Suggested")
            .tooltip("Select Tailscale's suggested exit node")
            .disabled(!state.allows(&Action::UseSuggestedExitNode))
            .on_click(move |_, _, _| {
                let _ = actions_suggested.try_send(Action::UseSuggestedExitNode);
            });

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
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(div().font_semibold().truncate().child(active_summary))
                    .child(
                        h_flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(clear_button)
                            .child(suggested_button)
                            .child(lan_switch),
                    ),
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
            .tooltip("Copy operator setup command")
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

        v_flex()
            .gap_2()
            .child(Alert::warning(
                "exit-operator-required",
                "Read-only. Run this command in a terminal to let Slipway change Tailscale settings.",
            ))
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .child(OPERATOR_SETUP_COMMAND),
                    )
                    .child(copy_button),
            )
    }

    fn render_config_error_banner(&self, message: &str, cx: &Context<Self>) -> Div {
        let reload_button = Button::new("reload-config")
            .outline()
            .small()
            .label("Reload config")
            .on_click(cx.listener(|view, _, _, cx| view.reload_config(cx)));

        v_flex()
            .gap_2()
            .child(Alert::error(
                "config-load-error",
                format!(
                    "Config could not be loaded (saving is paused so your file is not overwritten): {message}"
                ),
            ))
            .child(h_flex().child(reload_button))
    }

    fn render_groups_pane(
        &self,
        state: &TailnetState,
        store: &ConfigStore,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let can_save = store.can_save();
        let header = h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().font_semibold().child("Groups"))
            .when(self.editor.is_none(), |header| {
                header.child(
                    Button::new("new-group")
                        .outline()
                        .small()
                        .label("+ New")
                        .disabled(!can_save)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.start_new_group(window, cx);
                        })),
                )
            });

        let body = if let Some(draft) = self.editor.as_ref() {
            self.render_group_editor(draft, snapshot, cx)
                .into_any_element()
        } else {
            self.render_groups_browser(state, store, snapshot, cx)
                .into_any_element()
        };

        v_flex()
            .w(GROUPS_PANE_WIDTH)
            .flex_shrink_0()
            .min_h_0()
            .gap_2()
            .pr_2()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(header)
            .child(
                v_flex()
                    .id("groups-pane-scroll")
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(body)
                    .overflow_y_scrollbar(),
            )
    }

    fn render_groups_browser(
        &self,
        state: &TailnetState,
        store: &ConfigStore,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let groups = &store.config().exit_node_groups;
        if groups.is_empty() {
            return v_flex().child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "No groups yet. Create a group to combine pinned nodes and dynamic rules.",
                    ),
            );
        }

        let mut container = v_flex().gap_2();
        for (index, group) in groups.iter().enumerate() {
            let is_selected = self
                .selected_group
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&group.name));
            let resolved = snapshot.map(|snap| group.resolve(snap));
            let count_text = match &resolved {
                Some(res) => format!("{}/{}", res.online.len(), res.total_candidates()),
                None => format!("{} pinned", group.pinned.len()),
            };
            let missing_count = resolved.as_ref().map_or(0, |res| res.missing_pinned.len());

            let select_name = group.name.clone();
            let select_button = Button::new(("select-group", index))
                .outline()
                .small()
                .w_full()
                .label(format!("{}  ({count_text})", group.name))
                .when(is_selected, |btn| btn.primary())
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.selected_group = Some(select_name.clone());
                    cx.notify();
                }));

            container = container.child(v_flex().gap_1().child(select_button).when(
                missing_count > 0,
                |row| {
                    row.child(
                        Tag::warning()
                            .small()
                            .child(format!("{missing_count} missing pinned")),
                    )
                },
            ));
        }

        if let Some(selected_name) = self.selected_group.as_deref()
            && let Some(group) = groups
                .iter()
                .find(|group| group.name.eq_ignore_ascii_case(selected_name))
        {
            container = container
                .child(self.render_selected_group_detail(group, state, store, snapshot, cx));
        }

        container
    }

    fn render_selected_group_detail(
        &self,
        group: &ExitNodeGroup,
        state: &TailnetState,
        store: &ConfigStore,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let can_save = store.can_save();
        let edit_group = group.clone();
        let delete_name = group.name.clone();
        let active_id = state.active_exit_node_id();
        let can_switch = state.allows_exit_node_switch();

        let header = h_flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(div().font_semibold().truncate().child(group.name.clone()))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("edit-selected-group")
                            .outline()
                            .xsmall()
                            .label("Edit")
                            .disabled(!can_save)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.start_edit_group(&edit_group, window, cx);
                            })),
                    )
                    .child(
                        Button::new("delete-selected-group")
                            .danger()
                            .xsmall()
                            .label("Delete")
                            .disabled(!can_save)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.delete_group(&delete_name, cx);
                            })),
                    ),
            );

        let mut detail = v_flex()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .gap_2()
            .child(header);

        if !group.rules.is_empty() {
            let rules_row = h_flex().flex_wrap().gap_1().children(
                group
                    .rules
                    .iter()
                    .map(|rule| Tag::secondary().small().child(rule.summary())),
            );
            detail = detail.child(rules_row);
        }

        let Some(snapshot) = snapshot else {
            return detail.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Waiting for Tailscale status to resolve group nodes."),
            );
        };

        let resolved = group.resolve(snapshot);
        if resolved.online.is_empty()
            && resolved.offline.is_empty()
            && resolved.missing_pinned.is_empty()
        {
            return detail.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No exit nodes match this group."),
            );
        }

        for (index, peer) in resolved.online.iter().enumerate() {
            let is_active = active_id == Some(&peer.id);
            let node_id = peer.id.clone();
            let actions = self.tailnet.actions.clone();
            let button = Button::new(("group-online-use", index))
                .xsmall()
                .when(is_active, |btn| btn.primary().label("Active"))
                .when(!is_active, |btn| btn.outline().label("Use"))
                .disabled(is_active || !can_switch)
                .on_click(move |_, _, _| {
                    let _ = actions.try_send(Action::SetExitNode(node_id.clone()));
                });

            let subtitle = peer.location.as_ref().and_then(format_location);
            detail = detail.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_sm()
                                    .truncate()
                                    .child(device_name(peer).to_owned()),
                            )
                            .when_some(subtitle, |col, loc| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(loc),
                                )
                            }),
                    )
                    .child(button),
            );
        }

        for peer in &resolved.offline {
            detail = detail.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .opacity(0.6)
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(device_name(peer).to_owned()),
                    )
                    .child(Tag::secondary().small().child("Offline")),
            );
        }

        for (index, pin) in resolved.missing_pinned.iter().enumerate() {
            let display_name = if pin.last_known_name.is_empty() {
                pin.node_id.as_str()
            } else {
                pin.last_known_name.as_str()
            };
            let group_name = group.name.clone();
            let missing_id = pin.node_id.clone();

            detail = detail.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .py_1()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(div().text_sm().truncate().child(display_name.to_owned()))
                            .child(Tag::warning().small().child("Missing pin")),
                    )
                    .child(
                        Button::new(("remove-missing-pin", index))
                            .outline()
                            .xsmall()
                            .label("Remove")
                            .disabled(!can_save)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.remove_pin(&group_name, &missing_id, cx);
                            })),
                    ),
            );
        }

        detail
    }

    fn render_group_editor(
        &self,
        draft: &GroupDraft,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let title = if draft.original_name.is_some() {
            "Edit group"
        } else {
            "New group"
        };

        let preview = snapshot.map(|snap| {
            let draft_name = self.editor_name.read(cx).value();
            let resolved = draft.to_group(&draft_name).resolve(snap);
            format!(
                "Matches {} online · {} offline",
                resolved.online.len(),
                resolved.offline.len()
            )
        });

        let kind_buttons = h_flex().gap_1().children(
            [RuleKind::Mullvad, RuleKind::Owned, RuleKind::Any]
                .into_iter()
                .enumerate()
                .map(|(index, kind)| {
                    let active = draft.new_rule_kind == kind;
                    Button::new(("rule-kind", index))
                        .xsmall()
                        .label(kind.label())
                        .when(active, |btn| btn.primary())
                        .when(!active, |btn| btn.outline())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(draft) = view.editor.as_mut() {
                                draft.new_rule_kind = kind;
                                cx.notify();
                            }
                        }))
                }),
        );

        let add_rule_button = Button::new("add-rule")
            .outline()
            .small()
            .label("Add rule")
            .on_click(cx.listener(|view, _, window, cx| {
                let country = view.rule_country.read(cx).value().to_string();
                let city = view.rule_city.read(cx).value().to_string();
                let tags = view.rule_tags.read(cx).value().to_string();
                if let Some(draft) = view.editor.as_mut() {
                    draft.add_rule(&country, &city, &tags);
                }
                view.clear_rule_inputs(window, cx);
                cx.notify();
            }));

        let mut pinned_section = v_flex()
            .gap_1()
            .child(div().text_sm().font_semibold().child("Pinned nodes"));
        if draft.pinned.is_empty() {
            pinned_section = pinned_section.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Click Pin on any exit node on the right to pin it here."),
            );
        } else {
            for (index, pin) in draft.pinned.iter().enumerate() {
                let label = if pin.last_known_name.is_empty() {
                    pin.node_id.as_str()
                } else {
                    pin.last_known_name.as_str()
                };
                let remove_id = pin.node_id.clone();
                pinned_section = pinned_section.child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(div().text_sm().truncate().child(label.to_owned()))
                        .child(
                            Button::new(("draft-remove-pin", index))
                                .outline()
                                .xsmall()
                                .label("Remove")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(draft) = view.editor.as_mut() {
                                        draft.pinned.retain(|entry| entry.node_id != remove_id);
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }
        }

        let mut rules_section = v_flex()
            .gap_1()
            .child(div().text_sm().font_semibold().child("Dynamic rules"));
        for (index, rule) in draft.rules.iter().enumerate() {
            rules_section = rules_section.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(div().text_xs().truncate().child(rule.summary()))
                    .child(
                        Button::new(("draft-remove-rule", index))
                            .outline()
                            .xsmall()
                            .label("Remove")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(draft) = view.editor.as_mut() {
                                    if index < draft.rules.len() {
                                        draft.rules.remove(index);
                                    }
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        let save_cancel = h_flex()
            .gap_2()
            .pt_1()
            .child(
                Button::new("save-group")
                    .primary()
                    .small()
                    .label("Save")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.save_editor(cx);
                    })),
            )
            .child(
                Button::new("cancel-group")
                    .outline()
                    .small()
                    .label("Cancel")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.editor = None;
                        cx.notify();
                    })),
            );

        v_flex()
            .gap_2()
            .child(div().text_sm().font_semibold().child(title))
            .child(Input::new(&self.editor_name).small())
            .when_some(draft.error.as_ref(), |col, message| {
                col.child(Alert::error("group-editor-error", message.clone()))
            })
            .when_some(preview, |col, summary| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary),
                )
            })
            .child(pinned_section)
            .child(rules_section)
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().text_xs().font_semibold().child("Add dynamic rule"))
                    .child(kind_buttons)
                    .child(Input::new(&self.rule_country).small())
                    .child(Input::new(&self.rule_city).small())
                    .child(Input::new(&self.rule_tags).small())
                    .child(add_rule_button),
            )
            .child(save_cancel)
    }

    fn render_browser_pane(
        &self,
        state: &TailnetState,
        store: &ConfigStore,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let (own_total, mullvad_total) = snapshot.map_or((0, 0), count_exit_nodes);
        let pin_target = self.active_pin_target(store);
        let pin_hint = match &pin_target {
            Some((name, _)) => format!("Pinning to: {name}"),
            None => "Create a group to pin nodes".into(),
        };

        let scope_buttons = h_flex().gap_1().children(
            [
                (
                    BrowserScope::All,
                    format!("All ({})", own_total + mullvad_total),
                ),
                (BrowserScope::Own, format!("Own ({own_total})")),
                (BrowserScope::Mullvad, format!("Mullvad ({mullvad_total})")),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (scope, label))| {
                let active = self.scope == scope;
                Button::new(("browser-scope", index))
                    .xsmall()
                    .label(label)
                    .when(active, |btn| btn.primary())
                    .when(!active, |btn| btn.outline())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.scope = scope;
                        cx.notify();
                    }))
            }),
        );

        let header = h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .child(div().font_semibold().child("Available Exit Nodes"))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(pin_hint),
            );

        let filters = v_flex()
            .gap_2()
            .child(scope_buttons)
            .child(Input::new(&self.search).small().cleanable(true))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.country_filter).small().cleanable(true)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.city_filter).small().cleanable(true)),
                    ),
            );

        let list_area = match snapshot {
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new("Waiting for Tailscale status…"))
                .into_any_element(),
            Some(snapshot) => {
                let query = self.search.read(cx).value();
                let country = self.country_filter.read(cx).value();
                let city = self.city_filter.read(cx).value();
                let rows = Rc::new(build_browser_rows(
                    &snapshot.peers,
                    self.scope,
                    &query,
                    &country,
                    &city,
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
                            .map(|row| size(px(0.), row.height()))
                            .collect::<Vec<Size<Pixels>>>(),
                    );
                    let row_ctx = BrowserRowContext {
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

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_2()
            .child(header)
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
                .items_center()
                .justify_between()
                .px_2()
                .bg(cx.theme().secondary)
                .child(div().text_sm().font_semibold().child(title.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                )
                .into_any_element(),
            BrowserRow::LocationHeader { label, count } => h_flex()
                .w_full()
                .h(LOCATION_HEADER_HEIGHT)
                .items_center()
                .justify_between()
                .px_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(label.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                )
                .into_any_element(),
            BrowserRow::Node { peer } => {
                let is_active = row_ctx.active_id.as_ref() == Some(&peer.id);
                let is_pinned = row_ctx.pinned_ids.contains(&peer.id);
                let name = device_name(peer).to_owned();
                let subtitle = node_subtitle(peer);

                let actions = self.tailnet.actions.clone();
                let node_id = peer.id.clone();
                let use_button = Button::new(("browser-use", index))
                    .xsmall()
                    .when(is_active, |btn| btn.primary().label("Active"))
                    .when(!is_active, |btn| btn.outline().label("Use"))
                    .disabled(is_active || !peer.online || !row_ctx.can_switch)
                    .on_click(move |_, _, _| {
                        let _ = actions.try_send(Action::SetExitNode(node_id.clone()));
                    });

                let pin_peer = peer.as_ref().clone();
                let pin_button = Button::new(("browser-pin", index))
                    .xsmall()
                    .when(is_pinned, |btn| btn.primary().label("Pinned"))
                    .when(!is_pinned, |btn| btn.outline().label("Pin"))
                    .disabled(!row_ctx.can_pin)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.toggle_pin_for_peer(&pin_peer, cx);
                    }));

                h_flex()
                    .w_full()
                    .h(NODE_ROW_HEIGHT)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when(!peer.online, |row| row.opacity(0.6))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(div().text_sm().font_semibold().truncate().child(name))
                                    .when(peer.is_sharee_node, |line| {
                                        line.child(Tag::secondary().small().child("Shared"))
                                    })
                                    .when(!peer.online, |line| {
                                        line.child(Tag::secondary().small().child("Offline"))
                                    }),
                            )
                            .when_some(subtitle, |col, text| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .child(pin_button)
                            .child(use_button),
                    )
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
            .p_4()
            .gap_3()
            .child(self.render_quick_actions(state, store, cx))
            .when(state.daemon == Daemon::Unavailable, |view| {
                view.child(Alert::warning(
                    "exit-daemon-unavailable",
                    "Slipway can’t reach tailscaled. Check that the service is running. Slipway will retry automatically.",
                ))
            })
            .when(state.operator_required, |view| {
                view.child(self.render_operator_banner(cx))
            })
            .when_some(store.load_error(), |view, message| {
                view.child(self.render_config_error_banner(message, cx))
            })
            .when_some(store.save_error(), |view, message| {
                view.child(Alert::error(
                    "config-save-error",
                    format!("Could not save config: {message}"),
                ))
            })
            .when_some(state.problem, |view, problem| {
                view.child(Alert::error("exit-tailscale-problem", problem))
            })
            .child(
                // `h_flex` centers its children on the cross axis, so the panes
                // keep their content height and their `flex_1` list areas
                // collapse to zero. Stretch them to fill the row instead.
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .gap_3()
                    .child(self.render_groups_pane(state, store, snapshot, cx))
                    .child(self.render_browser_pane(state, store, snapshot, cx)),
            )
    }
}

fn count_exit_nodes(snapshot: &TailnetSnapshot) -> (usize, usize) {
    let mut own = 0;
    let mut mullvad = 0;
    for peer in &snapshot.peers {
        if !peer.is_exit_node_option {
            continue;
        }
        match peer.exit_node_kind {
            ExitNodeKind::Owned => own += 1,
            ExitNodeKind::Mullvad => mullvad += 1,
        }
    }
    (own, mullvad)
}

/// Builds the flattened row list rendered by `v_virtual_list` for the
/// Available Exit Nodes browser.
///
/// Includes every peer advertising `is_exit_node_option` (including shared
/// exit nodes, which are labeled `"Shared"` in Own Exit Nodes), splits Own
/// vs. Mullvad, groups Mullvad nodes by country and city, and applies the
/// active text, country, and city filters.
fn build_browser_rows(
    peers: &[PeerInfo],
    scope: BrowserScope,
    query: &str,
    country_filter: &str,
    city_filter: &str,
) -> Vec<BrowserRow> {
    let query = query.trim().to_ascii_lowercase();
    let country_filter = country_filter.trim().to_ascii_lowercase();
    let city_filter = city_filter.trim().to_ascii_lowercase();

    let mut own: Vec<&PeerInfo> = Vec::new();
    let mut mullvad: Vec<&PeerInfo> = Vec::new();

    for peer in peers {
        if !peer.is_exit_node_option {
            continue;
        }
        if !matches_browser_filters(peer, &query, &country_filter, &city_filter) {
            continue;
        }
        match peer.exit_node_kind {
            ExitNodeKind::Owned => own.push(peer),
            ExitNodeKind::Mullvad => mullvad.push(peer),
        }
    }

    let mut rows = Vec::new();
    let include_own = matches!(scope, BrowserScope::All | BrowserScope::Own);
    let include_mullvad = matches!(scope, BrowserScope::All | BrowserScope::Mullvad);

    if include_own && !own.is_empty() {
        own.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| device_name(a).cmp(device_name(b)))
                .then_with(|| a.id.cmp(&b.id))
        });
        rows.push(BrowserRow::SectionHeader {
            title: "Own Exit Nodes".into(),
            count: own.len(),
        });
        for peer in own {
            rows.push(BrowserRow::Node {
                peer: Box::new(peer.clone()),
            });
        }
    }

    if include_mullvad && !mullvad.is_empty() {
        rows.push(BrowserRow::SectionHeader {
            title: "Mullvad Exit Nodes".into(),
            count: mullvad.len(),
        });

        let mut grouped: BTreeMap<(String, String), Vec<&PeerInfo>> = BTreeMap::new();
        for peer in mullvad {
            let key = mullvad_location_key(peer);
            grouped.entry(key).or_default().push(peer);
        }

        for ((country_label, city_label), mut bucket) in grouped {
            bucket.sort_by(|a, b| {
                let a_priority = a.location.as_ref().map_or(0, |loc| loc.priority);
                let b_priority = b.location.as_ref().map_or(0, |loc| loc.priority);
                b.online
                    .cmp(&a.online)
                    .then_with(|| b_priority.cmp(&a_priority))
                    .then_with(|| device_name(a).cmp(device_name(b)))
                    .then_with(|| a.id.cmp(&b.id))
            });

            let header_label = if city_label.is_empty() {
                country_label
            } else {
                format!("{country_label} — {city_label}")
            };
            rows.push(BrowserRow::LocationHeader {
                label: header_label,
                count: bucket.len(),
            });
            for peer in bucket {
                rows.push(BrowserRow::Node {
                    peer: Box::new(peer.clone()),
                });
            }
        }
    }

    rows
}

fn matches_browser_filters(
    peer: &PeerInfo,
    query: &str,
    country_filter: &str,
    city_filter: &str,
) -> bool {
    if !country_filter.is_empty() {
        let matches_country = peer.location.as_ref().is_some_and(|loc| {
            loc.country.to_ascii_lowercase().contains(country_filter)
                || loc
                    .country_code
                    .to_ascii_lowercase()
                    .contains(country_filter)
        });
        if !matches_country {
            return false;
        }
    }

    if !city_filter.is_empty() {
        let matches_city = peer.location.as_ref().is_some_and(|loc| {
            loc.city.to_ascii_lowercase().contains(city_filter)
                || loc.city_code.to_ascii_lowercase().contains(city_filter)
        });
        if !matches_city {
            return false;
        }
    }

    if query.is_empty() {
        return true;
    }

    let matches_identity = peer.hostname.to_ascii_lowercase().contains(query)
        || peer.dns_name.to_ascii_lowercase().contains(query)
        || peer
            .tags
            .iter()
            .any(|tag| tag.to_ascii_lowercase().contains(query));
    if matches_identity {
        return true;
    }

    peer.location.as_ref().is_some_and(|loc| {
        loc.country.to_ascii_lowercase().contains(query)
            || loc.country_code.to_ascii_lowercase().contains(query)
            || loc.city.to_ascii_lowercase().contains(query)
            || loc.city_code.to_ascii_lowercase().contains(query)
    })
}

fn mullvad_location_key(peer: &PeerInfo) -> (String, String) {
    let Some(loc) = peer.location.as_ref() else {
        return ("Other".into(), String::new());
    };
    let country_name = loc.country.trim();
    let country_code = loc.country_code.trim();
    let country_label = match (country_name.is_empty(), country_code.is_empty()) {
        (false, false) => format!("{country_name} ({country_code})"),
        (false, true) => country_name.to_owned(),
        (true, false) => country_code.to_owned(),
        (true, true) => "Other".into(),
    };
    let city_name = loc.city.trim();
    let city_code = loc.city_code.trim();
    let city_label = if !city_name.is_empty() {
        city_name.to_owned()
    } else {
        city_code.to_owned()
    };
    (country_label, city_label)
}

fn node_subtitle(peer: &PeerInfo) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(location) = peer.location.as_ref().and_then(format_location) {
        parts.push(location);
    }
    if !peer.tags.is_empty() {
        parts.push(peer.tags.join(", "));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn non_empty_owned(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn parse_tags_input(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    for part in raw.split(|ch: char| ch == ',' || ch.is_whitespace()) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use slipway_core::tailscale::GeoLocation;

    use super::*;

    fn own_exit(id: &str, name: &str, online: bool, sharee: bool) -> PeerInfo {
        PeerInfo {
            id: NodeId::new(id),
            hostname: name.into(),
            dns_name: format!("{name}.example.ts.net"),
            os: "linux".into(),
            tailscale_ips: Vec::new(),
            tags: vec!["tag:exit".into()],
            online,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: sharee,
            exit_node_kind: ExitNodeKind::Owned,
            location: None,
        }
    }

    fn mullvad_exit(
        id: &str,
        name: &str,
        country: &str,
        country_code: &str,
        city: &str,
        priority: i32,
        online: bool,
    ) -> PeerInfo {
        PeerInfo {
            id: NodeId::new(id),
            hostname: name.into(),
            dns_name: format!("{name}.mullvad.ts.net"),
            os: "linux".into(),
            tailscale_ips: Vec::new(),
            tags: vec!["tag:mullvad-exit-node".into()],
            online,
            last_seen: None,
            is_exit_node_option: true,
            is_active_exit_node: false,
            is_subnet_router: false,
            is_sharee_node: false,
            exit_node_kind: ExitNodeKind::Mullvad,
            location: Some(GeoLocation {
                country: country.into(),
                country_code: country_code.into(),
                city: city.into(),
                city_code: String::new(),
                priority,
            }),
        }
    }

    #[test]
    fn browser_splits_own_and_mullvad_and_groups_mullvad_by_location() {
        let mut non_exit = own_exit("nLaptop", "laptop", true, false);
        non_exit.is_exit_node_option = false;

        let peers = vec![
            non_exit,
            own_exit("nHomeOff", "cabin", false, false),
            own_exit("nHomeOn", "homelab", true, false),
            own_exit("nSharee", "friend-exit", true, true),
            mullvad_exit(
                "nZrhLow",
                "ch-zrh-wg-002",
                "Switzerland",
                "CH",
                "Zurich",
                50,
                true,
            ),
            mullvad_exit(
                "nZrhHigh",
                "ch-zrh-wg-001",
                "Switzerland",
                "CH",
                "Zurich",
                100,
                true,
            ),
            mullvad_exit(
                "nChi",
                "us-chi-wg-001",
                "United States",
                "US",
                "Chicago",
                90,
                true,
            ),
        ];

        let rows = build_browser_rows(&peers, BrowserScope::All, "", "", "");

        assert!(matches!(
            &rows[0],
            BrowserRow::SectionHeader { title, count: 3 } if title == "Own Exit Nodes"
        ));
        assert!(matches!(&rows[1], BrowserRow::Node { peer } if peer.id == NodeId::new("nSharee")));
        assert!(matches!(&rows[2], BrowserRow::Node { peer } if peer.id == NodeId::new("nHomeOn")));
        assert!(
            matches!(&rows[3], BrowserRow::Node { peer } if peer.id == NodeId::new("nHomeOff"))
        );

        assert!(matches!(
            &rows[4],
            BrowserRow::SectionHeader { title, count: 3 } if title == "Mullvad Exit Nodes"
        ));
        assert!(matches!(
            &rows[5],
            BrowserRow::LocationHeader { label, count: 2 } if label == "Switzerland (CH) — Zurich"
        ));
        // Higher priority Mullvad server comes first within a city.
        assert!(
            matches!(&rows[6], BrowserRow::Node { peer } if peer.id == NodeId::new("nZrhHigh"))
        );
        assert!(matches!(&rows[7], BrowserRow::Node { peer } if peer.id == NodeId::new("nZrhLow")));
        assert!(matches!(
            &rows[8],
            BrowserRow::LocationHeader { label, count: 1 } if label == "United States (US) — Chicago"
        ));
        assert!(matches!(&rows[9], BrowserRow::Node { peer } if peer.id == NodeId::new("nChi")));
    }

    #[test]
    fn browser_filters_by_scope_country_city_and_search_query() {
        let peers = vec![
            own_exit("nHome", "homelab", true, false),
            mullvad_exit(
                "nZrh",
                "ch-zrh-wg-001",
                "Switzerland",
                "CH",
                "Zurich",
                100,
                true,
            ),
            mullvad_exit(
                "nGva",
                "ch-gva-wg-001",
                "Switzerland",
                "CH",
                "Geneva",
                100,
                true,
            ),
            mullvad_exit(
                "nChi",
                "us-chi-wg-001",
                "United States",
                "US",
                "Chicago",
                100,
                true,
            ),
        ];

        let own_only = build_browser_rows(&peers, BrowserScope::Own, "", "", "");
        assert_eq!(own_only.len(), 2);

        let swiss_zurich = build_browser_rows(&peers, BrowserScope::Mullvad, "", "ch", "zur");
        let node_ids: Vec<&str> = swiss_zurich
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer } => Some(peer.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(node_ids, ["nZrh"]);

        let by_query = build_browser_rows(&peers, BrowserScope::All, "geneva", "", "");
        let query_ids: Vec<&str> = by_query
            .iter()
            .filter_map(|row| match row {
                BrowserRow::Node { peer } => Some(peer.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(query_ids, ["nGva"]);
    }

    #[test]
    fn parse_tags_splits_and_deduplicates_case_insensitively() {
        assert_eq!(
            parse_tags_input("tag:exit, tag:prod  TAG:EXIT , "),
            vec!["tag:exit", "tag:prod"]
        );
    }

    #[test]
    fn group_draft_adds_unique_rules_and_toggles_pins() {
        let mut draft = GroupDraft::new_empty();
        draft.add_rule("ch", "Zurich", "tag:fast");
        draft.add_rule("ch", "Zurich", "tag:fast");
        assert_eq!(draft.rules.len(), 1);

        let pin = PinnedNode::new(NodeId::new("nHome"), "homelab");
        draft.toggle_pin(pin.clone());
        assert_eq!(draft.pinned.len(), 1);
        draft.toggle_pin(pin);
        assert!(draft.pinned.is_empty());
    }

    mod layout {
        use gpui::{Entity, TestAppContext, VisualTestContext, px};
        use slipway_core::tailscale::BackendState;

        use super::super::*;
        use crate::state::{Daemon, TailnetState, tests};

        /// Opens a window whose tailnet state holds one exit node, so the
        /// browser has a row to lay out.
        fn window_with_exit_nodes(
            cx: &mut TestAppContext,
        ) -> (Entity<ExitNodesView>, &mut VisualTestContext) {
            cx.update(gpui_kit::init);
            let mut snapshot = tests::snapshot(BackendState::Running);
            snapshot.peers = vec![tests::owned_exit_node()];
            let tailnet = Tailnet {
                state: cx.new(|_| TailnetState {
                    daemon: Daemon::Ready(snapshot.into()),
                    ..TailnetState::default()
                }),
                actions: async_channel::unbounded().0,
            };
            let dir = tempfile::tempdir().unwrap();
            let config = cx.new(|_| ConfigStore::load_from(dir.path().join("config.toml")));
            cx.add_window_view(|window, cx| ExitNodesView::new(tailnet, config, window, cx))
        }

        #[gpui::test]
        fn the_browser_list_fills_the_pane_below_the_filters(cx: &mut TestAppContext) {
            let (view, cx) = window_with_exit_nodes(cx);

            // The scroll handle records the list's viewport from the last
            // drawn frame, so it shows the height the list really got.
            let list = view.read_with(cx, |view, _| view.browser_scroll.bounds());
            assert!(
                list.size.height > px(0.),
                "the exit-node list collapsed to zero height: {list:?}"
            );

            // Filling the pane also means reaching the bottom of the window:
            // a centered, content-height pane stops short of it.
            let window = cx.update(|window, _| window.bounds());
            let padding = px(24.);
            assert!(
                list.bottom() <= window.bottom() && list.bottom() >= window.bottom() - padding,
                "the exit-node list does not reach the bottom of the window: \
                 list {list:?}, window {window:?}"
            );
        }
    }

    mod config_observers {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui::{TestAppContext, VisualTestContext};

        use super::super::*;
        use super::own_exit;
        use crate::state::TailnetState;

        struct Fixture<'a> {
            view: Entity<ExitNodesView>,
            config: Entity<ConfigStore>,
            notifications: Rc<Cell<usize>>,
            cx: &'a mut VisualTestContext,
            _dir: tempfile::TempDir,
        }

        impl Fixture<'_> {
            /// Applies `change` to the view and returns how many times config
            /// observers fired because of it.
            fn notifications_from(
                &mut self,
                change: impl FnOnce(&mut ExitNodesView, &mut Context<ExitNodesView>),
            ) -> usize {
                let before = self.notifications.get();
                self.view.update(self.cx, change);
                self.cx.run_until_parked();
                self.notifications.get() - before
            }

            fn selected_group(&mut self) -> Option<String> {
                self.view
                    .read_with(self.cx, |view, _| view.selected_group.clone())
            }
        }

        fn group(name: &str, pinned: &[&str]) -> ExitNodeGroup {
            ExitNodeGroup {
                name: name.into(),
                pinned: pinned
                    .iter()
                    .map(|id| PinnedNode::new(NodeId::new(*id), *id))
                    .collect(),
                rules: Vec::new(),
            }
        }

        fn fixture<'a>(cx: &'a mut TestAppContext, groups: &[ExitNodeGroup]) -> Fixture<'a> {
            cx.update(gpui_kit::init);
            let dir = tempfile::tempdir().unwrap();
            let mut store = ConfigStore::load_from(dir.path().join("config.toml"));
            for group in groups {
                store.save_group(None, group.clone()).unwrap();
            }
            let config = cx.new(|_| store);
            let tailnet = Tailnet {
                state: cx.new(|_| TailnetState::default()),
                actions: async_channel::unbounded().0,
            };

            let notifications = Rc::new(Cell::new(0));
            let counter = notifications.clone();
            cx.update(|cx| {
                cx.observe(&config, move |_, _| counter.set(counter.get() + 1))
                    .detach();
            });

            let view_config = config.clone();
            let (view, cx) = cx
                .add_window_view(|window, cx| ExitNodesView::new(tailnet, view_config, window, cx));
            Fixture {
                view,
                config,
                notifications,
                cx,
                _dir: dir,
            }
        }

        #[gpui::test]
        fn pinning_and_unpinning_notify_config_observers(cx: &mut TestAppContext) {
            let mut fixture = fixture(cx, &[group("Home", &[])]);
            let exit = own_exit("exit", "exit", true, false);

            let pin = fixture.notifications_from(|view, cx| view.toggle_pin_for_peer(&exit, cx));
            assert_eq!(pin, 1);
            let unpin = fixture.notifications_from(|view, cx| view.toggle_pin_for_peer(&exit, cx));
            assert_eq!(unpin, 1);
        }

        #[gpui::test]
        fn saving_a_group_notifies_config_observers(cx: &mut TestAppContext) {
            let mut fixture = fixture(cx, &[]);
            fixture.view.update(fixture.cx, |view, _| {
                view.editor = Some(GroupDraft::new_empty());
            });
            fixture.view.update_in(fixture.cx, |view, window, cx| {
                view.reset_editor_inputs("Travel", window, cx);
            });

            let saved = fixture.notifications_from(|view, cx| view.save_editor(cx));
            assert_eq!(saved, 1);
            assert_eq!(fixture.selected_group().as_deref(), Some("Travel"));
        }

        #[gpui::test]
        fn removing_a_missing_pin_notifies_config_observers(cx: &mut TestAppContext) {
            let mut fixture = fixture(cx, &[group("Home", &["gone"])]);

            let removed = fixture
                .notifications_from(|view, cx| view.remove_pin("Home", &NodeId::new("gone"), cx));
            assert_eq!(removed, 1);
        }

        #[gpui::test]
        fn reloading_the_config_notifies_config_observers(cx: &mut TestAppContext) {
            let mut fixture = fixture(cx, &[]);

            let reloaded = fixture.notifications_from(|view, cx| view.reload_config(cx));
            assert_eq!(reloaded, 1);
        }

        #[gpui::test]
        fn deleting_the_selected_group_selects_another(cx: &mut TestAppContext) {
            let mut fixture = fixture(cx, &[group("Home", &[]), group("Travel", &[])]);
            assert_eq!(fixture.selected_group().as_deref(), Some("Home"));

            let deleted = fixture.notifications_from(|view, cx| view.delete_group("Home", cx));
            assert_eq!(deleted, 1);
            assert_eq!(fixture.selected_group().as_deref(), Some("Travel"));
            let remaining = fixture
                .config
                .read_with(fixture.cx, |store, _| store.config().exit_node_groups.len());
            assert_eq!(remaining, 1);
        }
    }
}
