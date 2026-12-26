use super::model::tests::own_exit;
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
    fn large_list_keeps_its_viewport_and_updates_scroll_extent_when_compacted(
        cx: &mut TestAppContext,
    ) {
        let (view, cx, _dir) = window_with_exit_nodes(cx);
        let mut snapshot = tests::snapshot(BackendState::Running);
        snapshot.peers = (0..520)
            .map(|i| {
                let name = format!("ch-zrh-{i:03}");
                super::super::model::tests::mullvad_exit(
                    &name,
                    &name,
                    "Switzerland",
                    "CH",
                    "Zurich",
                    0,
                    true,
                )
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
