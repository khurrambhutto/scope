use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    Selectable,
};
use gpui_kit::prelude::*;
use gpui_kit::{deferred, div, px, AnyElement, FontWeight, WeakEntity};

use super::app_view::{act, ScopeApp};
use super::filters::OpenSelect;
use super::widgets::dismiss_button;
use crate::domain::scanner::ScanAvailability;
use crate::theme;

#[derive(Default)]
pub(super) struct ScanNotices {
    retained: bool,
    messages: Vec<(&'static str, String)>,
    dismissed: HashMap<&'static str, String>,
}

impl ScanNotices {
    pub(super) fn reset(&mut self) {
        self.retained = false;
        self.messages.clear();
        self.dismissed.clear();
    }

    pub(super) fn dismiss(&mut self, source: &'static str, message: String) {
        self.dismissed.insert(source, message);
    }

    pub(super) fn publish(&mut self, availability: &ScanAvailability, retained: bool) {
        if self.retained != retained {
            self.dismissed.clear();
            self.retained = retained;
        }
        self.messages = [
            ("APT", availability.apt_error.as_deref()),
            ("DNF", availability.dnf_error.as_deref()),
            ("Snap", availability.snap_error.as_deref()),
            ("Flatpak", availability.flatpak_error.as_deref()),
            ("AppImage", availability.appimage_error.as_deref()),
            ("Steam", availability.steam_error.as_deref()),
            (
                "JetBrains Toolbox",
                availability.jetbrains_toolbox_error.as_deref(),
            ),
            ("uv", availability.uv_error.as_deref()),
            ("pipx", availability.pipx_error.as_deref()),
            ("Cargo", availability.cargo_error.as_deref()),
            ("npm", availability.npm_error.as_deref()),
            ("Bun", availability.bun_error.as_deref()),
        ]
        .into_iter()
        .filter_map(|(source, message)| Some((source, message?.to_owned())))
        .collect();
    }

    pub(super) fn visible(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.messages.iter().filter_map(|(source, message)| {
            (self.dismissed.get(source) != Some(message)).then_some((*source, message.as_str()))
        })
    }
}

impl ScopeApp {
    pub(super) fn close_empty_notices(&mut self) {
        if self.open_select == Some(OpenSelect::ScanNotices)
            && self.scan_notices.visible().next().is_none()
        {
            self.open_select = None;
        }
    }

