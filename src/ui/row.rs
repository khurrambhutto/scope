use gpui_kit::component::button::Button;
use gpui_kit::prelude::*;
use gpui_kit::{div, img, px, rgba, svg, AnyElement, FontWeight, WeakEntity};

use crate::backend::{self, OpKind};
use crate::domain::listing;
use crate::domain::package::{InstalledPackage, PackageSource, SteamUpdateStatus};
use crate::domain::package_details::PackageDetails;
use crate::theme::{self, display_title, text_dim};

use super::app_view::{act, ScopeApp};
use super::filters::ViewMode;
use super::package_detail_state::MeasuredSize;
use super::widgets::{button, ButtonStyle, DisabledLook};

pub(super) struct RowState<'a> {
    pub selected: bool,
    /// False while the details collapse, when the action must not take focus.
    pub action_focusable: bool,
    pub view_mode: ViewMode,
    pub operation_busy: bool,
    pub index: usize,
    /// The keyboard is on this row.
    pub outlined: bool,
    pub hover: bool,
    pub package_details: Option<&'a PackageDetails>,
    pub measured_size: Option<MeasuredSize>,
}

pub(super) fn row_element(
    entity: &WeakEntity<ScopeApp>,
    pkg: &InstalledPackage,
    state: RowState<'_>,
) -> AnyElement {
    let RowState {
        selected,
        action_focusable,
        view_mode,
        operation_busy,
        index,
        outlined,
        hover,
        package_details,
        measured_size,
    } = state;
    let title = display_title(pkg);
    let key = pkg.key.clone();
    let facts = [
        version_text(pkg, view_mode == ViewMode::Updates),
        size_text(pkg, measured_size),
    ];

    let steam_update_status = (pkg.source == PackageSource::Steam
        && matches!(
            pkg.steam_update_status,
            Some(
                SteamUpdateStatus::Pending
                    | SteamUpdateStatus::Paused
                    | SteamUpdateStatus::InProgress
            )
        ))
    .then(|| theme::steam_update_status_label(pkg.steam_update_status));

    let action: Option<AnyElement> = if pkg.source == PackageSource::Steam {
        pkg.steam_library_url()
            .map(|url| steam_action_button(url, action_focusable))
    } else if pkg.source == PackageSource::JetBrainsToolbox {
        Some(jetbrains_toolbox_action_button(entity, action_focusable))
    } else if view_mode == ViewMode::Updates && pkg.has_update {
        Some(action_button(
            entity,
            pkg.key.clone(),
            OpKind::Update,
            "Update",
            action_focusable,
            operation_busy,
        ))
    } else if view_mode == ViewMode::Uninstall {
        Some(if listing::can_uninstall(pkg) {
            action_button(
                entity,
                pkg.key.clone(),
                OpKind::Uninstall,
                "Uninstall",
                action_focusable,
                operation_busy,
            )
        } else {
            unavailable_action_button(pkg)
        })
    } else {
        None
    };

    let has_action = action.is_some();
    let show_removal_size =
        selected && view_mode == ViewMode::Uninstall && listing::can_uninstall(pkg);
    let row = div()
        .id(("row", index))
        .group("row")
        .relative()
        .flex()
        .items_center()
        .gap(px(12.))
        .w_full()
        .px(px(12.))
        .when(has_action, |this| {
            this.pr(px(if show_removal_size {
                352.
            } else if matches!(
                pkg.source,
                PackageSource::Steam | PackageSource::JetBrainsToolbox
            ) {
                170.
            } else {
                154.
            }))
        })
        .py(px(10.))
        .my(px(2.))
        .rounded(px(12.))
        .border_1()
        .when(selected, |this| {
            this.my(px(0.))
                .rounded(px(0.))
                .rounded_t(px(12.))
                .border_0()
        })
        .cursor_pointer()
        .border_color(if selected || outlined {
            theme::border_hover()
        } else {
            rgba(0x00000000).into()
        })
        .bg(if selected {
            theme::detail_surface()
        } else {
            rgba(0x00000000).into()
        })
        .when(hover, |this| {
            this.hover(|this| {
                this.bg(if selected {
                    theme::detail_hover_surface()
                } else {
                    theme::hover_surface()
                })
            })
        })
        .on_click(act(entity, move |this, cx| this.toggle_select(&key, cx)))
        .child(package_icon(pkg, 40.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .text_color(text_dim())
                        .truncate()
                        .children(
                            facts
                                .into_iter()
                                .flatten()
                                .flat_map(|fact| [fact, "·".to_string()]),
                        )
                        .child(
                            div()
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(theme::source_color(pkg.source)),
                        )
                        .child(theme::package_source_label(pkg))
                        .when_some(steam_update_status, |this, status| {
                            this.child("·").child(status)
                        }),
                ),
        )
        .when_some(action, |this, action| {
            this.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(20.))
                    .when(show_removal_size, |this| {
                        this.child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_dim())
                                .child(super::package_details::removal_summary(package_details)),
                        )
                    })
                    .opacity(if selected { 1.0 } else { 0.0 })
                    .when(hover, |this| {
                        this.group_hover("row", |this| this.opacity(1.0))
                    })
                    .child(action),
            )
        });

    row.into_any_element()
}

