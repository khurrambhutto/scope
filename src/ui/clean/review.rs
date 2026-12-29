use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    Disableable as _, Icon,
};
use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, FontWeight, SharedString, WeakEntity};

use super::render::{item_size, size_text};
use super::view::{Category, CleanState, Section};
use crate::domain::clean::{CleanItem, Group, Report};
use crate::theme;
use crate::ui::app_view::{act, ScopeApp};
use crate::ui::footprint_row::compact_path;

impl Category {
    pub(super) fn icon(&self) -> IconName {
        match self.group {
            Group::System => IconName::HardDrive,
            Group::Developer => IconName::SquareTerminal,
            Group::Apps => IconName::LayoutDashboard,
            Group::Browsers => IconName::Globe,
            Group::Games => IconName::Play,
        }
    }
}

pub(super) fn list(
    state: &CleanState,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> impl IntoElement {
    div()
        .id("clean-list")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .child(
            div()
                .px(px(20.))
                .pb(px(18.))
                .children(
                    CleanState::categories(state.items.iter())
                        .into_iter()
                        .map(|category| section(category, state, entity, busy)),
                )
                .when(!state.reports.is_empty(), |body| {
                    let open = state.section == Section::Reports;
                    body.child(
                        div()
                            .child(disclosure(
                                Section::Reports,
                                IconName::FolderOpen,
                                "Not cleaned",
                                format!("{} entries", state.reports.len()),
                                String::new(),
                                open,
                                entity,
                            ))
                            .when(open, |d| {
                                d.children(
                                    state
                                        .reports
                                        .iter()
                                        .enumerate()
                                        .map(|(i, r)| report_row(i, r, entity)),
                                )
                            }),
                    )
                }),
        )
}

fn section(
    category: Category,
    state: &CleanState,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> impl IntoElement {
    let group = category.group;
    let icon = category.icon();
    let open = state.section == Section::Group(group);
    let eligible = state.group(group).count();
    let picked = state.group(group).filter(|i| state.is_selected(i)).count();
    let entries = state.items.iter().filter(|i| i.group == group);
    let blocked = entries.clone().count() - eligible;
    let mut status = format!("{picked} of {eligible} selected");
    if eligible == 0 {
        status = format!("{blocked} unavailable");
    } else if blocked > 0 {
        status.push_str(&format!("  ·  {blocked} unavailable"));
    }
    let heading = disclosure(
        Section::Group(group),
        icon,
        group.label(),
        status,
        size_text(category.bytes, category.partial),
        open,
        entity,
    );
    div()
        .border_b_1()
        .border_color(theme::border())
        .child(heading)
        .when(open, |d| {
            let bulk = |checked: bool| {
                let (id, label) = if checked {
                    ("clean-select", "Select available")
                } else {
                    ("clean-clear", "Clear selection")
                };
                Button::new((id, group as usize))
                    .ghost()
                    .disabled(busy)
                    .label(label)
                    .on_click(act(entity, move |app, cx| {
                        app.choose_clean_group(group, checked, cx)
                    }))
            };
            d.child(
                div()
                    .pb(px(12.))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(6.))
                            .when(picked > 0, |d| d.child(bulk(false)))
                            .when(picked < eligible, |d| d.child(bulk(true))),
                    )
                    .children(entries.map(|item| item_row(state, item, entity, busy))),
            )
        })
}

fn disclosure(
    section: Section,
    icon: IconName,
    label: &'static str,
    status: String,
    amount: String,
    open: bool,
    entity: &WeakEntity<ScopeApp>,
) -> impl IntoElement {
    let toggle = move |app: &mut ScopeApp, cx: &mut gpui_kit::Context<ScopeApp>| {
        app.clean.section = if open { Section::Closed } else { section };
        app.clean.detail = None;
        cx.notify();
    };
    div()
        .id(SharedString::from(format!("section-{label}")))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(14.))
        .rounded(px(10.))
        .px(px(12.))
        .py(px(15.))
        .hover(|d| d.bg(theme::hover_surface()))
        .child(
            div()
                .size(px(38.))
                .rounded(px(11.))
                .flex()
                .items_center()
                .justify_center()
                .bg(if open {
                    theme::selected_surface()
                } else {
                    theme::detail_surface()
                })
                .text_color(if open {
                    theme::accent_text()
                } else {
                    theme::text_dim()
                })
                .child(Icon::new(icon).size(px(19.))),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(16.))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::text_faint())
                        .child(status),
                ),
        )
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(amount),
        )
        .child(
            Button::new(SharedString::from(format!("expand-{label}")))
                .ghost()
                .accessibility_label(format!(
                    "{} {label}",
                    if open { "Collapse" } else { "Expand" }
                ))
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(28.))
                .on_click(act(entity, toggle)),
        )
        .on_click(act(entity, toggle))
}

