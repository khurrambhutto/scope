use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonCustomVariant, ButtonVariants},
    input::{
        InputGroup, InputGroupAddon, InputGroupAddonAlignment, InputGroupInput, InputGroupText,
    },
    FocusableExt as _, Icon,
};
use gpui_kit::prelude::*;
use gpui_kit::{div, px, rems, AnyElement, Context};

use crate::domain::package::PackageSource;
use crate::theme::{self, border, elev2, text, text_dim, text_faint};

use super::app_view::{act, ScopeApp};
use super::widgets::{menu_item, select_widget, view_toggle_button};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewMode {
    Uninstall,
    Updates,
    Disk,
    Clean,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SourceFilter {
    All,
    Apt,
    Dnf,
    Snap,
    Flatpak,
    AppImage,
    Others,
}

const ICON_CLEAN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/clean.svg");

impl SourceFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            SourceFilter::All => "Any source",
            SourceFilter::Apt => "APT",
            SourceFilter::Dnf => "DNF",
            SourceFilter::Snap => "Snap",
            SourceFilter::Flatpak => "Flatpak",
            SourceFilter::AppImage => "AppImage",
            SourceFilter::Others => "Others",
        }
    }

    pub(super) fn matches(self, source: PackageSource) -> bool {
        match self {
            SourceFilter::All => true,
            SourceFilter::Apt => source == PackageSource::Apt,
            SourceFilter::Dnf => source == PackageSource::Dnf,
            SourceFilter::Snap => source == PackageSource::Snap,
            SourceFilter::Flatpak => source == PackageSource::Flatpak,
            SourceFilter::AppImage => source == PackageSource::AppImage,
            SourceFilter::Others => matches!(
                source,
                PackageSource::Steam
                    | PackageSource::Desktop
                    | PackageSource::Uv
                    | PackageSource::Pipx
                    | PackageSource::Cargo
                    | PackageSource::Npm
                    | PackageSource::Bun
                    | PackageSource::JetBrainsToolbox
            ),
        }
    }
}

