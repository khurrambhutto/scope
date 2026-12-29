//! Keyboard navigation for the main window: Tab order, the active list row and
//! keeping focus inside an open dialog or menu. The windows have no kit `Root`, which
//! would otherwise provide Tab, so the bindings live here.

use gpui_kit::{actions, px, App, Context, FocusHandle, KeyBinding, ListOffset, ListState, Window};

use super::app_view::ScopeApp;
use super::filters::{OpenSelect, ViewMode};

actions!(
    scope,
    [
        FocusNext,
        FocusPrevious,
        NextRow,
        PreviousRow,
        FirstRow,
        LastRow,
        ToggleRow
    ]
);

pub(super) const LIST_CONTEXT: &str = "PackageList";
pub(super) const FILTERS_CONTEXT: &str = "PackageFilters";

/// Bounds the search for a tab stop inside a dialog or menu that has none.
const MAX_TAB_STEPS: usize = 200;

pub(super) fn bindings() -> Vec<KeyBinding> {
    let list = Some(LIST_CONTEXT);
    vec![
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
        KeyBinding::new("down", NextRow, list),
        KeyBinding::new("up", PreviousRow, list),
        KeyBinding::new("home", FirstRow, list),
        KeyBinding::new("end", LastRow, list),
        KeyBinding::new("enter", ToggleRow, list),
        KeyBinding::new("space", ToggleRow, list),
        KeyBinding::new("down", NextRow, Some("PackageFilters > Input")),
    ]
}

#[derive(Clone, Copy)]
pub(super) enum RowMove {
    Next,
    Previous,
    First,
    Last,
}

fn target_row(current: usize, len: usize, step: RowMove) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match step {
        RowMove::Next => (current + 1).min(last),
        RowMove::Previous => current.min(last).saturating_sub(1),
        RowMove::First => 0,
        RowMove::Last => last,
    })
}

pub(super) fn reveal_row(list: &ListState, row: usize) {
    // Unmeasured rows contribute no height to GPUI's pixel-based reveal.
    // Anchor distant jumps by index and let layout fill the viewport above the end.
    if row + 1 == list.item_count() || list.bounds_for_item(row).is_none() {
        list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
    } else {
        list.scroll_to_reveal_item(row);
    }
}

pub(super) struct KeyboardNav {
    pub list: FocusHandle,
    pub modal: FocusHandle,
    pub menu: FocusHandle,
    /// Kept as a key so the active row survives filtering and rescans.
    active_key: Option<String>,
    row_toggled: bool,
    overlay: Option<FocusHandle>,
    /// What had focus before the overlay, and whether it was inside the list.
    before_overlay: Option<(bool, FocusHandle)>,
}

impl KeyboardNav {
    pub fn new(cx: &App) -> Self {
        Self {
            list: cx.focus_handle().tab_stop(true),
            modal: cx.focus_handle(),
            menu: cx.focus_handle(),
            active_key: None,
            row_toggled: false,
            overlay: None,
            before_overlay: None,
        }
    }

    pub fn row_toggled(&mut self, key: &str) {
        self.active_key = Some(key.to_owned());
        self.row_toggled = true;
    }
}

impl ScopeApp {
    /// The active row, or the first one while the previous active row is not listed.
    pub(super) fn active_row(&self) -> Option<usize> {
        self.keyboard
            .active_key
            .as_deref()
            .and_then(|key| self.packages.position(key))
            .or_else(|| (!self.packages.is_empty()).then_some(0))
    }

    /// The row to outline: only while the list itself has keyboard focus.
    pub(super) fn outlined_row(&self, window: &Window) -> Option<usize> {
        (self.keyboard.list.is_focused(window) && window.last_input_was_keyboard())
            .then(|| self.active_row())
            .flatten()
    }

    pub(super) fn move_row(&mut self, step: RowMove, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.active_row() else {
            return;
        };
        // Entering from the search field lands on the active row instead of skipping it.
        let row = if self.keyboard.list.contains_focused(window, cx) {
            target_row(active, self.packages.len(), step).unwrap_or(active)
        } else {
            active
        };
        if let Some(pkg) = self.packages.get(row) {
            self.keyboard.active_key = Some(pkg.key.clone());
        }
        self.keyboard.list.focus(window, cx);
        self.reveal_row(row);
        cx.notify();
    }

