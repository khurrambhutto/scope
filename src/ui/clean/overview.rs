use std::f32::consts::{FRAC_PI_2, TAU};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    Disableable as _, Icon,
};
use gpui_kit::prelude::*;
use gpui_kit::{canvas, div, point, px, AnyElement, FontWeight, Hsla, PathBuilder, WeakEntity};

use super::render::size_text;
use super::view::{Category, CleanState, Section};
use crate::domain::clean::{total, Group};
use crate::theme;
use crate::ui::app_view::{act, ScopeApp};
use crate::ui::widgets::{banner, button, BannerKind, ButtonStyle};

impl Category {
    fn color(&self) -> Hsla {
        match self.group {
            Group::System => theme::accent(),
            Group::Apps => theme::accent_text(),
            Group::Browsers => theme::danger(),
            Group::Developer => theme::border_hover(),
            Group::Games => theme::primary(),
        }
    }
}

pub(super) fn summary(state: &CleanState, entity: &WeakEntity<ScopeApp>, busy: bool) -> AnyElement {
    let count = state.items.len();
    let (bytes, partial) = total(state.items.iter());
    let mut categories = CleanState::categories(state.items.iter());
    let review = !state.items.is_empty() || !state.reports.is_empty() || !state.warnings.is_empty();
    let title = if state.error.is_some() {
        "Scan failed"
    } else if state.scanning {
        "Scanning…"
    } else if count == 0 {
        if state.warnings.is_empty() {
            "Nothing to clean"
        } else {
            "Scan incomplete"
        }
    } else {
        "Detected"
    };
    let mut panel = div()
        .flex_1()
        .min_w(px(300.))
        .max_w(px(460.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(25.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        );
    if let Some(message) = &state.error {
        panel = panel.child(banner(message, BannerKind::Error));
        categories.clear();
    } else if count > 0 {
        panel = panel.children(categories.iter().map(|category| {
            let group = category.group;
            let items = state
                .items
                .iter()
                .filter(|item| item.group == group)
                .count();
            let noun = if items == 1 { "item" } else { "items" };
            div()
                .id(("overview-category", group as usize))
                .flex()
                .items_center()
                .gap(px(14.))
                .py(px(8.))
                .px(px(8.))
                .rounded(px(10.))
                .when(!state.scanning, |row| {
                    row.cursor_pointer()
                        .hover(|d| d.bg(theme::hover_surface()))
                        .on_click(act(entity, move |app, cx| {
                            app.clean.section = Section::Group(group);
                            app.clean.detail = None;
                            app.clean.reviewing = true;
                            cx.notify();
                        }))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.))
                        .rounded(px(11.))
                        .bg(theme::detail_surface())
                        .text_color(category.color())
                        .child(Icon::new(category.icon()).size(px(21.))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(group.label()),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(theme::text_faint())
                                .child(format!("{items} {noun}")),
                        ),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(15.))
                        .child(size_text(category.bytes, category.partial)),
                )
                .when(!state.scanning, |row| {
                    row.child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(15.))
                            .text_color(theme::text_faint()),
                    )
                })
        }));
    }
    let rescan = act(entity, |this, cx| this.restart_clean_scan(cx));
    let actions = div()
        .border_t_1()
        .border_color(theme::border())
        .pt(px(18.))
        .flex()
        .items_center()
        .gap(px(14.));
    let actions = if state.scanning {
        actions.child(
            Button::new("clean-scanning")
                .loading(true)
                .disabled(true)
                .label("Scanning"),
        )
    } else if review && state.error.is_none() {
        actions
            .child(
                button(
                    "clean-review",
                    "Review results",
                    ButtonStyle::Update,
                    act(entity, |this, cx| {
                        if this.clean.items.is_empty() {
                            if !this.clean.reports.is_empty() {
                                this.clean.section = Section::Reports;
                            }
                            this.clean.show_warnings = !this.clean.warnings.is_empty();
                        }
                        if this.clean.section == Section::Closed
                            && this
                                .clean
                                .items
                                .iter()
                                .any(|item| item.trash_count().is_some())
                        {
                            this.clean.section = Section::Group(Group::System);
                        }
                        this.clean.reviewing = true;
                        cx.notify();
                    }),
                )
                .h(px(42.))
                .px(px(26.))
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Button::new("clean-rescan")
                    .ghost()
                    .label("Scan again")
                    .disabled(busy)
                    .on_click(rescan),
            )
    } else {
        actions.child(
            button("clean-retry", "Scan again", ButtonStyle::Update, rescan)
                .icon(IconName::RefreshCw)
                .disabled(busy),
        )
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
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(64.))
                .px(px(20.))
                .py(px(24.))
                .when(!categories.is_empty(), |el| {
                    el.child(chart(categories, bytes, partial, count))
                })
                .child(panel.child(actions)),
        )
        .into_any_element()
}

fn chart(categories: Vec<Category>, bytes: u64, partial: bool, count: usize) -> impl IntoElement {
    // Unknown sizes and upper bounds have no measured share of the ring.
    let ring = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let center = bounds.center();
            let mut start = -FRAC_PI_2;
            let mut arc = |sweep: f32, color: Hsla| {
                let gap = if sweep < TAU {
                    0.035_f32.min(sweep * 0.15)
                } else {
                    0.
                };
                let steps = (sweep * 36.).ceil() as usize;
                let mut path = PathBuilder::stroke(px(21.));
                for step in 0..=steps {
                    let angle = start + gap / 2. + (sweep - gap) * step as f32 / steps as f32;
                    let p = point(
                        center.x + px(151. * angle.cos()),
                        center.y + px(151. * angle.sin()),
                    );
                    if step == 0 {
                        path.move_to(p)
                    } else {
                        path.line_to(p)
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
                start += sweep;
            };
            if bytes == 0 {
                arc(TAU, theme::border());
            } else {
                for category in categories.iter().filter(|category| category.bytes > 0) {
                    arc(
                        TAU * (category.bytes as f32 / bytes as f32),
                        category.color(),
                    );
                }
            }
        },
    );
    div()
        .size(px(328.))
        .flex_none()
        .relative()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(ring.absolute().size_full())
        .child(
            div()
                .text_size(px(42.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(size_text(bytes, partial)),
        )
        .child(
            div()
                .text_size(px(14.))
                .text_color(theme::text_faint())
                .child(format!(
                    "{count} {}",
                    if count == 1 { "item" } else { "items" }
                )),
        )
}
