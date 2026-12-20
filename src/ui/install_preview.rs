//! App card shared by .deb and AppImage install previews: icon and name,
//! file size, version, developer site, description, and the notes and APT
//! changes the install brings along.

use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, FontWeight};

use crate::domain::install_metadata::InstallMetadata;
use crate::domain::operations::{OperationPlan, OperationTarget};
use crate::domain::package::InstalledPackage;
use crate::theme;

use super::row::package_icon;
use super::widgets::{banner, BannerKind};

pub(super) struct CardDetails {
    pub metadata: InstallMetadata,
    pub size: u64,
    pub version: String,
    pub notes: Vec<String>,
    pub changes: Vec<String>,
}

pub(super) fn details(plan: &OperationPlan) -> Option<CardDetails> {
    match &plan.target {
        OperationTarget::DebInstall { plan: install } => {
            let mut notes = vec![
                "Installs system-wide. Package scripts run with administrator privileges.".into(),
            ];
            if let Some(current) = &install.installed_version {
                notes.push(format!("Replaces installed version {current}."));
            }
            Some(CardDetails {
                metadata: install.metadata.clone(),
                size: install.size_bytes,
                version: install.version.clone(),
                notes,
                changes: install.changes.clone(),
            })
        }
        OperationTarget::AppImageInstall { plan: install } => {
            let mut notes = vec![if install.move_source {
                "Moves the file into ~/AppImages and adds it to your app menu.".into()
            } else {
                "Adds this AppImage to your app menu.".into()
            }];
            notes.extend(install.notes.iter().cloned());
            Some(CardDetails {
                metadata: install.metadata.clone(),
                size: install.source_size,
                version: install.version.clone().unwrap_or_else(|| "Unknown".into()),
                notes,
                changes: Vec::new(),
            })
        }
        _ => None,
    }
}

/// The package as the card shows it: the plan's name and bundled icon once
/// the preview is ready, the file name and a source tile before that.
pub(super) fn card_package(
    opened: &InstalledPackage,
    plan: Option<&OperationPlan>,
) -> InstalledPackage {
    let mut pkg = opened.clone();
    if let Some(plan) = plan {
        pkg.display_name = Some(plan.display_name.clone());
        if let Some(icon) = details(plan).and_then(|details| details.metadata.icon) {
            pkg.icon = Some(icon.url());
        }
    }
    pkg
}

pub(super) fn header(pkg: &InstalledPackage, kind: &'static str) -> AnyElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(16.))
        .child(package_icon(pkg, 64.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(23.))
                        .line_height(px(29.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(theme::display_title(pkg)),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(theme::text_dim())
                        .child(kind),
                ),
        )
        .into_any_element()
}

/// Facts, description, notes and APT changes. Without details the card keeps
/// its shape with quiet placeholders while the preview is prepared.
pub(super) fn content(
    details: Option<&CardDetails>,
    fallback_size: u64,
    loading: bool,
) -> gpui_kit::Div {
    let Some(details) = details else {
        return div().flex().flex_col().gap(px(24.)).child(
            div()
                .flex()
                .gap(px(24.))
                .child(fact("File size", Some(theme::format_size(fallback_size))))
                .when(loading, |this| {
                    this.child(fact("Version", None))
                        .child(fact("Developer site", None).flex_grow(1.4))
                }),
        );
    };
    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(
            div()
                .flex()
                .gap(px(24.))
                .child(fact("File size", Some(theme::format_size(details.size))))
                .child(fact("Version", Some(details.version.clone())))
                .child(website(&details.metadata)),
        )
        .when_some(
            details.metadata.description.as_ref(),
            |this, description| {
                this.child(section(
                    "Description",
                    div()
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .child(description.clone()),
                ))
            },
        );
    if !details.notes.is_empty() {
        content = content.child(section(
            "Notes",
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(theme::text_dim())
                .children(details.notes.iter().map(|note| div().child(note.clone()))),
        ));
    }
    if !details.changes.is_empty() {
        content = content.child(section(
            "Package changes",
            banner(&details.changes.join("\n"), BannerKind::Warn),
        ));
    }
    content
}

/// A labelled block of the card, sharing the facts' label style.
fn section(label: &'static str, body: impl IntoElement) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(label_text(label))
        .child(body)
}

fn label_text(label: &'static str) -> gpui_kit::Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::NORMAL)
        .text_color(theme::text_dim())
        .child(label)
}

/// A labelled value; `None` draws a placeholder bar while it loads.
fn fact(label: &'static str, value: Option<String>) -> gpui_kit::Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .child(label_text(label))
        .map(|this| match value {
            Some(value) if !value.is_empty() => this.child(value),
            Some(_) => this,
            None => this.child(
                div()
                    .mt(px(4.))
                    .h(px(12.))
                    .w(px(72.))
                    .rounded(px(6.))
                    .bg(theme::skeleton()),
            ),
        })
}

fn website(metadata: &InstallMetadata) -> AnyElement {
    let mut column = fact("Developer site", Some(String::new())).flex_grow(1.4);
    match metadata.homepage.as_ref() {
        Some(url) => {
            let label = url::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_string))
                .unwrap_or_else(|| url.clone());
            let url = url.clone();
            column = column.child(
                div()
                    .id("install-developer-site")
                    .cursor_pointer()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(theme::accent_text())
                    .hover(|this| this.underline())
                    .child(label)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        None => column = column.child(div().text_color(theme::text_dim()).child("Not provided")),
    }
    column.into_any_element()
}