/// The row's version, with the available update when the Updates view lists it.
/// Unknown versions are left out rather than shown as placeholders. Targets are raw
/// source versions, so they are left out when a display version replaces the raw one
/// (a Snap's release label against its next Git revision would not compare).
fn version_text(pkg: &InstalledPackage, show_update: bool) -> Option<String> {
    let current = pkg.version_label();
    let comparable = pkg
        .display_version
        .as_deref()
        .is_none_or(|display| display.is_empty() || display == pkg.version);
    let update = pkg.update_version.as_deref().filter(|target| {
        show_update
            && comparable
            && pkg.has_update
            && !target.is_empty()
            && *target != "latest"
            && *target != current
            && *target != pkg.version
    });
    match (current.is_empty(), update) {
        (true, None) => None,
        (false, None) => Some(current.to_owned()),
        (true, Some(target)) => Some(format!("→ {target}")),
        (false, Some(target)) => Some(format!("{current} → {target}")),
    }
}

/// The finished "Removes" estimate once details have measured it, else the scanner's size.
fn size_text(pkg: &InstalledPackage, measured: Option<MeasuredSize>) -> Option<String> {
    match measured {
        Some(MeasuredSize { bytes: 0, complete }) => {
            Some(format!("0 B{}", if complete { "" } else { "+" }))
        }
        Some(MeasuredSize { bytes, complete }) => Some(format!(
            "{}{}",
            theme::format_size(bytes),
            if complete { "" } else { "+" }
        )),
        None => (pkg.size_bytes > 0).then(|| theme::format_size(pkg.size_bytes)),
    }
}

fn action_button(
    entity: &WeakEntity<ScopeApp>,
    key: String,
    kind: OpKind,
    label: &'static str,
    focusable: bool,
    operation_busy: bool,
) -> AnyElement {
    let entity = entity.clone();
    let action_id = match kind {
        OpKind::Uninstall => "action-uninstall",
        OpKind::Update | OpKind::Install => "action-update",
    };
    button(
        action_id,
        label,
        match kind {
            OpKind::Uninstall => ButtonStyle::Danger,
            OpKind::Update | OpKind::Install => ButtonStyle::Update,
        },
        move |_ev, _window, cx| {
            cx.stop_propagation();
            entity
                .update(cx, |this, cx| this.open_op_by_key(kind, &key, cx))
                .ok();
        },
    )
    .disabled_look(operation_busy)
    .tab_stop(focusable && !operation_busy)
    .into_any_element()
}

fn steam_action_button(url: String, focusable: bool) -> AnyElement {
    button(
        "action-open-steam",
        "Open in Steam",
        ButtonStyle::Neutral,
        move |_ev, _window, cx| {
            cx.stop_propagation();
            cx.open_url(&url);
        },
    )
    .tooltip("Manage updates in Steam")
    .accessibility_label("Open this item in Steam")
    .tab_stop(focusable)
    .into_any_element()
}

