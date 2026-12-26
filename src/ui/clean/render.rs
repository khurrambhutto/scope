use gpui_kit::assets::IconName;
use gpui_kit::component::{button::Button, checkbox::Checkbox, Disableable as _};
use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, FontWeight, Pixels, WeakEntity};

use super::view::CleanState;
use crate::domain::clean::{total, CleanItem, CleanPlan, Group, Report, Size};
use crate::theme;
use crate::ui::app_view::{act, ScopeApp};
use crate::ui::dialog::modal_shell;
use crate::ui::footprint_row::compact_path;
use crate::ui::widgets::{
    banner, button, dialog_actions, loading_message, BannerKind, ButtonStyle, DisabledLook as _,
};

const LABEL_WIDTH: f32 = 240.;

pub(in crate::ui) fn page(
    state: &CleanState,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> AnyElement {
    let body = if let Some(message) = &state.error {
        div()
            .p(px(20.))
            .child(banner(message, BannerKind::Error))
            .into_any_element()
    } else if state.items.is_empty() && state.reports.is_empty() {
        if state.scanning {
            loading_message("Looking for files to clean…").into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .text_color(theme::text_faint())
                .child("Nothing to clean.")
                .into_any_element()
        }
    } else {
        list(state, entity, busy).into_any_element()
    };
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(header(state, entity, busy))
        .child(body)
        .into_any_element()
}

fn header(state: &CleanState, entity: &WeakEntity<ScopeApp>, busy: bool) -> impl IntoElement {
    let (selected, partial) = total(state.selected());
    let (found, _) = total(state.items.iter());
    let nothing = state.selected().next().is_none();
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(24.))
        .px(px(30.))
        .py(px(16.))
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .whitespace_nowrap()
                .child(
                    div()
                        .text_size(px(24.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(size_text(selected, partial)),
                )
                .child(div().text_color(theme::text_faint()).child(format!(
                    "of {} selected",
                    size_text(found, state.scanning && found > 0)
                ))),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    Button::new("clean-rescan")
                        .icon(IconName::RefreshCw)
                        .accessibility_label("Rescan for files to clean")
                        .rounded(px(18.))
                        .size(px(34.))
                        .loading(state.scanning)
                        .disabled(busy)
                        .on_click(act(entity, |this, cx| this.restart_clean_scan(cx))),
                )
                .child(
                    button(
                        "clean-selected",
                        "Clean",
                        ButtonStyle::Danger,
                        act(entity, |this, cx| this.preview_clean(cx)),
                    )
                    .disabled_look(nothing || busy || state.scanning),
                ),
        )
}

fn list(state: &CleanState, entity: &WeakEntity<ScopeApp>, busy: bool) -> impl IntoElement {
    div()
        .id("clean-list")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(20.))
        .pb(px(20.))
        .flex()
        .flex_col()
        .children(Group::ALL.into_iter().filter_map(|group| {
            let items: Vec<&CleanItem> = state.group(group).collect();
            (!items.is_empty()).then(|| section(state, group, &items, entity, busy))
        }))
        .when(!state.reports.is_empty(), |this| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .child(heading("Not cleaned".into(), None, None))
                    .children(
                        state
                            .reports
                            .iter()
                            .enumerate()
                            .map(|(index, report)| report_row(index, report, entity)),
                    ),
            )
        })
}

fn section(
    state: &CleanState,
    group: Group,
    items: &[&CleanItem],
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> AnyElement {
    let usable = items.iter().filter(|item| item.blocked.is_none()).count();
    let selected = items.iter().filter(|item| state.is_selected(item)).count();
    let (bytes, _) = total(items.iter().copied());
    let click = entity.clone();
    let all = Checkbox::new(("clean-group", group as usize))
        .checked(usable > 0 && selected == usable)
        .disabled(busy || usable == 0)
        .on_click(move |checked, _window, cx| {
            click
                .update(cx, |app, cx| app.choose_clean_group(group, *checked, cx))
                .ok();
        })
        .into_any_element();
    div()
        .flex()
        .flex_col()
        .flex_none()
        .child(heading(group.label().into(), Some(all), Some(bytes)))
        .children(items.iter().map(|item| item_row(state, item, entity, busy)))
        .into_any_element()
}

fn heading(label: String, control: Option<AnyElement>, bytes: Option<u64>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .pt(px(20.))
        .pb(px(8.))
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .children(control)
        .child(div().flex_1().child(label))
        .children(bytes.map(|bytes| {
            div()
                .text_size(px(13.))
                .text_color(theme::text_dim())
                .child(theme::format_size(bytes))
        }))
}

fn item_row(
    state: &CleanState,
    item: &CleanItem,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> AnyElement {
    let checked = state.is_selected(item);
    let blocked = item.blocked.is_some();
    let click = entity.clone();
    let id = item.id.clone();
    let checkbox = Checkbox::new(gpui_kit::SharedString::from(format!("clean:{}", item.id)))
        .checked(checked)
        .disabled(busy || blocked)
        .on_click(move |checked, _window, cx| {
            click
                .update(cx, |app, cx| app.choose_clean_item(&id, *checked, cx))
                .ok();
        })
        .into_any_element();
    let note = item.blocked.clone().or_else(|| item.cost.clone());
    row(
        Some(checkbox),
        &item.label,
        item.location().map(|path| path.display().to_string()),
        note,
        item_size(item),
        blocked,
    )
    .into_any_element()
}

fn report_row(index: usize, report: &Report, entity: &WeakEntity<ScopeApp>) -> AnyElement {
    let line = row(
        None,
        &report.label,
        report.path.as_ref().map(|path| path.display().to_string()),
        None,
        theme::format_size(report.bytes),
        false,
    );
    let Some(path) = report.path.clone() else {
        return line.into_any_element();
    };
    line.id(("clean-report", index))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover_surface()))
        .on_click(act(entity, move |this, _| {
            this.open_clean_folder(path.clone())
        }))
        .into_any_element()
}