fn item_row(
    state: &CleanState,
    item: &CleanItem,
    entity: &WeakEntity<ScopeApp>,
    busy: bool,
) -> AnyElement {
    let checked = state.is_selected(item);
    let blocked = item.blocked.is_some();
    let disabled = busy || blocked;
    let click = entity.clone();
    let id = item.id.clone();
    let checkbox = Checkbox::new(SharedString::from(format!("clean:{}", item.id)))
        .accessibility_label(item.label.clone())
        .checked(checked)
        .disabled(disabled)
        .on_click(move |value, _, cx| {
            click
                .update(cx, |app, cx| app.choose_clean_item(&id, *value, cx))
                .ok();
        });
    let id = item.id.clone();
    let location = item
        .location_label()
        .map(|p| compact_path(&p))
        .filter(|p| p != "~" && p != "/");

    let open = state.detail.as_ref() == Some(&id);
    let key = id.clone();
    let note = item.blocked.clone().or_else(|| item.cost.clone());
    let name = item.label.clone();
    let line = div()
        .id(SharedString::from(format!("clean-row:{id}")))
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(12.))
        .py(px(10.))
        .when(!disabled, |d| {
            d.cursor_pointer().on_click(act(entity, move |app, cx| {
                app.choose_clean_item(&id, !checked, cx)
            }))
        })
        .child(checkbox)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                .children(note.map(|text| {
                    div()
                        .text_size(px(13.))
                        .text_color(if item.trash_count().is_some() && checked {
                            theme::accent_text()
                        } else {
                            theme::text_dim()
                        })
                        .child(text)
                })),
        )
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .child(item_size(item)),
        );
    div()
        .pl(px(24.))
        .pr(px(8.))
        .rounded(px(8.))
        .text_size(px(14.))
        .line_height(px(19.))
        .when(checked, |d| d.bg(theme::detail_surface()))
        .when(blocked, |d| d.text_color(theme::text_faint()))
        .hover(|d| d.bg(theme::detail_hover_surface()))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(line)
                .child(div().w(px(30.)).when(location.is_some(), |d| {
                    d.child(
                        Button::new(SharedString::from(format!("location:{key}")))
                            .ghost()
                            .size(px(28.))
                            .icon(IconName::Info)
                            .accessibility_label(format!("Location of {}", item.label))
                            .on_click(act(entity, move |app, cx| {
                                app.clean.detail = (!open).then(|| key.clone());
                                cx.notify();
                            })),
                    )
                })),
        )
        .when(open, |d| {
            d.child(
                div()
                    .pl(px(28.))
                    .pb(px(10.))
                    .text_size(px(13.))
                    .text_color(theme::text_dim())
                    .children(location),
            )
        })
        .into_any_element()
}

fn report_row(index: usize, report: &Report, entity: &WeakEntity<ScopeApp>) -> AnyElement {
    div()
        .id(("clean-report", index))
        .flex()
        .items_center()
        .gap(px(12.))
        .p(px(14.))
        .border_b_1()
        .border_color(theme::border())
        .text_size(px(14.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(report.label.clone())
                .children(report.path.as_ref().map(|path| {
                    div()
                        .text_size(px(12.))
                        .text_color(theme::text_faint())
                        .truncate()
                        .child(compact_path(&path.display().to_string()))
                })),
        )
        .child(theme::format_size(report.bytes))
        .when_some(report.path.clone(), |d, path| {
            d.cursor_pointer()
                .hover(|d| d.bg(theme::hover_surface()))
                .child(Icon::new(IconName::FolderOpen).size(px(16.)))
                .on_click(act(entity, move |app, _| {
                    app.open_clean_folder(path.clone())
                }))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::AssetSource;

    #[test]
    fn category_icons_are_in_the_default_bundle() {
        for group in Group::ALL {
            let category = Category {
                group,
                bytes: 0,
                partial: false,
            };
            let path = category.icon().path();
            assert!(
                gpui_kit::assets::Assets.load(&path).unwrap().is_some(),
                "{path}"
            );
        }
    }
}
