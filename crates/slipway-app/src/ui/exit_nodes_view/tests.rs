use slipway_core::tailscale::{ExitNodeKind, GeoLocation, NodeId, PeerInfo};

pub(super) fn own_exit(id: &str, name: &str, online: bool, sharee: bool) -> PeerInfo {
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

pub(super) fn mullvad_exit(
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

mod layout {
    use gpui::{Entity, TestAppContext, VisualTestContext, px};
    use gpui_kit::base::ScrollbarHandle as _;
    use slipway_core::tailscale::BackendState;

    use super::super::*;
    use crate::state::{Daemon, TailnetState, tests};

    /// Opens a window whose tailnet state holds one exit node, so the
    /// browser has a row to lay out.
    fn window_with_exit_nodes(
        cx: &mut TestAppContext,
    ) -> (
        Entity<ExitNodesView>,
        &mut VisualTestContext,
        tempfile::TempDir,
    ) {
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
        let (view, cx) =
            cx.add_window_view(|window, cx| ExitNodesView::new(tailnet, config, window, cx));
        (view, cx, dir)
    }

    #[gpui::test]
    fn clicking_a_country_suggestion_fills_the_rule(cx: &mut TestAppContext) {
        use crate::ui::{Shell, ShellTab, WINDOW_SIZE};
        use gpui::{Modifiers, MouseButton};
        cx.update(style::init);
        let dir = tempfile::tempdir().unwrap();
        let config = cx.new(|_| ConfigStore::load_from(dir.path().join("config.toml")));
        let mut snapshot = tests::snapshot(BackendState::Running);
        snapshot.peers = vec![
            super::mullvad_exit("cl", "cl-scl", "Chile", "CL", "Santiago", 0, true),
            super::mullvad_exit("ch", "ch-zrh", "Switzerland", "CH", "Zurich", 0, true),
        ];
        let tailnet = Tailnet {
            state: cx.new(|_| TailnetState {
                daemon: Daemon::Ready(snapshot.into()),
                ..TailnetState::default()
            }),
            actions: async_channel::unbounded().0,
        };
        let mut view = None;
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let shell = cx.new(|cx| {
                let mut shell = Shell::new(tailnet, config, window, cx);
                shell.tab = ShellTab::ExitNodes;
                view = Some(shell.exit_nodes.clone());
                shell
            });
            gpui_kit::base::Root::new(shell, window, cx)
        });
        let view = view.unwrap();
        cx.simulate_resize(WINDOW_SIZE);
        view.update_in(cx, |view, window, cx| view.start_new_group(window, cx));
        cx.run_until_parked();
        let input = view.read_with(cx, |view, _| view.rule_country.clone());
        let field = input.read_with(cx, |input, _| input.input_bounds());
        cx.simulate_click(field.center(), Modifiers::default());
        cx.simulate_input("c");
        cx.run_until_parked();
        let popup = view.read_with(cx, |view, cx| {
            view.country_suggestions.read(cx).scroll_handle().bounds()
        });
        assert!(popup.size.height > px(0.));
        let target = gpui::point(popup.center().x, popup.top() + popup.size.height * 0.75);
        cx.simulate_mouse_move(target, None, Modifiers::default());
        cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
        assert_eq!(
            input.read_with(cx, |input, _| input.value()).as_ref(),
            "Switzerland (CH)"
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());

        // A snapshot refresh between selection and Add rule can remove the suggestion.
        view.update(cx, |view, cx| {
            view.tailnet.state.update(cx, |state, cx| {
                state.daemon = Daemon::Ready(tests::snapshot(BackendState::Running).into());
                cx.notify();
            });
        });
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            assert_eq!(
                view.rule_country.read(cx).value().as_ref(),
                "Switzerland (CH)"
            );
            assert!(view.locations[0].is_empty());
            view.add_rule(window, cx);
            assert_eq!(
                view.editor.as_ref().unwrap().rules[0]
                    .country_code
                    .as_deref(),
                Some("CH")
            );
        });
    }

    #[gpui::test]
    fn country_autocomplete_confirms_with_enter_and_clears_between_rules(cx: &mut TestAppContext) {
        let (view, cx, _dir) = window_with_exit_nodes(cx);
        let mut snapshot = tests::snapshot(BackendState::Running);
        snapshot.peers = vec![
            super::mullvad_exit("cl", "cl-scl", "Chile", "CL", "Santiago", 0, true),
            super::mullvad_exit("ch", "ch-zrh", "Switzerland", "CH", "Zurich", 0, true),
        ];
        view.update_in(cx, |view, window, cx| {
            view.tailnet.state.update(cx, |state, cx| {
                state.daemon = Daemon::Ready(snapshot.into());
                cx.notify();
            });
            view.start_new_group(window, cx);
            view.rule_country
                .update(cx, |input, cx| input.focus(window, cx));
        });
        cx.run_until_parked();
        cx.simulate_input("sWi");
        view.update_in(cx, |view, window, cx| {
            view.add_rule(window, cx);
            let draft = view.editor.as_ref().unwrap();
            assert!(draft.invalid_country);
            assert!(draft.rules.is_empty());
            assert_eq!(view.rule_country.read(cx).value().as_ref(), "sWi");
        });

        for (query, label, code) in [
            ("tz", "Switzerland (CH)", "CH"),
            ("ch", "Switzerland (CH)", "CH"),
            ("chi", "Chile (CL)", "CL"),
        ] {
            cx.simulate_input(query);
            cx.run_until_parked();
            cx.simulate_keystrokes("down");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            view.update_in(cx, |view, window, cx| {
                assert!(!view.editor.as_ref().unwrap().invalid_country);
                assert_eq!(view.rule_country.read(cx).value().as_ref(), label);
                view.add_rule(window, cx);
                let rule = view.editor.as_ref().unwrap().rules.last().unwrap();
                assert_eq!(rule.country_code.as_deref(), Some(code));
                assert!(view.rule_country.read(cx).value().is_empty());
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn large_list_keeps_its_viewport_and_updates_scroll_extent_when_compacted(
        cx: &mut TestAppContext,
    ) {
        let (view, cx, _dir) = window_with_exit_nodes(cx);
        let mut snapshot = tests::snapshot(BackendState::Running);
        snapshot.peers = (0..520)
            .map(|i| {
                let name = format!("ch-zrh-{i:03}");
                super::mullvad_exit(&name, &name, "Switzerland", "CH", "Zurich", 0, true)
            })
            .collect();
        view.update(cx, |view, cx| {
            view.tailnet.state.update(cx, |state, cx| {
                state.daemon = Daemon::Ready(snapshot.into());
                cx.notify();
            });
        });
        cx.run_until_parked();
        let scroll = view.read_with(cx, |view, _| view.browser_scroll.clone());
        assert!(scroll.bounds().size.height > px(0.));
        let comfortable = scroll.content_size().height;
        assert!(comfortable >= px(520. * 52.));
        view.update_in(cx, |view, window, cx| {
            view.edit_config(cx, |store| store.edit_settings(|s| s.compact_lists = true))
                .unwrap();
            view.start_new_group(window, cx);
        });
        cx.run_until_parked();
        assert!(scroll.bounds().size.height > px(0.));
        assert_eq!(comfortable - scroll.content_size().height, px(520. * 18.));
    }

    #[gpui::test]
    fn the_browser_list_fills_the_pane_below_the_filters(cx: &mut TestAppContext) {
        let (view, cx, _dir) = window_with_exit_nodes(cx);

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
        let (view, cx) =
            cx.add_window_view(|window, cx| ExitNodesView::new(tailnet, view_config, window, cx));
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
        let home = group("Home", &["gone", "keep"]);
        let mut fixture = fixture(cx, std::slice::from_ref(&home));
        fixture.view.update_in(fixture.cx, |view, window, cx| {
            view.start_edit_group(&home, window, cx);
        });

        let edited = fixture.notifications_from(|view, cx| {
            view.remove_draft_pin(&NodeId::new("gone"), cx);
        });
        assert_eq!(edited, 0);
        let saved = fixture.notifications_from(|view, cx| view.save_editor(cx));
        assert_eq!(saved, 1);
        fixture.config.read_with(fixture.cx, |store, _| {
            assert_eq!(store.config().exit_node_groups[0].pinned, &home.pinned[1..]);
        });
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