fn jetbrains_toolbox_action_button(entity: &WeakEntity<ScopeApp>, focusable: bool) -> AnyElement {
    let entity = entity.clone();
    button(
        "action-open-jetbrains-toolbox",
        "Open Toolbox",
        ButtonStyle::Neutral,
        move |_ev, _window, cx| {
            cx.stop_propagation();
            entity
                .update(cx, |this, cx| this.open_jetbrains_toolbox(cx))
                .ok();
        },
    )
    .tooltip("Open JetBrains Toolbox")
    .accessibility_label("Open JetBrains Toolbox")
    .tab_stop(focusable)
    .into_any_element()
}

fn unavailable_action_button(pkg: &InstalledPackage) -> AnyElement {
    Button::new("action-unavailable")
        .label("Not supported")
        .tooltip(
            listing::uninstall_block_reason(pkg)
                .unwrap_or_else(|| "This installation cannot be removed by Scope.".into()),
        )
        .rounded(px(18.))
        .h(px(34.))
        .px(px(12.))
        .text_size(px(12.))
        .disabled_look(true)
        .tab_stop(false)
        .into_any_element()
}

pub(super) fn package_icon(pkg: &InstalledPackage, size: f32) -> AnyElement {
    if let Some(path) = backend::icon_path(pkg) {
        if crate::domain::icons::is_symbolic(&path) {
            return div()
                .flex_none()
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .external_path(path.to_string_lossy().into_owned())
                        .size(px(size * 0.75))
                        .text_color(theme::text()),
                )
                .into_any_element();
        }
        return img(path)
            .id("icon")
            .size(px(size))
            .rounded(px(10.))
            .into_any_element();
    }
    let title = display_title(pkg);
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::source_color(pkg.source))
        .text_color(theme::on_accent())
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(if size > 48. { 18. } else { 14. }))
        .child(theme::initials(&title))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_leave_out_unknown_facts() {
        let mut pkg = InstalledPackage::new(PackageSource::Desktop, "/x.desktop");
        assert_eq!(version_text(&pkg, true), None);
        assert_eq!(size_text(&pkg, None), None);
        pkg.source = PackageSource::AppImage;
        pkg.version = "unknown".into();
        assert_eq!(version_text(&pkg, false), None);
    }

    #[test]
    fn updates_view_shows_the_target_version() {
        let mut pkg = InstalledPackage::new(PackageSource::Snap, "code");
        pkg.version = "1.96".into();
        pkg.has_update = true;
        pkg.update_version = Some("1.97".into());
        assert_eq!(version_text(&pkg, true).as_deref(), Some("1.96 → 1.97"));
        assert_eq!(version_text(&pkg, false).as_deref(), Some("1.96"));
        pkg.version = "abc123".into();
        pkg.display_version = Some("1.96".into());
        pkg.update_version = Some("def456".into());
        assert_eq!(version_text(&pkg, true).as_deref(), Some("1.96"));
        pkg.version = "1.96".into();
        pkg.update_version = Some("latest".into());
        assert_eq!(version_text(&pkg, true).as_deref(), Some("1.96"));
        pkg.version.clear();
        pkg.display_version = None;
        pkg.update_version = Some("2".into());
        assert_eq!(version_text(&pkg, true).as_deref(), Some("→ 2"));
    }

    #[test]
    fn finished_removal_estimates_replace_the_scanner_size() {
        let mut pkg = InstalledPackage::new(PackageSource::Snap, "bitwarden");
        pkg.size_bytes = 170 * 1024 * 1024;
        assert_eq!(size_text(&pkg, None).as_deref(), Some("170 MB"));
        let measured = MeasuredSize {
            bytes: 358 * 1024 * 1024,
            complete: true,
        };
        assert_eq!(size_text(&pkg, Some(measured)).as_deref(), Some("358 MB"));
        let partial = MeasuredSize {
            complete: false,
            ..measured
        };
        assert_eq!(size_text(&pkg, Some(partial)).as_deref(), Some("358 MB+"));
    }
}
