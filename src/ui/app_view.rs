use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::prelude::*;
use gpui_kit::{
    actions, div, linear_color_stop, linear_gradient, list, px, transparent_black, AnyElement, App,
    ClickEvent, Context, Entity, IntoElement, KeyBinding, ListAlignment, ListState, MouseButton,
    Render, Subscription, WeakEntity, Window,
};

use crate::backend::{self, OpKind, OpMsg, ScanUpdate};
use crate::domain::operations::{OperationPlan, OperationStage, PlanStore};
use crate::domain::package::InstalledPackage;
use crate::theme::{self, text, text_faint};

use super::clean::{self, CleanState};
use super::detail::detail_element;
use super::detail_transition::DetailTransition;
use super::dialog::Dialog;
use super::disk::{self, DiskState};
use super::filters::{OpenSelect, SourceFilter, ViewMode};
use super::keyboard::{self, KeyboardNav, RowMove};
use super::operation_controller::OperationController;
use super::operation_footer::{operation_footer, OperationStatus};
use super::operation_gate::OperationGate;
use super::package_list_model::PackageListModel;
use super::resize_zones::resize_zones;
use super::row::row_element;
use super::scan_notices::ScanNotices;
use super::smooth_scroll::SmoothScroll;
use super::title_bar::title_bar;
use super::updater::{updater_banner, UpdaterStatus, UpdaterUi};
use super::widgets::{dismissible_banner, empty_state, loading_state, BannerKind};

actions!(scope, [CloseDialog, Rescan]);

pub fn key_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new("escape", CloseDialog, None),
        KeyBinding::new("ctrl-r", Rescan, None),
        KeyBinding::new("cmd-r", Rescan, None),
    ];
    bindings.extend(keyboard::bindings());
    bindings
}

pub(super) fn act(
    entity: &WeakEntity<ScopeApp>,
    f: impl Fn(&mut ScopeApp, &mut Context<ScopeApp>) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let entity = entity.clone();
    move |_ev, _window, cx| {
        entity.update(cx, &f).ok();
    }
}

pub struct ScopeApp {
    pub(super) search_input: Entity<InputState>,
    _search_change: Subscription,
    pub(super) loading: bool,
    pub(super) refreshing: bool,
    pub(super) error: Option<String>,
    pub(super) scan_notices: ScanNotices,
    pub(super) source_filter: SourceFilter,
    pub(super) view_mode: ViewMode,
    pub(super) show_all: bool,
    pub(super) selected_key: Option<String>,
    detail_transition: DetailTransition,
    pub(super) package_details: super::package_detail_state::PackageDetailState,
    pub(super) open_select: Option<OpenSelect>,
    pub(super) dialog: Option<Dialog>,
    pub(super) operation: OperationController,
    pub(super) gate_generation: u64,
    _gate_observer: Subscription,
    pub(super) operation_status: Option<OperationStatus>,
    pub(super) plans: PlanStore,
    pub(super) updater: UpdaterUi,
    pub(super) updater_busy: bool,
    pub(super) settings_open: bool,
    pub(super) settings_checked: bool,
    pub(super) export: super::export::ExportState,
    pub(super) list_state: ListState,
    smooth_scroll: SmoothScroll,
    pub(super) packages: PackageListModel,
    pub(super) disk: DiskState,
    pub(super) clean: CleanState,
    pub(super) keyboard: KeyboardNav,
    _focus_lost: Subscription,
}

