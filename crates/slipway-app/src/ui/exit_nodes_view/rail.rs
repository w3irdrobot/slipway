//! Saved groups and the wider, in-place group editor.
use super::*;
use gpui_kit::component::scroll::ScrollableElement as _;

impl ExitNodesView {
    pub(super) fn render_groups_pane(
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
            .child(if self.editor.is_some() {
                style::caption("Editing group", cx).text_color(cx.theme().primary)
            } else {
                style::caption("Groups", cx)
            })
            .child(style::info("groups-help", GROUPS_HELP, cx))
            .child(div().flex_1())
            .when(self.editor.is_none(), |header| {
                header.child(
                    Button::new("new-group")
                        .ghost()
                        .small()
                        .label("+ New")
                        .disabled(!can_save)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.start_new_group(window, cx);
                        })),
                )
            });

        let rail = if self.editor.is_some() {
            style::card(cx).p(px(16.)).border_2()
        } else {
            v_flex()
        }
        .flex_none()
        .min_h_0()
        .gap_2()
        .child(header);
        let scroll = v_flex().id("groups-pane-scroll").flex_1().min_h_0().gap_2();
        if let Some(draft) = &self.editor {
            rail.w(px(290.))
                .border_color(cx.theme().primary)
                .child(
                    scroll
                        .child(self.render_group_editor(draft, snapshot, cx))
                        .overflow_y_scrollbar(),
                )
                .child(self.editor_footer(draft, snapshot, cx))
        } else {
            rail.w(px(220.)).child(
                scroll
                    .child(self.render_groups_browser(state, store, snapshot, cx))
                    .overflow_y_scrollbar(),
            )
        }
        .child(self.browser_footer(state, store, cx))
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
                    .child("No groups yet."),
            );
        }

        let mut container = v_flex().gap_2();
        for (index, group) in groups.iter().enumerate() {
            let is_selected = self
                .selected_group
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&group.name));
            let resolved = snapshot.map(|snap| group.resolve(snap));
            let summary = std::iter::once(format!("{} pinned", group.pinned.len()))
                .chain(group.rules.iter().map(|r| r.summary()))
                .collect::<Vec<_>>()
                .join(" · ");
            let select_name = group.name.clone();
            let edit = group.clone();
            let delete = group.name.clone();
            let rotating = store.config().rotation.enabled
                && store
                    .config()
                    .rotation
                    .group
                    .as_ref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&group.name));
            let select = Button::new(("select-group", index))
                .ghost()
                .accessibility_label(group.name.clone())
                .tooltip(group.name.clone())
                .flex_1()
                .min_w_0()
                .h(px(26.))
                .px_0()
                .justify_start()
                .child(
                    div()
                        .truncate()
                        .font_semibold()
                        .when(is_selected, |d| d.text_color(cx.theme().primary))
                        .child(group.name.clone()),
                )
                .when(rotating, |b| b.child(style::accent_tag("Rotating", cx)))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.selected_group = Some(select_name.clone());
                    cx.notify();
                }));
            let buttons = h_flex()
                .gap_1()
                .child(select)
                .child(
                    Button::new(("edit-group", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Pencil)
                        .tooltip("Edit group")
                        .disabled(!store.can_save())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.start_edit_group(&edit, window, cx)
                        })),
                )
                .child(
                    Button::new(("delete-group", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Trash)
                        .tooltip("Delete group")
                        .text_color(cx.theme().danger)
                        .disabled(!store.can_save())
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.delete_group(&delete, cx)),
                        ),
                );
            container = container.child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(px(10.))
                    .when(is_selected, |row| row.bg(cx.theme().list_active))
                    .when(!is_selected, |row| {
                        row.hover(|r| r.bg(cx.theme().list_hover))
                    })
                    .child(buttons)
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child(summary),
                    )
                    .when_some(resolved, |row, res| {
                        let missing = res.missing_pinned.len();
                        row.child(
                            h_flex()
                                .gap_1()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(style::dot(true, cx))
                                .child(format!("{} online", res.online.len()))
                                .child(style::dot(false, cx))
                                .child(format!("{} offline", res.offline.len()))
                                .when(missing > 0, |r| {
                                    r.child(style::dot(false, cx).bg(cx.theme().warning))
                                        .child(format!("{missing} missing"))
                                }),
                        )
                    }),
            );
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
        let header = style::caption("Members", cx);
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

        let peers: Vec<_> = resolved
            .online
            .into_iter()
            .chain(resolved.offline)
            .collect();
        if !peers.is_empty() {
            let height = style::row_height(store.config().compact_lists);
            let sizes = Rc::new(vec![size(px(0.), height); peers.len()]);
            let viewport = height * (peers.len().min(4) as f32);
            let active = state.active_exit_node_id().cloned();
            let can_switch = state.allows_exit_node_switch();
            let actions = self.tailnet.actions.clone();
            let list = v_virtual_list(
                cx.entity(),
                "group-members",
                sizes,
                move |_, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| {
                            let peer = peers.get(index)?;
                            let current = active.as_ref() == Some(&peer.id);
                            let id = peer.id.clone();
                            let actions = actions.clone();
                            Some(
                                h_flex()
                                    .w_full()
                                    .h(height)
                                    .gap_1()
                                    .child(style::dot(peer.online, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .child(device_name(peer).to_owned()),
                                    )
                                    .child(
                                        Button::new(("group-use", index))
                                            .xsmall()
                                            .outline()
                                            .label(if current {
                                                "Active"
                                            } else if peer.online {
                                                "Use"
                                            } else {
                                                "Offline"
                                            })
                                            .disabled(!can_switch || current || !peer.online)
                                            .on_click(move |_, _, _| {
                                                let _ = actions
                                                    .try_send(Action::SetExitNode(id.clone()));
                                            }),
                                    )
                                    .into_any_element(),
                            )
                        })
                        .collect::<Vec<_>>()
                },
            )
            .track_scroll(&self.member_scroll);
            detail = detail.child(
                div()
                    .relative()
                    .h(viewport)
                    .flex_none()
                    .child(list)
                    .child(Scrollbar::vertical(&self.member_scroll).viewport_from_layout()),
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

    fn editor_footer(
        &self,
        draft: &GroupDraft,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
        let preview = snapshot.map(|snap| {
            let resolved = draft.to_group("").resolve(snap);
            format!(
                "{} online · {} offline",
                resolved.online.len(),
                resolved.offline.len()
            )
        });
        h_flex()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_2()
            .child(
                div()
                    .flex_1()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .children(preview),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-group")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.editor = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save-group")
                            .primary()
                            .small()
                            .label("Save")
                            .disabled(!self.config.read(cx).can_save())
                            .on_click(cx.listener(|view, _, _, cx| view.save_editor(cx))),
                    ),
            )
    }

    fn render_group_editor(
        &self,
        draft: &GroupDraft,
        snapshot: Option<&TailnetSnapshot>,
        cx: &Context<Self>,
    ) -> Div {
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

        let help =
            "Pinned nodes are always members. Use the pins in the browser to add or remove them.";
        let mut pinned_section = v_flex().gap_1().child(
            h_flex()
                .gap_1()
                .child(
                    div()
                        .font_semibold()
                        .child(format!("Pinned nodes · {}", draft.pinned.len())),
                )
                .child(style::info("pinned-info", help, cx)),
        );
        for (index, pin) in draft.pinned.iter().enumerate() {
            let label = if pin.last_known_name.is_empty() {
                pin.node_id.as_str()
            } else {
                pin.last_known_name.as_str()
            };
            let peer = snapshot.and_then(|s| {
                s.peers
                    .iter()
                    .find(|p| p.id == pin.node_id && p.is_exit_node_option)
            });
            let missing = snapshot.is_some() && peer.is_none();
            let remove_id = pin.node_id.clone();
            pinned_section = pinned_section.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        style::dot(peer.is_some_and(|p| p.online), cx)
                            .when(missing, |dot| dot.bg(cx.theme().warning)),
                    )
                    .child(div().flex_1().truncate().child(label.to_owned()))
                    .when(missing, |r| {
                        r.child(Tag::warning().xsmall().child("Missing pin"))
                    })
                    .child(
                        Button::new(("draft-remove-pin", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .tooltip("Remove pin")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(draft) = view.editor.as_mut() {
                                    draft.pinned.retain(|entry| entry.node_id != remove_id);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        let mut rules_section = v_flex().gap_1().child(
            h_flex()
                .gap_1()
                .child(
                    div()
                        .font_semibold()
                        .child(format!("Rules · {}", draft.rules.len())),
                )
                .child(style::info("rules-info", RULES_HELP, cx)),
        );
        for (index, rule) in draft.rules.iter().enumerate() {
            rules_section = rules_section.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(div().flex_1().text_size(px(12.)).child(rule.summary()))
                    .when_some(snapshot, |r, s| {
                        r.child(
                            Tag::secondary().xsmall().child(
                                s.peers
                                    .iter()
                                    .filter(|p| p.is_exit_node_option && rule.matches(p))
                                    .count()
                                    .to_string(),
                            ),
                        )
                    })
                    .child(
                        Button::new(("draft-remove-rule", index))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .tooltip("Remove rule")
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

        v_flex()
            .gap_2()
            .flex_none()
            .child(style::caption("Name", cx))
            .child(style::input(&self.editor_name, cx).small())
            .when_some(draft.error.as_ref(), |col, message| {
                col.child(style::error(cx, "group-editor-error", message.clone()))
            })
            .child(pinned_section)
            .child(rules_section)
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(px(10.))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().w(px(100.)).child(
                                    Select::new(&self.rule_kind)
                                        .small()
                                        .accessibility_label("Rule kind"),
                                ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(style::input(&self.rule_country, cx).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(style::input(&self.rule_city, cx).small()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(style::input(&self.rule_tags, cx).small()),
                            ),
                    )
                    .child(add_rule_button),
            )
    }
}
