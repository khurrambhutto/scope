use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    Disableable as _,
};
use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, FontWeight, Pixels, WeakEntity};

use super::review::list;
use super::view::CleanState;
use crate::domain::clean::{total, CleanItem, CleanPlan, Size};
use crate::theme;
use crate::ui::app_view::{act, ScopeApp};
use crate::ui::dialog::modal_shell;

use crate::ui::widgets::{button, dialog_actions, ButtonStyle, DisabledLook as _};

pub(in crate::ui) fn page(
    state: &CleanState,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> AnyElement {
    if !state.reviewing || state.error.is_some() {
        return super::overview::summary(state, entity, busy);
    }
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(list(state, entity, busy))
        .when(state.show_warnings && !state.warnings.is_empty(), |page| {
            page.child(
                div()
                    .id("clean-warning-list")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .px(px(30.))
                    .children(state.warnings.iter().enumerate().map(|(index, message)| {
                        div()
                            .flex()
                            .items_center()
                            .py(px(4.))
                            .gap(px(8.))
                            .text_size(px(13.))
                            .child(div().flex_1().child(message.clone()))
                            .child(
                                Button::new(("clean-dismiss-warning", index))
                                    .label("Dismiss")
                                    .on_click(act(entity, move |this, cx| {
                                        if index < this.clean.warnings.len() {
                                            this.clean.warnings.remove(index);
                                        }
                                        cx.notify();
                                    })),
                            )
                    })),
            )
        })
        .child(footer(state, entity, busy))
        .into_any_element()
}

fn footer(state: &CleanState, entity: &WeakEntity<ScopeApp>, busy: bool) -> impl IntoElement {
    let (bytes, partial) = total(state.selected());
    let count = state.selected().count();
    let trash = state.selected().any(|item| item.trash_count().is_some());
    let label = if bytes == 0 {
        "Clean…".to_owned()
    } else {
        format!("Clean {}…", size_text(bytes, partial))
    };
    let noun = if count == 1 { "item" } else { "items" };
    div()
        .flex_none()
        .border_t_1()
        .border_color(theme::border())
        .px(px(20.))
        .py(px(12.))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            Button::new("clean-back")
                .ghost()
                .icon(IconName::ArrowLeft)
                .label("Overview")
                .on_click(act(entity, |this, cx| {
                    this.clean.reviewing = false;
                    cx.notify();
                })),
        )
        .child(div().h(px(20.)).w(px(1.)).bg(theme::border()))
        .child(
            Button::new("clean-rescan")
                .ghost()
                .icon(IconName::RefreshCw)
                .accessibility_label("Scan again")
                .disabled(busy)
                .size(px(34.))
                .on_click(act(entity, |this, cx| this.restart_clean_scan(cx))),
        )
        .when(!state.warnings.is_empty(), |row| {
            row.child(
                Button::new("clean-warnings")
                    .ghost()
                    .icon(IconName::TriangleAlert)
                    .accessibility_label("Scan warnings")
                    .label(state.warnings.len().to_string())
                    .on_click(act(entity, |this, cx| {
                        this.clean.show_warnings = !this.clean.show_warnings;
                        cx.notify();
                    })),
            )
        })
        .child(div().flex_1())
        .child(
            div()
                .text_right()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(format!("{count} {noun} selected"))
                .when(trash, |row| {
                    row.child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme::accent_text())
                            .child("Includes Trash"),
                    )
                }),
        )
        .child(
            button(
                "clean-selected",
                "Clean",
                ButtonStyle::Update,
                act(entity, |this, cx| this.preview_clean(cx)),
            )
            .label(label)
            .h(px(38.))
            .px(px(20.))
            .disabled_look(count == 0 || busy || state.scanning),
        )
}

pub(super) fn item_size(item: &CleanItem) -> String {
    match item.size {
        Size::Bytes(bytes) => theme::format_size(bytes),
        Size::UpTo(bytes) => format!("Up to {}", theme::format_size(bytes)),
        Size::Unknown => "Unknown".into(),
    }
}

pub(super) fn size_text(bytes: u64, partial: bool) -> String {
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
            "Delete permanently",
            ButtonStyle::Danger,
            act(entity, |this, cx| this.confirm_clean(cx)),
        );
        (heading, vec![close("Cancel"), confirm.into_any_element()])
    };
    let trash = plan.items.iter().find_map(CleanItem::trash_count);
    let body = div()
        .p(px(20.))
        .flex()
        .flex_col()
        .when_some(trash, |body, count| {
            let noun = if count == 1 { "item" } else { "items" };
            body.child(div().mb(px(12.)).p(px(12.)).rounded(px(10.))
                .bg(theme::selected_surface()).text_color(theme::accent_text())
                .text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                .child(format!("{count} {noun} in Trash will be permanently deleted. This cannot be undone.")))
        })
        .child(
            div()
                .id("clean-review")
                .max_h(px(300.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(CleanState::categories(plan.items.iter()).into_iter().map(|category| {
                    div().flex_none().pb(px(12.))
                        .child(div().flex().justify_between().py(px(8.)).font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(14.)).child(category.group.label()).child(size_text(category.bytes, category.partial)))
                        .children(plan.items.iter().filter(|item|item.group==category.group).map(confirmation_row))
                })))
        .children(plan.skipped.iter().map(|reason| {
            div()
                .mt(px(8.))
                .text_size(px(12.))
                .text_color(theme::text_dim())
                .child(format!("Skipped {reason}"))
        }))
        .when(plan.items.iter().any(CleanItem::requires_auth), |body|body.child(div().pt(px(10.)).text_size(px(13.)).text_color(theme::text_dim()).child("Administrator approval required")))
        .child(dialog_actions(actions))
        .into_any_element();
    modal_shell(heading, body, entity, corner_radius)
}

fn confirmation_row(item: &CleanItem) -> impl IntoElement {
    div()
        .flex()
        .gap(px(12.))
        .border_t_1()
        .border_color(theme::border())
        .py(px(7.))
        .text_size(px(13.))
        .line_height(px(18.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(item.label.clone())
                .children(
                    item.cost
                        .clone()
                        .filter(|_| item.trash_count().is_none())
                        .map(|cost| div().text_color(theme::text_dim()).child(cost)),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_color(theme::text_dim())
                .child(item_size(item)),
        )
}