impl ScopeApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list_state = ListState::new(0, ListAlignment::Top, px(1000.));
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search apps or packages"));
        let search_change = cx.subscribe(&search_input, |_this, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        let mut app = Self {
            search_input,
            _search_change: search_change,
            loading: true,
            refreshing: false,
            error: None,
            scan_notices: ScanNotices::default(),
            source_filter: SourceFilter::All,
            view_mode: ViewMode::Uninstall,
            show_all: false,
            selected_key: None,
            detail_transition: DetailTransition::default(),
            package_details: super::package_detail_state::PackageDetailState::default(),
            open_select: None,
            dialog: None,
            operation: OperationController::default(),
            gate_generation: OperationGate::generation(cx),
            _gate_observer: cx.observe_global::<OperationGate>(|this, cx| {
                let generation = OperationGate::generation(cx);
                if generation != this.gate_generation {
                    this.gate_generation = generation;
                    if !this.refreshing {
                        this.start_scan(cx);
                    }
                }
                cx.notify();
            }),
            operation_status: None,
            plans: PlanStore::default(),
            updater: UpdaterUi::default(),
            updater_busy: false,
            settings_open: false,
            settings_checked: false,
            export: Default::default(),
            smooth_scroll: SmoothScroll::new(list_state.clone()),
            list_state,
            packages: PackageListModel::default(),
            disk: DiskState::default(),
            clean: CleanState::default(),
            keyboard: KeyboardNav::new(cx),
            _focus_lost: cx.on_focus_lost(window, |this, window, cx| {
                this.restore_lost_focus(window, cx);
            }),
        };
        app.start_scan(cx);
        app.check_updater(cx);
        app
    }

    pub fn is_applying(&self) -> bool {
        self.operation.is_applying()
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut App) {
        self.search_input
            .update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn start_scan(&mut self, cx: &mut Context<Self>) {
        let request = self.packages.begin_scan();
        self.refreshing = true;
        self.error = None;
        self.open_select = None;
        self.scan_notices.reset();
        let (tx, mut rx) = mpsc::unbounded();
        backend::spawn_scan(self.packages.scan().is_none(), tx);
        cx.spawn(async move |this, cx| loop {
            let update = rx.next().await.unwrap_or_else(|| {
                ScanUpdate::Failed("The scan stopped unexpectedly. Please rescan.".into())
            });
            let keep_listening = this
                .update(cx, |this, cx| {
                    if !this.packages.accepts_scan(request) {
                        return false;
                    }
                    this.loading = false;
                    this.refreshing = matches!(update, ScanUpdate::Inventory(_));
                    this.apply_scan_update(update, cx);
                    cx.notify();
                    this.refreshing
                })
                .unwrap_or(false);
            if !keep_listening {
                return;
            }
        })
        .detach();
    }

    fn apply_scan_update(&mut self, update: ScanUpdate, cx: &mut Context<Self>) {
        let (scan, complete) = match update {
            ScanUpdate::Failed(message) => {
                self.error = Some(message);
                return;
            }
            ScanUpdate::Inventory(scan) => (scan, false),
            ScanUpdate::Complete(scan) => (scan, true),
        };
        let retain_previous = scan.availability.incomplete_inventory
            && scan.packages.is_empty()
            && self
                .packages
                .scan()
                .is_some_and(|old| !old.packages.is_empty());
        self.scan_notices
            .publish(&scan.availability, retain_previous);
        self.close_empty_notices();
        if retain_previous {
            return;
        }
        if complete {
            backend::cache_scan(scan.clone());
        }
        if self.packages.replace(scan, complete) {
            self.reset_rows();
        }
        if !complete {
            self.package_details.clear();
            self.load_package_details(cx);
        }
    }

    pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = mode;
        self.open_select = None;
        match mode {
            ViewMode::Disk => self.ensure_disk_scan(cx),
            ViewMode::Clean => self.ensure_clean_scan(cx),
            ViewMode::Uninstall | ViewMode::Updates => {}
        }
        cx.notify();
    }

    pub(super) fn reveal_row(&self, row: usize) {
        self.smooth_scroll.stop();
        keyboard::reveal_row(&self.list_state, row);
    }

    pub(super) fn toggle_select(&mut self, key: &str, cx: &mut Context<Self>) {
        self.keyboard.row_toggled(key);
        let previous = self.selected_key.clone();
        let next = if previous.as_deref() == Some(key) {
            None
        } else {
            Some(key.to_owned())
        };

        for changed in [previous.as_deref(), next.as_deref()].into_iter().flatten() {
            if let Some(index) = self.packages.position(changed) {
                self.list_state.splice(index..index + 1, 1);
            }
        }
        self.detail_transition
            .select(previous.as_deref(), next.as_deref());
        self.selected_key = next;
        self.load_package_details(cx);
        cx.notify();
    }

    fn sync_entries(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().trim().to_lowercase();
        if self
            .packages
            .filter(query, self.source_filter, self.view_mode, self.show_all)
        {
            self.reset_rows();
        }
    }

    fn reset_rows(&mut self) {
        self.detail_transition.clear();
        self.detail_transition
            .select(None, self.selected_key.as_deref());
        self.list_state.reset(self.packages.len());
    }

    pub(super) fn open_op(&mut self, kind: OpKind, pkg: InstalledPackage, cx: &mut Context<Self>) {
        let Some(request) = self.operation.begin_preview() else {
            return;
        };
        let (tx, rx) = oneshot::channel::<Result<OperationPlan, String>>();
        backend::spawn_preview(self.plans.clone(), kind, pkg.clone(), tx);
        self.dialog = Some(Dialog::Loading {
            kind,
            pkg: pkg.clone(),
        });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            let result = rx.await;
            entity
                .update(cx, |this, cx| {
                    let plan_id = result
                        .as_ref()
                        .ok()
                        .and_then(|result| result.as_ref().ok())
                        .map(|plan| plan.plan_id.clone());
                    if this.operation.accept_preview(request, plan_id) && this.dialog.is_some() {
                        this.dialog = Some(match result {
                            Ok(Ok(plan)) => Dialog::Confirm {
                                kind,
                                pkg,
                                selected_cleanup: plan.cleanup.default_selection(),
                                plan: Box::new(plan),
                            },
                            Ok(Err(message)) => Dialog::Failed { kind, pkg, message },
                            Err(_) => Dialog::Failed {
                                kind,
                                pkg,
                                message: "Could not prepare the operation plan.".to_string(),
                            },
                        });
                    }
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn open_op_by_key(&mut self, kind: OpKind, key: &str, cx: &mut Context<Self>) {
        let Some(pkg) = self.packages.iter().find(|p| p.key == key).cloned() else {
            return;
        };
        self.open_op(kind, pkg, cx);
    }

    pub(super) fn open_jetbrains_toolbox(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        backend::spawn_open_jetbrains_toolbox(tx);
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if let Err(message) = result.unwrap_or_else(|_| {
                    Err("Could not open JetBrains Toolbox. Please try again.".to_string())
                }) {
                    this.error = Some(message);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn set_cleanup_item(&mut self, id: &str, checked: bool, cx: &mut Context<Self>) {
        if let Some(Dialog::Confirm {
            selected_cleanup,
            plan,
            ..
        }) = self.dialog.as_mut()
        {
            if plan
                .cleanup
                .items
                .iter()
                .any(|item| item.id == id && item.selectable())
            {
                selected_cleanup.retain(|selected| selected != id);
                if checked {
                    selected_cleanup.push(id.to_string());
                }
                cx.notify();
            }
        }
    }

    pub(super) fn keep_app_data(&mut self, keep: bool, cx: &mut Context<Self>) {
        if let Some(Dialog::Confirm {
            selected_cleanup,
            plan,
            ..
        }) = self.dialog.as_mut()
        {
            *selected_cleanup = if keep {
                Vec::new()
            } else {
                plan.cleanup
                    .items
                    .iter()
                    .filter(|item| item.selectable())
                    .map(|item| item.id.clone())
                    .collect()
            };
            cx.notify();
        }
    }

    pub(super) fn confirm_op(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Confirm {
            kind,
            pkg,
            plan,
            selected_cleanup,
        }) = self.dialog.as_ref()
        else {
            return;
        };
        let kind = *kind;
        let selected_cleanup = selected_cleanup.clone();
        let pkg = pkg.clone();
        let plan = plan.clone();
        if OperationGate::busy(cx) {
            return;
        }
        let Some(request) = self.operation.begin_apply(&plan.plan_id, self.updater_busy) else {
            return;
        };
        OperationGate::begin_apply(cx);
        self.dialog = None;
        self.operation_status = Some(OperationStatus::Running {
            kind,
            pkg: pkg.clone(),
            requires_auth: plan.requires_auth,
            stage: OperationStage::Verifying,
            elapsed: 0,
        });
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded::<OpMsg>();
        backend::spawn_apply(
            self.plans.clone(),
            plan.plan_id.clone(),
            selected_cleanup,
            tx,
        );

        let entity = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            while let Some(message) = rx.next().await {
                entity
                    .update(cx, |this, cx| {
                        if !this.operation.accepts_apply(request) {
                            return;
                        }
                        match message {
                            OpMsg::Stage(stage) => {
                                if let Some(OperationStatus::Running { stage: current, .. }) =
                                    &mut this.operation_status
                                {
                                    *current = stage;
                                }
                                cx.notify();
                            }
                            OpMsg::Log(_) | OpMsg::Progress { .. } => {}
                            OpMsg::Done(result) => {
                                let Some(result) = this.operation.finish_apply(request, result)
                                else {
                                    return;
                                };
                                this.operation_status = Some(OperationStatus::Done {
                                    kind,
                                    pkg: pkg.clone(),
                                    result,
                                });
                                this.gate_generation = OperationGate::finish_apply(cx);
                                cx.notify();
                                this.start_scan(cx);
                            }
                        }
                    })
                    .ok();
            }
            entity
                .update(cx, |this, cx| {
                    let Some(result) = this.operation.fail_apply(request) else {
                        return;
                    };
                    this.operation_status = Some(OperationStatus::Done {
                        kind,
                        pkg: pkg.clone(),
                        result,
                    });
                    this.gate_generation = OperationGate::finish_apply(cx);
                    cx.notify();
                    this.start_scan(cx);
                })
                .ok();
        })
        .detach();

        let entity = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let running = entity
                .update(cx, |this, cx| {
                    if !this.operation.accepts_apply(request) {
                        return false;
                    }
                    if let Some(OperationStatus::Running { elapsed, .. }) =
                        &mut this.operation_status
                    {
                        *elapsed += 1;
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if !running {
                break;
            }
        })
        .detach();
    }

    pub(super) fn close_dialog(&mut self, cx: &mut Context<Self>) {
        if !self.operation.is_applying() {
            self.operation.cancel_preview();
        }
        self.dialog = None;
        self.clean.confirm = None;
        self.settings_open = false;
        self.updater.confirming = false;
        cx.notify();
    }

    fn revert_settings_check_label_later(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            this.update(cx, |this, cx| {
                if matches!(this.updater.status, UpdaterStatus::UpToDate) {
                    this.settings_checked = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn check_updater(&mut self, cx: &mut Context<Self>) {
        if self.updater_busy || matches!(self.updater.status, UpdaterStatus::Checking) {
            return;
        }
        self.updater.confirming = false;
        self.updater.status = UpdaterStatus::Checking;
        cx.notify();
        let (tx, rx) =
            oneshot::channel::<Result<Option<crate::domain::updater::UpdateCheck>, String>>();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1000));
            backend::spawn_updater_check(tx);
        });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            let result = rx.await;
            entity
                .update(cx, |this, cx| {
                    match result {
                        Ok(Ok(Some(check))) => {
                            this.updater.status = UpdaterStatus::Available(check)
                        }
                        Ok(Ok(None)) => this.updater.status = UpdaterStatus::UpToDate,
                        Ok(Err(message)) => {
                            this.updater.status = UpdaterStatus::CheckFailed { message }
                        }
                        Err(_) => {
                            this.updater.status = UpdaterStatus::CheckFailed {
                                message: "Update check stopped. Please try again.".into(),
                            }
                        }
                    }
                    if this.settings_checked
                        && matches!(this.updater.status, UpdaterStatus::UpToDate)
                    {
                        this.revert_settings_check_label_later(cx);
                    }
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn dismiss_updater(&mut self, cx: &mut Context<Self>) {
        self.updater.status = UpdaterStatus::Dismissed;
        cx.notify();
    }

    pub(super) fn start_update(&mut self, cx: &mut Context<Self>) {
        if !self.operation.can_start_updater(self.updater_busy) || OperationGate::busy(cx) {
            return;
        }
        let Some(check) = self.updater.begin_install() else {
            return;
        };
        self.updater_busy = true;
        OperationGate::set_updater_busy(true, cx);
        cx.notify();
        let (tx, mut rx) = mpsc::unbounded::<OpMsg>();
        backend::spawn_updater_install(check, tx);
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            while let Some(message) = rx.next().await {
                entity
                    .update(cx, |this, cx| match message {
                        OpMsg::Stage(_) | OpMsg::Progress { .. } => {
                            cx.notify();
                        }
                        OpMsg::Log(line) => {
                            this.updater.push_line(line);
                            cx.notify();
                        }
                        OpMsg::Done(result) => {
                            this.updater_busy = false;
                            OperationGate::set_updater_busy(false, cx);
                            this.updater.finish(result);
                            cx.notify();
                        }
                    })
                    .ok();
            }
            entity
                .update(cx, |this, cx| {
                    this.updater_busy = false;
                    OperationGate::set_updater_busy(false, cx);
                    if this.updater.fail_install_stream() {
                        cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    fn banner_stack(&self, entity: &WeakEntity<ScopeApp>) -> Vec<AnyElement> {
        let mut banners: Vec<AnyElement> = Vec::new();
        if self.updater.show_banner() {
            let busy = self.updater_busy;
            banners.push(updater_banner(
                &self.updater,
                !busy,
                act(entity, |this, cx| this.request_self_update(cx)),
                act(entity, |this, cx| this.dismiss_updater(cx)),
            ));
        }
        if let Some(error) = &self.error {
            banners.push(
                div()
                    .mx(px(32.))
                    .mt(px(10.))
                    .child(dismissible_banner(
                        "scan-error-dismiss".into(),
                        error,
                        BannerKind::Error,
                        act(entity, |this, cx| {
                            this.error = None;
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }
        banners
    }

    fn list_element(
        &self,
        list_entity: &Entity<ScopeApp>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        if self.loading && self.packages.is_empty() {
            loading_state(cx).into_any_element()
        } else if self.packages.is_empty() {
            let has_query = !self.search_input.read(cx).value().is_empty();
            let entity = list_entity.downgrade();
            let clear = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                entity
                    .update(cx, |this, cx| {
                        this.search_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        cx.notify();
                    })
                    .ok();
            };
            empty_state(has_query.then_some(clear)).into_any_element()
        } else {
            let state = self.list_state.clone();
            let list_entity = list_entity.clone();
            let outlined = self.outlined_row(window);
            let list_el = list(state, move |index, _window, cx| {
                let this = list_entity.read(cx);
                match this.packages.get(index) {
                    Some(pkg) => {
                        let selected = this.selected_key.as_deref() == Some(pkg.key.as_str());
                        let expanded = selected || this.detail_transition.visible(&pkg.key);
                        let mut column = div().flex().flex_col().w_full().when(expanded, |this| {
                            this.my(px(2.))
                                .rounded(px(12.))
                                .overflow_hidden()
                                .bg(theme::detail_surface())
                                .border_1()
                                .border_color(if outlined == Some(index) {
                                    theme::border_hover()
                                } else {
                                    transparent_black()
                                })
                        });
                        column = column.child(row_element(
                            &list_entity.downgrade(),
                            pkg,
                            super::row::RowState {
                                selected: expanded,
                                action_focusable: selected,
                                view_mode: this.view_mode,
                                operation_busy: this.operation.is_applying()
                                    || OperationGate::busy(cx),
                                index,
                                outlined: outlined == Some(index),
                                hover: !this.smooth_scroll.is_scrolling(),
                                package_details: this.package_details.get(pkg),
                                measured_size: this.package_details.measured_size(pkg),
                            },
                        ));
                        if expanded {
                            column = column.child(this.detail_transition.wrap(
                                &pkg.key,
                                detail_element(pkg, this.package_details.get(pkg)),
                            ));
                        }
                        column.into_any_element()
                    }
                    None => div().into_any_element(),
                }
            })
            .size_full();
            div()
                .relative()
                .size_full()
                .key_context(keyboard::LIST_CONTEXT)
                .track_focus(&self.keyboard.list)
                // Clicking a row leaves focus where it was, such as in the search field.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(self.smooth_scroll.layer())
                .child(
                    self.detail_transition
                        .layer(self.list_state.clone(), &self.packages),
                )
                .child(list_el)
                .child(Scrollbar::vertical(&self.list_state).styles(|styles| {
                    styles
                        .track(|track| track.bg(transparent_black()).width(px(10.)))
                        .thumb(|thumb| {
                            thumb
                                .bg(theme::border_hover())
                                .width(px(6.))
                                .inset(px(2.))
                                .radius(px(3.))
                                .min_length(px(36.))
                        })
                        .thumb_hover(|thumb| thumb.bg(theme::text_faint()))
                        .thumb_active(|thumb| thumb.bg(theme::text_faint()))
                }))
                .into_any_element()
        }
    }
}

impl Render for ScopeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_entries(cx);
        self.sync_overlay_focus(window, cx);
        self.sync_row_focus(window, cx);
        let tiled = matches!(
            window.window_decorations(),
            gpui_kit::Decorations::Client { tiling } if tiling.is_tiled()
        );
        let floating = !(window.is_maximized() || window.is_fullscreen() || tiled);
        let corner_radius = px(if floating { 12. } else { 0. });
        let entity = cx.entity().downgrade();
        let list_entity = cx.entity();
        let list_element = self.list_element(&list_entity, window, cx);

        let banner_children = self.banner_stack(&entity);

        let page = match self.view_mode {
            ViewMode::Disk => Some(disk::page(&mut self.disk, &entity, corner_radius, window)),
            ViewMode::Clean => {
                let busy = self.operation.is_applying() || OperationGate::busy(cx);
                Some(clean::page(&self.clean, &entity, busy))
            }
            ViewMode::Uninstall | ViewMode::Updates => None,
        };
        let app_list = page.is_none();

        let operation_footer = self
            .operation_status
            .as_ref()
            .map(|status| operation_footer(&entity, status));

        let dialog_el: Option<AnyElement> = if self.dialog.is_some() {
            Some(self.dialog_element(&entity, corner_radius))
        } else if let Some(plan) = &self.clean.confirm {
            Some(clean::confirmation(plan, &entity, corner_radius))
        } else if self.settings_open {
            Some(self.settings_element(&entity, corner_radius))
        } else {
            None
        };

        let dropdown_backdrop: Option<AnyElement> = self.open_select.map(|_| {
            div()
                .id("dropdown-backdrop")
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .left_0()
                .occlude()
                .on_click(act(&entity, |this, cx| {
                    this.open_select = None;
                    cx.notify();
                }))
                .into_any_element()
        });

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
            .text_color(text())
            .font_family(theme::FONT_FAMILY)
            .on_action(cx.listener(|this, _: &CloseDialog, window, cx| {
                if this.dialog.is_some() || this.settings_open || this.clean.confirm.is_some() {
                    this.close_dialog(cx);
                } else if this.open_select.is_some() {
                    this.open_select = None;
                    cx.notify();
                } else if this.view_mode == ViewMode::Disk {
                    this.disk_escape(cx);
                } else if this.view_mode == ViewMode::Clean {
                    this.clean_escape(cx);
                } else {
                    this.search_input.update(cx, |input, cx| {
                        if !input.value().is_empty() {
                            input.set_value("", window, cx);
                        }
                    });
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|this, _: &Rescan, _window, cx| match this.view_mode {
                    ViewMode::Disk => this.restart_disk_scan(cx),
                    ViewMode::Clean if this.operation.is_applying() => {}
                    ViewMode::Clean => this.restart_clean_scan(cx),
                    _ if this.refreshing => {}
                    _ => this.start_scan(cx),
                }),
            )
            .on_action(cx.listener(|this, _: &keyboard::FocusNext, window, cx| {
                this.move_focus(true, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &keyboard::FocusPrevious, window, cx| {
                    this.move_focus(false, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &keyboard::NextRow, window, cx| {
                this.move_row(RowMove::Next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &keyboard::PreviousRow, window, cx| {
                this.move_row(RowMove::Previous, window, cx);
            }))
            .on_action(cx.listener(|this, _: &keyboard::FirstRow, window, cx| {
                this.move_row(RowMove::First, window, cx);
            }))
            .on_action(cx.listener(|this, _: &keyboard::LastRow, window, cx| {
                this.move_row(RowMove::Last, window, cx);
            }))
            .on_action(cx.listener(|this, _: &keyboard::ToggleRow, window, cx| {
                this.toggle_active_row(window, cx);
            }))
            .child(title_bar(
                self.view_navigation(window.viewport_size().width < px(840.), cx),
                corner_radius,
                act(&entity, |this, cx| this.open_settings(cx)),
                !self.operation.is_applying(),
            ))
            .when(app_list, |this| this.child(self.filters(cx)))
            .children(banner_children)
            .when_some(page, |this, page| this.child(page))
            .when(app_list, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.))
                        .pl(px(32.))
                        .pr(px(16.))
                        .pb(px(16.))
                        .child(list_element),
                )
            })
            .when_some(operation_footer, |this, status| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(32.))
                        .pb(px(16.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(text_faint())
                        .child(status),
                )
            })
            .when_some(dropdown_backdrop, |this, backdrop| this.child(backdrop))
            .when_some(dialog_el, |this, dialog| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .track_focus(&self.keyboard.modal)
                        .child(dialog),
                )
            })
            .when(floating, |this| this.children(resize_zones()))
    }
}