fn row(
    control: Option<AnyElement>,
    label: &str,
    location: Option<String>,
    note: Option<String>,
    size: String,
    muted: bool,
) -> gpui_kit::Div {
    // Rows without a checkbox keep the same path column.
    let label_width = if control.is_some() {
        LABEL_WIDTH
    } else {
        LABEL_WIDTH + 26.
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(10.))
        .text_size(px(13.))
        .line_height(px(18.))
        .text_color(if muted {
            theme::text_faint()
        } else {
            theme::text()
        })
        .children(control)
        .child(
            div()
                .flex_none()
                .w(px(label_width))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(theme::text_faint())
                .truncate()
                .children(location.map(|path| compact_path(&path))),
        )
        .children(note.map(|note| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(theme::text_dim())
                .child(note)
        }))
        .child(
            div()
                .flex_none()
                .w(px(theme::DETAIL_SIZE_WIDTH))
                .text_right()
                .whitespace_nowrap()
                .child(size),
        )
}

fn item_size(item: &CleanItem) -> String {
    match item.size {
        Size::Bytes(bytes) => theme::format_size(bytes),
        Size::UpTo(bytes) => format!("Up to {}", theme::format_size(bytes)),
        Size::Unknown => "Unknown".into(),
    }
}

fn size_text(bytes: u64, partial: bool) -> String {
    match (bytes, partial) {
        (0, true) => "Unknown".into(),
        (0, false) => "0 B".into(),
        (bytes, true) => format!("{}+", theme::format_size(bytes)),
        (bytes, false) => theme::format_size(bytes),
    }
}

pub(in crate::ui) fn confirmation(
    plan: &CleanPlan,
    entity: &WeakEntity<ScopeApp>,
    corner_radius: Pixels,
) -> AnyElement {
    let (bytes, partial) = plan.size();
    let close = |label| {
        button(
            "clean-cancel",
            label,
            ButtonStyle::Neutral,
            act(entity, |this, cx| this.close_dialog(cx)),
        )
        .into_any_element()
    };
    let (heading, actions) = if plan.items.is_empty() {
        (
            "Nothing can be cleaned now".to_string(),
            vec![close("Close")],
        )
    } else {
        let heading = if bytes == 0 {
            "Delete permanently?".to_string()
        } else {
            format!("Permanently delete {}?", size_text(bytes, partial))
        };
        let confirm = button(
            "clean-confirm",
            "Delete",
            ButtonStyle::Danger,
            act(entity, |this, cx| this.confirm_clean(cx)),
        );
        (heading, vec![close("Cancel"), confirm.into_any_element()])
    };
    let body = div()
        .p(px(20.))
        .flex()
        .flex_col()
        .child(
            div()
                .id("clean-review")
                .max_h(px(380.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(plan.items.iter().map(|item| {
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(theme::DETAIL_ROW_GAP))
                        .py(px(6.))
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(item.label.clone()),
                                )
                                .children(item.cost.clone().map(|cost| {
                                    div()
                                        .text_size(px(12.))
                                        .text_color(theme::text_dim())
                                        .child(cost)
                                })),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme::text_dim())
                                .child(item_size(item)),
                        )
                })),
        )
        .children(plan.skipped.iter().map(|reason| {
            div()
                .mt(px(8.))
                .text_size(px(12.))
                .text_color(theme::text_dim())
                .child(format!("Skipped {reason}"))
        }))
        .child(dialog_actions(actions))
        .into_any_element();
    modal_shell(heading, body, entity, corner_radius)
}
