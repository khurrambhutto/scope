use gpui_kit::prelude::*;
use gpui_kit::{
    div, img, px, svg, FontWeight, ImageSource, MouseButton, Pixels, Resource, Window,
    WindowControlArea,
};

use crate::theme::{danger, elev2, text, text_dim};

const LOGO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/scope-logo.svg");
const ICON_MIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/win-min.svg");
const ICON_MAX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/win-max.svg");
const ICON_CLOSE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/win-close.svg");

pub(super) fn title_bar(
    navigation: impl IntoElement,
    corner_radius: Pixels,
    on_settings: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id("titlebar")
        .relative()
        .flex_none()
        .h(px(64.))
        .px(px(16.))
        .gap(px(16.))
        .flex()
        .items_center()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |event, window, _cx| {
            if event.click_count == 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        })
        .child(
            div()
                .flex_1()
                .min_w(px(120.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    img(ImageSource::Resource(Resource::Embedded(LOGO.into())))
                        .size(px(28.))
                        .flex_none(),
                )
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(text())
                        .child("Scope"),
                ),
        )
        .child(
            div()
                .id("titlebar-navigation")
                .flex_none()
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .child(navigation),
        )
        .child(div().flex_1().min_w(px(120.)))
        .child(
            div()
                .absolute()
                .top_0()
                .right_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .id("settings-menu")
                        .mr(px(16.))
                        .w(px(40.))
                        .h(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(text_dim())
                        .hover(|this| this.text_color(text()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(on_settings)
                        .child(
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Menu)
                                .size(px(16.)),
                        ),
                )
                .child(window_control_button(
                    "win-min",
                    ICON_MIN,
                    WindowControlArea::Min,
                    elev2(),
                    text(),
                    px(0.),
                    |window| window.minimize_window(),
                ))
                .child(window_control_button(
                    "win-max",
                    ICON_MAX,
                    WindowControlArea::Max,
                    elev2(),
                    text(),
                    px(0.),
                    |window| window.zoom_window(),
                ))
                .child(window_control_button(
                    "win-close",
                    ICON_CLOSE,
                    WindowControlArea::Close,
                    danger(),
                    crate::theme::on_accent(),
                    corner_radius,
                    |window| window.remove_window(),
                )),
        )
}

pub(super) fn window_control_button(
    id: &'static str,
    icon: &'static str,
    area: WindowControlArea,
    hover_bg: gpui_kit::Hsla,
    hover_fg: gpui_kit::Hsla,
    corner_radius: Pixels,
    action: impl Fn(&mut Window) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .group(id)
        .window_control_area(area)
        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_event, window, _cx| action(window))
        .w(px(46.))
        .h(px(36.))
        .rounded_tr(corner_radius)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |this| this.bg(hover_bg))
        .child(
            svg()
                .path(icon)
                .size(px(13.))
                .flex_none()
                .text_color(text_dim())
                .group_hover(id, move |this| this.text_color(hover_fg)),
        )
}
