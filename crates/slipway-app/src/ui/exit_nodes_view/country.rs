//! Suggestions for the editable country field in a group rule.
use super::{ExitNodesView, LocationChoice, model};
use gpui_kit::component::{
    IndexPath,
    list::{ListDelegate, ListItem, ListState},
    select::SelectItem as _,
};
use gpui_kit::{App, Context, ParentElement as _, Styled as _, Task, WeakEntity, Window};

pub(super) struct CountrySuggestions {
    view: WeakEntity<ExitNodesView>,
    matches: Vec<LocationChoice>,
    selected: Option<IndexPath>,
}

impl CountrySuggestions {
    pub(super) fn new(view: WeakEntity<ExitNodesView>) -> Self {
        Self {
            view,
            matches: Vec::new(),
            selected: None,
        }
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
        _: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let title = self.matches.get(ix.row)?.title();
        Some(
            ListItem::new(ix.row)
                .accessibility_label(title.clone())
                .text_sm()
                .child(title),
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
        let Some(country) = self.selected.and_then(|ix| self.matches.get(ix.row)) else {
            return;
        };
        if let Some(view) = self.view.upgrade() {
            let input = view.read(cx).rule_country.clone();
            input.update(cx, |state, cx| {
                state.replace_all(country.code.clone(), window, cx)
            });
        }
    }
}
