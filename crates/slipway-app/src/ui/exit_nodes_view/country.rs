//! Suggestions for the editable country field in a group rule.
use super::{ExitNodesView, LocationChoice, model};
use gpui_kit::component::{
    IndexPath,
    list::{ListDelegate, ListEvent, ListItem, ListState},
    select::SelectItem as _,
};
use gpui_kit::{
    App, Context, MouseButton, ParentElement as _, Styled as _, Task, WeakEntity, Window,
};

pub(super) struct CountrySuggestions {
    view: WeakEntity<ExitNodesView>,
    matches: Vec<LocationChoice>,
    selected: Option<IndexPath>,
    accepted: Option<LocationChoice>,
}

impl CountrySuggestions {
    pub(super) fn new(view: WeakEntity<ExitNodesView>) -> Self {
        Self {
            view,
            matches: Vec::new(),
            selected: None,
            accepted: None,
        }
    }

    fn accept(&mut self, ix: IndexPath, window: &mut Window, cx: &mut App) {
        let Some(country) = self.matches.get(ix.row) else {
            return;
        };
        if let Some(view) = self.view.upgrade() {
            let input = view.read(cx).rule_country.clone();
            self.accepted = Some(country.clone());
            input.update(cx, |state, cx| {
                state.replace_all(country.title(), window, cx)
            });
        }
    }

    pub(super) fn rule_code<'a>(
        &'a self,
        input: &'a str,
        countries: &'a [LocationChoice],
    ) -> Option<&'a str> {
        // Keep the selection usable if the next snapshot loses that country.
        model::rule_country_code(input, self.accepted.iter().chain(countries))
    }
}

impl ListDelegate for CountrySuggestions {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.matches = self
            .view
            .read_with(cx, |view, _| {
                model::matching_countries(&view.locations[0], query)
            })
            .unwrap_or_default();
        Task::ready(())
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.matches.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let title = self.matches.get(ix.row)?.title();
        Some(
            ListItem::new(ix.row)
                .accessibility_label(title.clone())
                .text_sm()
                .child(title)
                // Commit before a blur or redraw can dismiss the popup on release.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |list, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        list.delegate_mut().accept(ix, window, cx);
                        cx.emit(ListEvent::Confirm(ix));
                    }),
                ),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        if let Some(ix) = self.selected {
            self.accept(ix, window, cx);
        }
    }
}
