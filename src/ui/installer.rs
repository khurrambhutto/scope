//! Standalone installer window for an opened .deb or AppImage: preview card,
//! Install, live progress, and Open app / Open Scope when it finishes. It
//! never scans the package list; the main window does that when it opens.

use std::path::PathBuf;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::*;
use gpui_kit::{
    div, linear_color_stop, linear_gradient, px, AnyElement, Context, FontWeight, IntoElement,
    Render, Subscription, Window,
};

use crate::backend::{self, OpKind, OpMsg};
use crate::domain::operations::{OperationPlan, OperationStage, PlanStore};
use crate::domain::package::{InstalledPackage, PackageSource};
use crate::theme;

use super::app_view::CloseDialog;
use super::install_preview::{self, CardDetails};
use super::operation_footer::is_cancelled;
use super::operation_gate::OperationGate;
use super::resize_zones::resize_zones;
use super::title_bar::compact_title_bar;
use super::widgets::{banner, button, progress_value, BannerKind, ButtonStyle, DisabledLook};

enum State {
    Preparing,
    Ready,
    PreviewFailed(String),
    Installing {
        label: String,
        fraction: Option<f32>,
    },
    Installed {
        launcher: Option<PathBuf>,
        launcher_checked: bool,
        launching: bool,
        launch_error: Option<String>,
    },
    InstallFailed {
        message: String,
        cancelled: bool,
    },
}

pub struct InstallerView {
    path: PathBuf,
    opened: InstalledPackage,
    plan: Option<Box<OperationPlan>>,
    state: State,
    plans: PlanStore,
    preview_request: u64,
    apply_request: u64,
    preview_generation: u64,
    _gate_observer: Subscription,
}

impl InstallerView {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        let opened = backend::opened_package(&path);
        let mut view = Self {
            path,
            opened,
            plan: None,
            state: State::Preparing,
            plans: PlanStore::default(),
            preview_request: 0,
            apply_request: 0,
            preview_generation: OperationGate::generation(cx),
            _gate_observer: cx.observe_global::<OperationGate>(|this, cx| {
                // Another window's apply may have changed what this preview
                // simulated; prepare a fresh plan before Install is offered.
                if matches!(this.state, State::Ready)
                    && OperationGate::generation(cx) != this.preview_generation
                {
                    this.start_preview(cx);
                }
                cx.notify();
            }),
        };
        view.start_preview(cx);
        view
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn is_applying(&self) -> bool {
        matches!(self.state, State::Installing { .. })
    }

