use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, linear_color_stop, linear_gradient, px, relative, AnyElement, App, ClickEvent, FontWeight,
    Pixels, WeakEntity, Window,
};

use crate::backend::OpKind;
use crate::domain::operations::OperationPlan;
use crate::domain::package::{InstalledPackage, PackageSource};
use crate::theme::{self, border, display_title, elev, text_dim};

use super::app_view::{act, ScopeApp};
use super::widgets::{banner, button, dialog_actions, plan_rows, BannerKind, ButtonStyle};

#[derive(Clone)]
pub(super) enum Dialog {
    Loading {
        kind: OpKind,
        pkg: InstalledPackage,
    },
    Failed {
        kind: OpKind,
        pkg: InstalledPackage,
        message: String,
    },
    Confirm {
        kind: OpKind,
        pkg: InstalledPackage,
        plan: Box<OperationPlan>,
        selected_cleanup: Vec<String>,
    },
    UpdateAll(Box<super::update_all::UpdateAllReview>),
}

impl ScopeApp {
    pub(super) fn dialog_element(
        &self,
        entity: &WeakEntity<ScopeApp>,
        corner_radius: Pixels,
    ) -> AnyElement {
        let Some(dialog) = &self.dialog else {
            return div().into_any_element();
        };
        let (kind, pkg) = match dialog {
            Dialog::UpdateAll(review) => {
                return super::update_all::review_element(entity, review, corner_radius)
            }
            Dialog::Loading { kind, pkg }
            | Dialog::Failed { kind, pkg, .. }
            | Dialog::Confirm { kind, pkg, .. } => (*kind, pkg),
        };
        let title = display_title(pkg);
        let heading = match kind {
            OpKind::Uninstall => format!("Uninstall {title}"),
            OpKind::Update => format!("Update {title}"),
            OpKind::Install => format!("Install {title}"),
        };

        let body: AnyElement = match dialog {
            Dialog::UpdateAll(_) => return div().into_any_element(),
            Dialog::Loading { kind, .. } => div()
                .p(px(20.))
                .text_color(text_dim())
                .text_size(px(14.))
                .child(match kind {
                    OpKind::Uninstall => "Preparing uninstall preview…",
                    OpKind::Update => "Preparing update preview…",
                    OpKind::Install => "Preparing install preview…",
                })
                .into_any_element(),
            Dialog::Failed { message, .. } => div()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(banner(message, BannerKind::Error))
                .child(div().flex().justify_end().child(button(
                    "dlg-error-close",
                    "Close",
                    ButtonStyle::Neutral,
                    act(entity, |this, cx| this.close_dialog(cx)),
                )))
                .into_any_element(),
            Dialog::Confirm {
                kind,
                pkg,
                plan,
                selected_cleanup,
            } => confirm_body(entity, *kind, pkg, plan, selected_cleanup),
        };

        if matches!(dialog, Dialog::Confirm { .. }) {
            review_modal_shell(heading, body, entity, corner_radius)
        } else {
            modal_shell(heading, body, entity, corner_radius)
        }
    }
}

pub(super) fn modal_shell(
    heading: String,
    body: AnyElement,
    entity: &WeakEntity<ScopeApp>,
    corner_radius: Pixels,
) -> AnyElement {
    modal_shell_styled(heading, body, entity, corner_radius, ModalStyle::Operation)
}

pub(super) fn review_modal_shell(
    heading: String,
    body: AnyElement,
    entity: &WeakEntity<ScopeApp>,
    corner_radius: Pixels,
) -> AnyElement {
    modal_shell_styled(heading, body, entity, corner_radius, ModalStyle::Review)
}

pub(super) fn settings_modal_shell(
    body: AnyElement,
    entity: &WeakEntity<ScopeApp>,
    corner_radius: Pixels,
) -> AnyElement {
    modal_shell_styled(
        "Settings".into(),
        body,
        entity,
        corner_radius,
        ModalStyle::Settings,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalStyle {
    Operation,
    Settings,
    Review,
}

fn modal_shell_styled(
    heading: String,
    body: AnyElement,
    entity: &WeakEntity<ScopeApp>,
    corner_radius: Pixels,
    style: ModalStyle,
) -> AnyElement {
    let settings = style == ModalStyle::Settings;
    div()
        .id("modal-overlay")
        .absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .left_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .rounded(corner_radius)
        .bg(theme::scrim())
        .on_click(act(entity, |this, cx| this.close_dialog(cx)))
        .child(
            div()
                .id("modal-card")
                .on_click(|_ev: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                })
                .w(px(560.))
                .max_h(px(600.))
                .overflow_y_scroll()
                .rounded(px(16.))
                .when(style == ModalStyle::Review, |this| {
                    this.max_w(relative(0.92))
                        .max_h(relative(0.9))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                })
                .when(settings, |this| this.w(px(420.)).rounded(px(12.)))
                .border_1()
                .border_color(border())
                .bg(elev())
                .when(settings, |this| {
                    this.bg(linear_gradient(
                        180.,
                        linear_color_stop(theme::background_top(), 0.),
                        linear_color_stop(theme::background_bottom(), 1.),
                    ))
                })
                .shadow_lg()
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(20.))
                        .py(px(16.))
                        .when(settings, |this| {
                            this.pl(px(20.)).pr(px(16.)).pt(px(18.)).pb(px(14.))
                        })
                        .when(!settings, |this| this.border_b_1().border_color(border()))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .when(settings, |this| this.text_size(px(16.)))
                                .child(heading),
                        )
                        .child(modal_close(entity)),
                )
                .child(body),
        )
        .into_any_element()
}