    pub(super) fn scan_notice_control(&self, entity: &WeakEntity<Self>) -> Option<AnyElement> {
        self.scan_notices.visible().next()?;
        let open = self.open_select == Some(OpenSelect::ScanNotices);
        let button = Button::new("scan-notices")
            .ghost()
            .icon(IconName::CircleAlert)
            .accessibility_label("Scan warnings")
            .tooltip("Scan warnings")
            .size(px(34.))
            .rounded_full()
            .text_color(theme::text_faint())
            .selected(open)
            .on_click(act(entity, move |this, cx| {
                this.open_select = (!open).then_some(OpenSelect::ScanNotices);
                cx.notify();
            }));
        Some(
            div()
                .relative()
                .flex_none()
                .child(button)
                .when(open, |this| {
                    let items = self.scan_notices.visible().map(|(source, message)| {
                        let dismissed = message.to_owned();
                        div()
                            .flex_none()
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .p(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(source))
                                    .child(
                                        div()
                                            .text_color(theme::text_dim())
                                            .child(message.to_owned()),
                                    ),
                            )
                            .child(dismiss_button(
                                format!("source-warning-dismiss-{source}").into(),
                                "Dismiss scan warning",
                                act(entity, move |this, cx| {
                                    this.scan_notices.dismiss(source, dismissed.clone());
                                    this.close_empty_notices();
                                    cx.notify();
                                }),
                            ))
                    });
                    this.child(deferred(
                        div()
                            .id("scan-warning-menu")
                            .absolute()
                            .top(px(38.))
                            .right_0()
                            .w(px(340.))
                            .max_h(px(260.))
                            .overflow_y_scroll()
                            .p(px(6.))
                            .rounded(px(14.))
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::elev2())
                            .shadow_lg()
                            .occlude()
                            .when(self.scan_notices.retained, |menu| {
                                menu.child(
                                    div()
                                        .px(px(10.))
                                        .pt(px(8.))
                                        .text_size(px(13.))
                                        .text_color(theme::text_dim())
                                        .child("Showing the previous inventory."),
                                )
                            })
                            .children(items),
                    ))
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_warning_can_be_dismissed_independently() {
        let availability = ScanAvailability {
            apt_error: Some("apt failed".into()),
            snap_error: Some("snap failed".into()),
            flatpak_error: Some("flatpak failed".into()),
            steam_error: Some("steam failed".into()),
            appimage_error: Some("appimage failed".into()),
            jetbrains_toolbox_error: Some("toolbox failed".into()),
            uv_error: Some("uv failed".into()),
            pipx_error: Some("pipx failed".into()),
            cargo_error: Some("cargo failed".into()),
            npm_error: Some("npm failed".into()),
            bun_error: Some("bun failed".into()),
            ..Default::default()
        };
        let mut notices = ScanNotices::default();
        notices.publish(&availability, false);
        let warnings = notices.messages.clone();
        assert_eq!(warnings.len(), 11);
        for (index, (source, message)) in warnings.into_iter().enumerate() {
            notices.dismiss(source, message);
            assert_eq!(notices.visible().count(), 10 - index);
            assert!(!notices.visible().any(|(label, _)| label == source));
        }
        assert_eq!(availability.snap_error.as_deref(), Some("snap failed"));
    }

    #[test]
    fn dismissed_warning_stays_hidden_when_scan_results_are_republished() {
        let availability = ScanAvailability {
            snap_error: Some("Store timed out".into()),
            ..Default::default()
        };
        let mut notices = ScanNotices::default();
        notices.dismiss("Snap", "Store timed out".into());
        notices.publish(&availability, false);
        assert_eq!(notices.visible().count(), 0);
    }

    #[test]
    fn retaining_the_previous_list_still_reports_the_new_failure_once() {
        let mut notices = ScanNotices::default();
        let failure = ScanAvailability {
            apt_error: Some("dpkg-query exceeded its capture limit".into()),
            ..Default::default()
        };
        notices.publish(&failure, true);
        let (label, text) = notices.visible().next().unwrap();
        assert_eq!(label, "APT");
        assert!(notices.retained && text.contains("dpkg-query"));
        notices.dismiss(label, text.to_owned());
        notices.publish(&failure, true);
        assert_eq!(notices.visible().count(), 0);
        notices.publish(&failure, false);
        assert!(!notices.retained);
        assert_eq!(
            notices.visible().next(),
            Some(("APT", "dpkg-query exceeded its capture limit"))
        );
    }

    #[test]
    fn changed_warning_is_visible_even_after_dismissal() {
        let mut notices = ScanNotices::default();
        notices.dismiss("Snap", "Store timed out".into());
        let availability = ScanAvailability {
            snap_error: Some("Could not run snap".into()),
            ..Default::default()
        };
        notices.publish(&availability, false);
        assert_eq!(
            notices.visible().next(),
            Some(("Snap", "Could not run snap"))
        );
    }

    #[test]
    fn rescan_allows_the_same_warning_to_appear_again() {
        let mut notices = ScanNotices::default();
        notices.dismiss("npm", "Registry unavailable".into());
        notices.reset();
        let availability = ScanAvailability {
            npm_error: Some("Registry unavailable".into()),
            ..Default::default()
        };
        notices.publish(&availability, false);
        assert_eq!(
            notices.visible().next(),
            Some(("npm", "Registry unavailable"))
        );
    }
}