    fn start_preview(&mut self, cx: &mut Context<Self>) {
        if self.is_applying() {
            return;
        }
        self.preview_request += 1;
        let request = self.preview_request;
        self.preview_generation = OperationGate::generation(cx);
        self.state = State::Preparing;
        self.opened = backend::opened_package(&self.path);
        let (tx, rx) = oneshot::channel::<Result<OperationPlan, String>>();
        backend::spawn_preview(self.plans.clone(), OpKind::Install, self.opened.clone(), tx);
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.preview_request != request || !matches!(this.state, State::Preparing) {
                    return;
                }
                if !matches!(result, Ok(Ok(ref plan)) if !plan.protected) {
                    this.plan = None;
                }
                match result {
                    Ok(Ok(plan)) if plan.protected => {
                        this.state =
                            State::PreviewFailed(plan.protection_reason.unwrap_or_else(|| {
                                "This package is protected and cannot be installed.".into()
                            }));
                    }
                    Ok(Ok(plan)) => {
                        this.plan = Some(Box::new(plan));
                        this.state = State::Ready;
                    }
                    Ok(Err(message)) => this.state = State::PreviewFailed(message),
                    Err(_) => {
                        this.state =
                            State::PreviewFailed("Could not prepare the install preview.".into())
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Ready) {
            return;
        }
        let Some(plan) = self.plan.clone() else {
            return;
        };
        if OperationGate::generation(cx) != self.preview_generation {
            self.start_preview(cx);
            return;
        }
        if !OperationGate::begin_apply(cx) {
            return;
        }
        self.apply_request += 1;
        let request = self.apply_request;
        self.state = State::Installing {
            label: "Checking".into(),
            fraction: None,
        };
        cx.notify();

        let requires_auth = plan.requires_auth;
        let (tx, mut rx) = mpsc::unbounded::<OpMsg>();
        backend::spawn_apply(self.plans.clone(), plan.plan_id.clone(), Vec::new(), tx);
        cx.spawn(async move |this, cx| {
            while let Some(message) = rx.next().await {
                let done = this
                    .update(cx, |this, cx| {
                        if this.apply_request != request {
                            return true;
                        }
                        match message {
                            OpMsg::Stage(OperationStage::Verifying) => {
                                this.set_progress("Checking", None)
                            }
                            OpMsg::Stage(OperationStage::Executing) => this.set_progress(
                                if requires_auth {
                                    "Waiting for permission"
                                } else {
                                    "Installing"
                                },
                                None,
                            ),
                            OpMsg::Progress { label, fraction } => {
                                this.set_progress(&label, fraction)
                            }
                            OpMsg::Log(_) => {}
                            OpMsg::Done(result) => {
                                this.finish(result, cx);
                                return true;
                            }
                        }
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if this.apply_request == request && this.is_applying() {
                    this.finish(
                        crate::domain::operations::OperationResult::failed(
                            "The install ended before Scope received a result.",
                        ),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_progress(&mut self, next: &str, next_fraction: Option<f32>) {
        if let State::Installing { label, fraction } = &mut self.state {
            *label = next.to_string();
            *fraction = next_fraction;
        }
    }

    fn finish(
        &mut self,
        result: crate::domain::operations::OperationResult,
        cx: &mut Context<Self>,
    ) {
        self.preview_generation = OperationGate::finish_apply(cx);
        if !result.success {
            self.state = State::InstallFailed {
                cancelled: is_cancelled(&result),
                message: result.message,
            };
            cx.notify();
            return;
        }
        self.state = State::Installed {
            launcher: None,
            launcher_checked: false,
            launching: false,
            launch_error: None,
        };
        cx.notify();
        let Some(plan) = self.plan.clone() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        backend::spawn_find_installed_launcher(*plan, tx);
        cx.spawn(async move |this, cx| {
            let found = rx.await.ok().flatten();
            this.update(cx, |this, cx| {
                if let State::Installed {
                    launcher,
                    launcher_checked,
                    ..
                } = &mut this.state
                {
                    *launcher = found;
                    *launcher_checked = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Installed {
            launcher: Some(launcher),
            launching,
            launch_error,
            ..
        } = &mut self.state
        else {
            return;
        };
        if *launching {
            return;
        }
        *launching = true;
        *launch_error = None;
        let (tx, rx) = oneshot::channel();
        backend::spawn_launch(launcher.clone(), tx);
        cx.spawn_in(window, async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("The app could not be opened.".into()));
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => window.remove_window(),
                Err(error) => {
                    if let State::Installed {
                        launching,
                        launch_error,
                        ..
                    } = &mut this.state
                    {
                        *launching = false;
                        *launch_error = Some(error);
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        super::windows::open_main(cx);
        if !self.is_applying() {
            window.remove_window();
        }
    }

    fn kind_label(&self) -> &'static str {
        if self.opened.source == PackageSource::Apt {
            "Debian package"
        } else {
            "AppImage"
        }
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        let on = |f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let entity = entity.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
                entity.update(cx, |this, cx| f(this, window, cx)).ok();
            }
        };
        let large = |button: gpui_kit::component::button::Button| {
            button.min_w(px(112.)).h(px(40.)).rounded(px(20.))
        };
        let actions = |children: Vec<AnyElement>| {
            div()
                .flex()
                .justify_end()
                .gap(px(12.))
                .children(children)
                .into_any_element()
        };

        match &self.state {
            State::Preparing => progress_row("Checking package", None),
            State::Ready => {
                let busy = OperationGate::busy(cx);
                actions(vec![large(
                    button(
                        "installer-install",
                        "Install",
                        ButtonStyle::Update,
                        on(|this, _, cx| this.install(cx)),
                    )
                    .disabled_look(busy),
                )
                .into_any_element()])
            }
            State::Installing { label, fraction } => progress_row(label, *fraction),
            State::PreviewFailed(message) => {
                // Nothing to retry when the app is already there; Scope is
                // where it can be found, updated or removed.
                let installed = message.contains("already installed");
                let mut buttons = vec![large(button(
                    "installer-open-scope",
                    "Open Scope",
                    if installed {
                        ButtonStyle::Update
                    } else {
                        ButtonStyle::Neutral
                    },
                    on(Self::open_scope),
                ))
                .into_any_element()];
                if !installed {
                    buttons.push(
                        large(button(
                            "installer-retry",
                            "Try again",
                            ButtonStyle::Update,
                            on(|this, _, cx| this.start_preview(cx)),
                        ))
                        .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .map(|this| {
                        if installed {
                            this.child(status_line(IconName::Check, message.clone()))
                        } else {
                            this.child(banner(message, BannerKind::Error))
                        }
                    })
                    .child(actions(buttons))
                    .into_any_element()
            }
            State::InstallFailed { message, cancelled } => div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .map(|this| {
                    if *cancelled {
                        this.child(status_line(
                            IconName::Close,
                            "Authentication cancelled. Nothing was changed.".into(),
                        ))
                    } else {
                        this.child(banner(message, BannerKind::Error))
                    }
                })
                .child(actions(vec![
                    large(button(
                        "installer-open-scope",
                        "Open Scope",
                        ButtonStyle::Neutral,
                        on(Self::open_scope),
                    ))
                    .into_any_element(),
                    large(button(
                        "installer-retry",
                        if *cancelled { "Install" } else { "Try again" },
                        ButtonStyle::Update,
                        on(|this, _, cx| this.start_preview(cx)),
                    ))
                    .into_any_element(),
                ]))
                .into_any_element(),
            State::Installed {
                launcher,
                launcher_checked,
                launching,
                launch_error,
            } => {
                let title = self
                    .plan
                    .as_ref()
                    .map(|plan| plan.display_name.clone())
                    .unwrap_or_else(|| theme::display_title(&self.opened));
                let mut buttons = vec![large(button(
                    "installer-open-scope",
                    "Open Scope",
                    if launcher.is_some() {
                        ButtonStyle::Neutral
                    } else {
                        ButtonStyle::Update
                    },
                    on(Self::open_scope),
                ))
                .into_any_element()];
                if launcher.is_some() || !launcher_checked {
                    buttons.push(
                        large(
                            button(
                                "installer-open-app",
                                "Open app",
                                ButtonStyle::Update,
                                on(Self::open_app),
                            )
                            .disabled_look(launcher.is_none() || *launching),
                        )
                        .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(status_line(
                        IconName::Check,
                        format!("{title} is installed"),
                    ))
                    .when_some(launch_error.as_ref(), |this, error| {
                        this.child(banner(error, BannerKind::Error))
                    })
                    .child(actions(buttons))
                    .into_any_element()
            }
        }
    }
}

fn progress_row(label: &str, fraction: Option<f32>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(13.))
                .line_height(px(18.))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{label}…")),
                )
                .when_some(fraction, |this, fraction| {
                    this.child(
                        div()
                            .text_color(theme::text_dim())
                            .child(format!("{:.0}%", fraction.clamp(0., 1.) * 100.)),
                    )
                }),
        )
        .child(progress_value("installer-progress", fraction))
        .into_any_element()
}

fn status_line(icon: IconName, text: String) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .text_size(px(14.))
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .child(
            Icon::new(icon)
                .flex_none()
                .mt(px(2.))
                .size(px(16.))
                .text_color(theme::accent_text()),
        )
        .child(div().flex_1().min_w(px(0.)).child(text))
        .into_any_element()
}

impl Render for InstallerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiled = matches!(
            window.window_decorations(),
            gpui_kit::Decorations::Client { tiling } if tiling.is_tiled()
        );
        let floating = !(window.is_maximized() || window.is_fullscreen() || tiled);
        let corner_radius = px(if floating { 12. } else { 0. });

        let pkg = install_preview::card_package(&self.opened, self.plan.as_deref());
        let details: Option<CardDetails> = if matches!(self.state, State::Preparing) {
            None
        } else {
            self.plan.as_deref().and_then(install_preview::details)
        };
        let footer = self.footer(cx);
        let closable = !self.is_applying();

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .rounded(corner_radius)
            .overflow_hidden()
            .bg(linear_gradient(
                180.,
                linear_color_stop(theme::background_top(), 0.),
                linear_color_stop(theme::background_bottom(), 1.),
            ))
            .text_color(theme::text())
            .font_family(theme::FONT_FAMILY)
            .on_action(cx.listener(|this, _: &CloseDialog, window, _cx| {
                if !this.is_applying() {
                    window.remove_window();
                }
            }))
            .child(compact_title_bar(corner_radius, closable))
            .child(
                div()
                    .id("installer-card")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px(px(32.))
                    .pt(px(12.))
                    .pb(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(28.))
                    .child(install_preview::header(&pkg, self.kind_label()))
                    .child(install_preview::content(
                        details.as_ref(),
                        self.opened.size_bytes,
                        matches!(self.state, State::Preparing),
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(32.))
                    .pt(px(16.))
                    .pb(px(28.))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(footer),
            )
            .when(floating, |this| this.children(resize_zones()))
    }
}