pub(super) fn modal_close(entity: &WeakEntity<ScopeApp>) -> Button {
    Button::new("modal-close")
        .ghost()
        .icon(IconName::Close)
        .accessibility_label("Close dialog")
        .size(px(30.))
        .rounded(px(16.))
        .on_click(act(entity, |this, cx| this.close_dialog(cx)))
}

/// The installed version as the row shows it, or "Unknown" when the source reports none.
fn confirmation_version(pkg: &InstalledPackage, plan: &OperationPlan) -> String {
    let label = if plan.current_version == pkg.version {
        pkg.version_label()
    } else {
        plan.current_version.as_str()
    };
    if label.is_empty() || label.eq_ignore_ascii_case("unknown") {
        "Unknown".into()
    } else {
        label.into()
    }
}

/// The package identity a confirmation shows. Path-based targets (AppImages,
/// extracted apps, web app shortcuts) show the app name; the path stays in the plan.
pub(super) fn confirmation_package(pkg: &InstalledPackage, id: &str) -> String {
    if id.starts_with('/') {
        theme::display_title(pkg)
    } else {
        id.to_string()
    }
}

fn confirm_body(
    entity: &WeakEntity<ScopeApp>,
    kind: OpKind,
    pkg: &InstalledPackage,
    plan: &OperationPlan,
    selected_cleanup: &[String],
) -> AnyElement {
    if plan.protected {
        let reason = plan
            .protection_reason
            .clone()
            .unwrap_or_else(|| "This package is protected and cannot be changed.".to_string());
        return div()
            .p(px(20.))
            .flex()
            .flex_col()
            .child(banner(&reason, BannerKind::Warn))
            .child(dialog_actions(vec![button(
                "dlg-protected-cancel",
                "Close",
                ButtonStyle::Neutral,
                act(entity, |this, cx| this.close_dialog(cx)),
            )
            .into_any_element()]))
            .into_any_element();
    }

    let mut rows: Vec<(&'static str, String)> =
        vec![("Package", confirmation_package(pkg, plan.target.id()))];
    if let Some(scope) = plan.target.install_scope() {
        rows.push(("Scope", scope.id().to_string()));
    }
    match kind {
        OpKind::Uninstall | OpKind::Install => {
            rows.push(("Version", confirmation_version(pkg, plan)));
        }
        OpKind::Update => {
            rows.push(("Current version", confirmation_version(pkg, plan)));
            rows.push((
                "Target version",
                if plan.target_version.is_empty() {
                    "latest".to_string()
                } else {
                    plan.target_version.clone()
                },
            ));
        }
    }
    if kind == OpKind::Update {
        rows.push((
            "Size",
            if pkg.size_bytes == 0 {
                "Unknown".into()
            } else {
                theme::format_size(pkg.size_bytes)
            },
        ));
    } else if pkg.size_bytes > 0
        && pkg.source != PackageSource::Snap
        && !crate::domain::tool_managers::is_tool_source(pkg.source)
    {
        rows.push(("Size", theme::format_size(pkg.size_bytes)));
    }

    if kind == OpKind::Update {
        return confirm_actions(
            entity,
            ButtonStyle::Update,
            "Confirm",
            div().child(plan_rows(rows)),
        );
    }

    let confirm_style = match kind {
        OpKind::Uninstall => ButtonStyle::Danger,
        OpKind::Update | OpKind::Install => ButtonStyle::Update,
    };

    confirm_actions(
        entity,
        confirm_style,
        if kind == OpKind::Uninstall {
            "Uninstall"
        } else {
            "Confirm"
        },
        div()
            .child(plan_rows(rows))
            .when_some(
                (kind == OpKind::Uninstall)
                    .then(|| crate::domain::listing::uninstall_warning(pkg))
                    .flatten(),
                |this, warning| {
                    this.child(
                        div()
                            .mt(px(12.))
                            .text_size(px(13.))
                            .text_color(text_dim())
                            .child(warning),
                    )
                },
            )
            .when(kind == OpKind::Uninstall, |this| {
                this.child(super::uninstall_preview::body(
                    entity,
                    plan,
                    selected_cleanup,
                ))
            }),
    )
}

fn confirm_actions(
    entity: &WeakEntity<ScopeApp>,
    confirm_style: ButtonStyle,
    confirm_label: &'static str,
    content: gpui_kit::Div,
) -> AnyElement {
    div()
        .p(px(20.))
        .flex()
        .flex_col()
        .min_h(px(0.))
        .flex_1()
        .child(
            div()
                .id("review-content")
                .min_h(px(0.))
                .flex_1()
                .overflow_y_scroll()
                .child(content),
        )
        .child(dialog_actions(vec![
            button(
                "dlg-cancel",
                "Cancel",
                ButtonStyle::Neutral,
                act(entity, |this, cx| this.close_dialog(cx)),
            )
            .into_any_element(),
            button(
                "dlg-confirm",
                confirm_label,
                confirm_style,
                act(entity, |this, cx| this.confirm_op(cx)),
            )
            .into_any_element(),
        ]))
        .into_any_element()
}