    pub(super) fn toggle_active_row(&mut self, window: &Window, cx: &mut Context<Self>) {
        // A focused button inside the list handles Enter and Space itself.
        if !self.keyboard.list.is_focused(window) {
            cx.propagate();
            return;
        }
        let key = self
            .active_row()
            .and_then(|row| self.packages.get(row))
            .map(|pkg| pkg.key.clone());
        if let Some(key) = key {
            self.toggle_select(&key, cx);
        }
    }

    pub(super) fn move_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = |window: &mut Window, cx: &mut App| {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
        };
        step(window, cx);
        if let Some(trap) = self.open_overlay() {
            for _ in 0..MAX_TAB_STEPS {
                if trap.contains_focused(window, cx) {
                    return;
                }
                step(window, cx);
            }
            trap.focus(window, cx);
        } else if self.keyboard.list.is_focused(window) {
            if let Some(row) = self.active_row() {
                self.reveal_row(row);
            }
            cx.notify();
        }
    }

    /// Collapsed rows hide their action, so a row change takes focus off it.
    pub(super) fn sync_row_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.keyboard.list;
        if std::mem::take(&mut self.keyboard.row_toggled)
            && list.contains_focused(window, cx)
            && !list.is_focused(window)
        {
            let list = list.clone();
            window.defer(cx, move |window, cx| list.focus(window, cx));
        }
    }

    /// The open dialog or source menu, which keeps Tab inside it.
    fn open_overlay(&self) -> Option<FocusHandle> {
        if self.dialog.is_some() || self.settings_open || self.clean.confirm.is_some() {
            Some(self.keyboard.modal.clone())
        } else {
            (self.open_select == Some(OpenSelect::Source)).then(|| self.keyboard.menu.clone())
        }
    }

    /// Moves focus into a dialog or menu that just opened and back once it closes.
    pub(super) fn sync_overlay_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let overlay = self.open_overlay();
        if overlay == self.keyboard.overlay {
            return;
        }
        let list = self.keyboard.list.clone();
        if self.keyboard.overlay.is_none() {
            self.keyboard.before_overlay = window
                .focused(cx)
                .map(|focus| (list.contains(&focus, window), focus));
        }
        self.keyboard.overlay = overlay.clone();
        if let Some(overlay) = overlay {
            window.defer(cx, move |window, cx| overlay.focus(window, cx));
        } else if let Some((in_list, target)) = self.keyboard.before_overlay.take() {
            let app = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                // The row that held the focused button may be gone by now.
                if in_list && !list.contains(&target, window) {
                    app.update(cx, |app, cx| app.restore_lost_focus(window, cx))
                        .ok();
                } else {
                    target.focus(window, cx);
                }
            });
        }
    }

    /// Picks a new focus target when the focused control disappears, so keys keep working.
    pub(super) fn restore_lost_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(overlay) = self.open_overlay() {
            overlay.focus(window, cx);
        } else if !matches!(self.view_mode, ViewMode::Disk | ViewMode::Clean)
            && !self.packages.is_empty()
        {
            self.keyboard.list.focus(window, cx);
        } else if !matches!(self.view_mode, ViewMode::Disk | ViewMode::Clean) {
            self.focus_search(window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_reaches_the_last_row_before_list_heights_are_measured() {
        let list = ListState::new(96, gpui_kit::ListAlignment::Top, px(1000.));
        let last = target_row(0, list.item_count(), RowMove::Last).unwrap();
        reveal_row(&list, last);
        assert_eq!(list.logical_scroll_top().item_ix, 95);

        reveal_row(&list, 0);
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        reveal_row(&list, 64);
        assert_eq!(list.logical_scroll_top().item_ix, 64);
    }

    #[test]
    fn row_moves_stay_inside_the_list() {
        assert_eq!(target_row(0, 3, RowMove::Next), Some(1));
        assert_eq!(target_row(2, 3, RowMove::Next), Some(2));
        assert_eq!(target_row(2, 3, RowMove::Previous), Some(1));
        assert_eq!(target_row(0, 3, RowMove::Previous), Some(0));
        assert_eq!(target_row(1, 3, RowMove::First), Some(0));
        assert_eq!(target_row(1, 3, RowMove::Last), Some(2));
    }

    #[test]
    fn an_empty_list_has_no_target_row() {
        for step in [
            RowMove::Next,
            RowMove::Previous,
            RowMove::First,
            RowMove::Last,
        ] {
            assert_eq!(target_row(0, 0, step), None);
        }
    }
}