fn source_options(
    availability: Option<&crate::domain::scanner::ScanAvailability>,
) -> Vec<SourceFilter> {
    let (apt, dnf) = availability.map_or((false, false), |a| (a.apt, a.dnf));
    [
        (SourceFilter::All, true),
        (SourceFilter::Apt, apt),
        (SourceFilter::Dnf, dnf),
        (SourceFilter::Snap, true),
        (SourceFilter::Flatpak, true),
        (SourceFilter::AppImage, true),
        (SourceFilter::Others, true),
    ]
    .into_iter()
    .filter_map(|(filter, shown)| shown.then_some(filter))
    .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenSelect {
    Source,
    ScanNotices,
}

impl ScopeApp {
    pub(super) fn view_navigation(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded_full()
            .border_1()
            .border_color(border())
            .bg(elev2())
            .children(
                [
                    (
                        "view-apps",
                        "Apps",
                        Icon::new(IconName::LayoutDashboard),
                        ViewMode::Uninstall,
                    ),
                    (
                        "view-updates",
                        "Updates",
                        Icon::new(IconName::RefreshCw),
                        ViewMode::Updates,
                    ),
                    (
                        "view-disk",
                        "Disk",
                        Icon::new(IconName::ChartPie),
                        ViewMode::Disk,
                    ),
                    (
                        "view-clean",
                        "Clean",
                        Icon::empty().path(ICON_CLEAN),
                        ViewMode::Clean,
                    ),
                ]
                .into_iter()
                .map(|(id, label, icon, mode)| {
                    let active = self.view_mode == mode;
                    Button::new(id)
                        .label(label)
                        .when(!compact, |button| button.icon(icon))
                        .rounded(px(18.))
                        .h(px(30.))
                        .px(px(if compact { 10. } else { 16. }))
                        .text_size(px(13.))
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .color(if active {
                                    theme::selected_surface()
                                } else {
                                    elev2()
                                })
                                .foreground(if active {
                                    theme::accent_text()
                                } else {
                                    text_dim()
                                })
                                .hover(theme::hover_surface())
                                .active(theme::selected_surface()),
                        )
                        .toggled(active)
                        .on_click(act(&entity, move |this, cx| this.set_view_mode(mode, cx)))
                }),
            )
    }

    fn search_box(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.packages.len();
        let count = format!("{shown} result{}", if shown == 1 { "" } else { "s" });
        InputGroup::new("scope-search")
            .focus_ring(false)
            .max_w(rems(20.))
            .ml(px(12.))
            .h(px(34.))
            .rounded_full()
            .bg(elev2())
            .border_color(border())
            .text_color(text())
            .input(
                InputGroupInput::new(&self.search_input)
                    .aria_label("Search installed items")
                    .cleanable(true)
                    .text_size(px(13.))
                    .text_color(text()),
            )
            .addon(
                InputGroupAddon::new("scope-search-icon")
                    .child(Icon::new(IconName::Search).size_4().text_color(text_dim())),
            )
            .addon(
                InputGroupAddon::new("scope-search-count")
                    .align(InputGroupAddonAlignment::InlineEnd)
                    .child(InputGroupText::new().text_color(text_faint()).child(count)),
            )
    }

    pub(super) fn filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let open = self.open_select;

        let show_all_button = view_toggle_button(
            "show-all",
            if self.show_all {
                "Show apps"
            } else {
                "Show all"
            },
            self.show_all,
            act(&entity, |this, cx| {
                this.show_all = !this.show_all;
                cx.notify();
            }),
        );

        let source_select = select_widget(
            "source-select",
            self.source_filter.label(),
            open == Some(OpenSelect::Source),
            &self.keyboard.menu,
            act(&entity, |this, cx| {
                this.open_select = match this.open_select {
                    Some(OpenSelect::Source) => None,
                    _ => Some(OpenSelect::Source),
                };
                cx.notify();
            }),
            {
                let entity = entity.clone();
                let current = self.source_filter;
                let options = source_options(self.packages.scan().map(|scan| &scan.availability));
                move || -> Vec<AnyElement> {
                    options
                        .iter()
                        .copied()
                        .enumerate()
                        .map(|(ix, value)| {
                            let label = value.label();
                            menu_item(
                                ("source-item", ix).into(),
                                label,
                                value == current,
                                act(&entity, move |this, cx| {
                                    this.source_filter = value;
                                    this.open_select = None;
                                    cx.notify();
                                }),
                            )
                            .into_any_element()
                        })
                        .collect()
                }
            },
        );

        let rescan = Button::new("rescan")
            .icon(IconName::RefreshCw)
            .accessibility_label("Rescan installed apps")
            .rounded(px(18.))
            .size(px(34.))
            .loading(self.refreshing)
            .on_click(act(&entity, |this, cx| {
                if !this.refreshing {
                    this.start_scan(cx);
                }
            }));

        div()
            .key_context(super::keyboard::FILTERS_CONTEXT)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .pl(px(32.))
            .pr(px(16.))
            .py(px(12.))
            .child(self.search_box(cx))
            .child(div().flex_1())
            .child(show_all_button)
            .child(source_select)
            .children(self.scan_notice_control(&entity))
            .child(rescan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_filter_matches_only_the_selected_source() {
        assert!(SourceFilter::All.matches(PackageSource::Apt));
        assert!(SourceFilter::All.matches(PackageSource::AppImage));
        assert!(SourceFilter::All.matches(PackageSource::Desktop));
        assert!(SourceFilter::Apt.matches(PackageSource::Apt));
        assert!(!SourceFilter::Apt.matches(PackageSource::Snap));
        assert!(SourceFilter::Dnf.matches(PackageSource::Dnf));
        assert!(!SourceFilter::Dnf.matches(PackageSource::Apt));
        assert!(!SourceFilter::Apt.matches(PackageSource::Dnf));
        assert!(SourceFilter::Snap.matches(PackageSource::Snap));
        assert!(!SourceFilter::Snap.matches(PackageSource::Flatpak));
        assert!(SourceFilter::Flatpak.matches(PackageSource::Flatpak));
        assert!(!SourceFilter::Flatpak.matches(PackageSource::Apt));
        assert!(SourceFilter::AppImage.matches(PackageSource::AppImage));
        assert!(!SourceFilter::AppImage.matches(PackageSource::Snap));
        for source in [
            PackageSource::Uv,
            PackageSource::Pipx,
            PackageSource::Cargo,
            PackageSource::Npm,
            PackageSource::Bun,
            PackageSource::Steam,
            PackageSource::Desktop,
            PackageSource::JetBrainsToolbox,
        ] {
            assert!(SourceFilter::Others.matches(source));
        }
        for source in [
            PackageSource::Apt,
            PackageSource::Dnf,
            PackageSource::Snap,
            PackageSource::Flatpak,
            PackageSource::AppImage,
        ] {
            assert!(!SourceFilter::Others.matches(source));
        }
    }

    #[test]
    fn the_system_package_filter_follows_the_installed_package_manager() {
        let fedora = crate::domain::scanner::ScanAvailability {
            dnf: true,
            ..Default::default()
        };
        let options = source_options(Some(&fedora));
        assert!(options.contains(&SourceFilter::Dnf));
        assert!(!options.contains(&SourceFilter::Apt));

        let ubuntu = crate::domain::scanner::ScanAvailability {
            apt: true,
            ..Default::default()
        };
        let options = source_options(Some(&ubuntu));
        assert!(options.contains(&SourceFilter::Apt));
        assert!(!options.contains(&SourceFilter::Dnf));

        let options = source_options(None);
        assert!(!options.contains(&SourceFilter::Apt));
        assert!(!options.contains(&SourceFilter::Dnf));
    }
}
