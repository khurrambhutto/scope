use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    Disableable as _,
};
use gpui_kit::prelude::*;
use gpui_kit::{div, img, px, AnyElement, FontWeight, ImageSource, Resource, WeakEntity};

use super::render::size_text;
use super::view::CleanState;
use crate::domain::clean::{total, Group};
use crate::theme;
use crate::ui::app_view::{act, ScopeApp};
use crate::ui::widgets::{banner, button, BannerKind, ButtonStyle};

const STACK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/clean-stack.svg");

pub(super) fn summary(state: &CleanState, entity: &WeakEntity<ScopeApp>, busy: bool) -> AnyElement {
    let scanning = state.scanning;
    let available = state.items.iter().filter(|item| item.blocked.is_none());
    let count = available.clone().count();
    let (bytes, partial) = total(available.clone());
    let categories = Group::ALL
        .into_iter()
        .filter(|group| available.clone().any(|item| item.group == *group))
        .count();
    let review = !state.items.is_empty() || !state.reports.is_empty();
    let title = if state.error.is_some() {
        "Scan failed".into()
    } else if scanning && bytes == 0 {
        "Scanning…".into()
    } else if count == 0 {
        "Nothing to clean".into()
    } else if bytes == 0 && partial {
        format!("{} found", items(count))
    } else {
        format!("{} found", size_text(bytes, partial))
    };

    let details = if count == 0 {
        String::new()
    } else {
        let category = if categories == 1 {
            "category"
        } else {
            "categories"
        };
        format!("{} in {categories} {category}", items(count))
    };

    div()
        .id("clean-overview")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .child(
            div()
                .min_h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .px(px(24.))
                .py(px(20.))
                .child(
                    img(ImageSource::Resource(Resource::Embedded(STACK.into())))
                        .w(px(360.))
                        .h(px(224.))
                        .flex_none(),
                )
                .child(
                    div()
                        .mt(px(22.))
                        .text_size(px(36.))
                        .line_height(px(44.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .when_some(state.error.as_ref(), |el, message| {
                    el.child(banner(message, BannerKind::Error))
                })
                .when(state.error.is_none(), |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .mt(px(6.))
                            .text_size(px(14.))
                            .text_color(theme::text_faint())
                            .when(!details.is_empty(), |row| row.child(details))
                            .when(review && !scanning, |row| {
                                row.when(count > 0, |row| row.child("·")).child(
                                    Button::new("clean-rescan")
                                        .label("Scan again")
                                        .ghost()
                                        .disabled(busy)
                                        .on_click(act(entity, |this, cx| {
                                            this.restart_clean_scan(cx)
                                        })),
                                )
                            }),
                    )
                })
                .child(
                    div().mt(px(22.)).child(
                        if scanning {
                            Button::new("clean-scanning")
                                .loading(true)
                                .disabled(true)
                                .label("Review results")
                        } else if review && state.error.is_none() {
                            button(
                                "clean-review",
                                "Review results",
                                ButtonStyle::Update,
                                act(entity, |this, cx| {
                                    this.clean.reviewing = true;
                                    cx.notify();
                                }),
                            )
                        } else {
                            button(
                                "clean-retry",
                                "Scan again",
                                ButtonStyle::Update,
                                act(entity, |this, cx| this.restart_clean_scan(cx)),
                            )
                            .icon(IconName::RefreshCw)
                            .disabled(busy)
                        }
                        .w(px(182.))
                        .h(px(42.))
                        .rounded(px(21.))
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD),
                    ),
                ),
        )
        .into_any_element()
}

fn items(count: usize) -> String {
    format!("{count} {}", if count == 1 { "item" } else { "items" })
}
