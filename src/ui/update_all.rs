//! Update all: one review of fresh per-package update previews, then a queue
//! that applies each stored plan in order through the normal apply path.
//!
//! The queue holds the window's apply slot and the process-wide gate from the
//! first item to the last, so no other window or self-update can interleave,
//! and the main window rescans once when the queue finishes.

use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui_kit::prelude::*;
use gpui_kit::{div, px, AnyElement, Context, FontWeight, Pixels, WeakEntity};

use crate::backend::{self, OpKind};
use crate::domain::listing;
use crate::domain::operations::{OperationPlan, OperationResult, OperationStage, PlanStore};
use crate::domain::package::{InstalledPackage, PackageSource};
use crate::theme;

use super::app_view::{act, ScopeApp};
use super::dialog::{review_modal_shell, Dialog};
use super::operation_controller::STREAM_ENDED;
use super::operation_footer::{is_cancelled, OperationStatus};
use super::operation_gate::OperationGate;
use super::widgets::{button, dialog_actions, ButtonStyle, DisabledLook};

/// A stored plan this close to expiry is previewed again before its turn,
/// leaving room for the apply's own verification.
const APPLY_MARGIN: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(super) enum ReviewItem {
    Preparing,
    Ready(Box<OperationPlan>),
    Skipped(String),
}

#[derive(Clone)]
pub(super) struct UpdateAllReview {
    request: u64,
    packages: Vec<InstalledPackage>,
    items: Vec<ReviewItem>,
}

impl UpdateAllReview {
    fn new(request: u64, packages: Vec<InstalledPackage>) -> Self {
        let items = vec![ReviewItem::Preparing; packages.len()];
        Self {
            request,
            packages,
            items,
        }
    }

    fn accept(&mut self, index: usize, result: Result<OperationPlan, String>) {
        let Some(item) = self.items.get_mut(index) else {
            return;
        };
        *item = match result {
            Ok(plan) if plan.protected => ReviewItem::Skipped(protection_reason(&plan)),
            Ok(plan) => ReviewItem::Ready(Box::new(plan)),
            Err(message) => ReviewItem::Skipped(message),
        };
    }

    fn fail_unfinished(&mut self) {
        for item in &mut self.items {
            if matches!(item, ReviewItem::Preparing) {
                *item = ReviewItem::Skipped("Could not prepare the update preview.".into());
            }
        }
    }

    fn preparing(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item, ReviewItem::Preparing))
    }

    /// Apps the confirm button would update once every preview settles.
    fn pending(&self) -> usize {
        self.items
            .iter()
            .filter(|item| !matches!(item, ReviewItem::Skipped(_)))
            .count()
    }

    fn into_ready(self) -> Vec<(InstalledPackage, OperationPlan)> {
        self.packages
            .into_iter()
            .zip(self.items)
            .filter_map(|(pkg, item)| match item {
                ReviewItem::Ready(plan) => Some((pkg, *plan)),
                _ => None,
            })
            .collect()
    }
}

fn protection_reason(plan: &OperationPlan) -> String {
    plan.protection_reason
        .clone()
        .unwrap_or_else(|| "This package is protected and cannot be changed.".into())
}

struct Queued {
    pkg: InstalledPackage,
    plan: OperationPlan,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Apply { index: usize, plan_id: String },
    Refresh(usize),
    Finished,
}

pub(super) struct UpdateQueue {
    request: u64,
    items: Vec<Queued>,
    next: usize,
    running: Option<usize>,
    apt_changed: bool,
    cancelled: bool,
    updated: usize,
    problems: Vec<(String, String)>,
}

impl UpdateQueue {
    fn new(request: u64, items: Vec<(InstalledPackage, OperationPlan)>) -> Self {
        Self {
            request,
            items: items
                .into_iter()
                .map(|(pkg, plan)| Queued { pkg, plan })
                .collect(),
            next: 0,
            running: None,
            apt_changed: false,
            cancelled: false,
            updated: 0,
            problems: Vec::new(),
        }
    }

    fn is_running(&self, request: u64, index: usize) -> bool {
        self.request == request && self.running == Some(index)
    }

    /// Starts the next item. Its stored plan applies as is unless it is about
    /// to expire, or an earlier APT apply may have changed the transaction
    /// its simulation fingerprint describes; those get a fresh preview first.
    fn next_step(&mut self, plans: &PlanStore) -> Step {
        if self.cancelled || self.next >= self.items.len() {
            self.running = None;
            return Step::Finished;
        }
        let index = self.next;
        self.running = Some(index);
        let plan = &self.items[index].plan;
        let expiring = plans
            .remaining(&plan.plan_id)
            .is_none_or(|left| left < APPLY_MARGIN);
        if expiring || (self.apt_changed && plan.target.source() == PackageSource::Apt) {
            Step::Refresh(index)
        } else {
            Step::Apply {
                index,
                plan_id: plan.plan_id.clone(),
            }
        }
    }

    /// Accepts a fresh preview only when it shows the same versions the
    /// review displayed; otherwise the item is skipped and reported.
    fn accept_refresh(
        &mut self,
        index: usize,
        result: Result<OperationPlan, String>,
    ) -> Option<String> {
        let shown = &self.items[index].plan;
        let reason = match result {
            Err(message) => message,
            Ok(plan) if plan.protected => protection_reason(&plan),
            Ok(plan) if plan.current_version != shown.current_version => {
                "Changed since the preview".into()
            }
            Ok(plan) if plan.target_version != shown.target_version => {
                format!("Available version changed to {}", plan.target_version)
            }
            Ok(plan) => {
                let plan_id = plan.plan_id.clone();
                self.items[index].plan = plan;
                return Some(plan_id);
            }
        };
        self.problem(index, reason);
        self.running = None;
        self.next = index + 1;
        None
    }

    fn record(&mut self, index: usize, result: &OperationResult) {
        self.running = None;
        self.next = index + 1;
        if self.items[index].plan.target.source() == PackageSource::Apt {
            self.apt_changed = true;
        }
        if result.success {
            self.updated += 1;
        } else if is_cancelled(result) {
            self.cancelled = true;
            self.problem(index, "Authentication cancelled".into());
        } else {
            let reason = result
                .message
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("Update failed")
                .to_string();
            self.problem(index, reason);
        }
    }

    fn problem(&mut self, index: usize, reason: String) {
        self.problems
            .push((theme::display_title(&self.items[index].pkg), reason));
    }

    fn summary(&self) -> QueueSummary {
        let mut problems = self.problems.clone();
        problems.extend(
            self.items[self.next.min(self.items.len())..]
                .iter()
                .map(|item| (theme::display_title(&item.pkg), "Not updated".to_string())),
        );
        QueueSummary {
            updated: self.updated,
            total: self.items.len(),
            problems,
        }
    }
}

pub(super) struct QueueSummary {
    pub updated: usize,
    pub total: usize,
    pub problems: Vec<(String, String)>,
}

impl QueueSummary {
    pub fn heading(&self) -> String {
        if self.problems.is_empty() {
            format!("Updated {}", apps(self.updated))
        } else if self.updated == 0 {
            "No apps were updated".into()
        } else {
            format!("Updated {} of {}", self.updated, apps(self.total))
        }
    }
}

fn apps(count: usize) -> String {
    format!("{count} app{}", if count == 1 { "" } else { "s" })
}

impl ScopeApp {
    pub(super) fn can_update_all(&self) -> bool {
        self.packages.iter().any(listing::can_update)
    }

    /// Shown in the Updates view while a visible row has a supported update.
    pub(super) fn update_all_button(
        &self,
        entity: &WeakEntity<ScopeApp>,
        cx: &gpui_kit::App,
    ) -> Option<AnyElement> {
        if self.view_mode != super::filters::ViewMode::Updates || !self.can_update_all() {
            return None;
        }
        let busy = self.operation.is_applying() || OperationGate::busy(cx) || self.updater_busy;
        Some(
            button(
                "update-all",
                "Update all",
                ButtonStyle::Update,
                act(entity, |this, cx| this.open_update_all(cx)),
            )
            .disabled_look(busy)
            .into_any_element(),
        )
    }

    pub(super) fn open_update_all(&mut self, cx: &mut Context<Self>) {
        let packages: Vec<_> = self
            .packages
            .iter()
            .filter(|pkg| listing::can_update(pkg))
            .cloned()
            .collect();
        if packages.is_empty() || OperationGate::busy(cx) {
            return;
        }
        let Some(request) = self.operation.begin_preview() else {
            return;
        };
        let (tx, mut rx) = mpsc::unbounded();
        backend::spawn_update_previews(self.plans.clone(), packages.clone(), tx);
        self.open_select = None;
        self.dialog = Some(Dialog::UpdateAll(Box::new(UpdateAllReview::new(
            request, packages,
        ))));
        cx.notify();
        cx.spawn(async move |this, cx| {
            while let Some((index, result)) = rx.next().await {
                let open = this
                    .update(cx, |this, cx| {
                        let Some(review) = this.open_review(request) else {
                            return false;
                        };
                        review.accept(index, result);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !open {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if let Some(review) = this.open_review(request) {
                    review.fail_unfinished();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_review(&mut self, request: u64) -> Option<&mut UpdateAllReview> {
        if !self.operation.is_previewing(request) {
            return None;
        }
        match &mut self.dialog {
            Some(Dialog::UpdateAll(review)) if review.request == request => Some(review),
            _ => None,
        }
    }

    pub(super) fn confirm_update_all(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::UpdateAll(review)) = &self.dialog else {
            return;
        };
        if review.preparing() || review.pending() == 0 || OperationGate::busy(cx) {
            return;
        }
        let Some(request) = self
            .operation
            .begin_queue(review.request, self.updater_busy)
        else {
            return;
        };
        if !OperationGate::begin_apply(cx) {
            self.operation.finish_queue(request);
            return;
        }
        let Some(Dialog::UpdateAll(review)) = self.dialog.take() else {
            return;
        };
        self.update_queue = Some(UpdateQueue::new(request, review.into_ready()));
        self.advance_update_queue(cx);
        self.tick_elapsed(request, cx);
    }

    fn advance_update_queue(&mut self, cx: &mut Context<Self>) {
        let Some(queue) = self.update_queue.as_mut() else {
            return;
        };
        let request = queue.request;
        let step = queue.next_step(&self.plans);
        let index = match &step {
            Step::Finished => return self.finish_update_queue(cx),
            Step::Apply { index, .. } | Step::Refresh(index) => *index,
        };
        let total = queue.items.len();
        let item = &queue.items[index];
        let pkg = item.pkg.clone();
        self.operation_status = Some(OperationStatus::Running {
            kind: OpKind::Update,
            pkg: pkg.clone(),
            requires_auth: item.plan.requires_auth,
            stage: OperationStage::Verifying,
            elapsed: 0,
            queue: Some((index + 1, total)),
        });
        cx.notify();
        match step {
            Step::Apply { plan_id, .. } => self.apply_queued(request, index, plan_id, cx),
            Step::Refresh(_) => {
                let (tx, rx) = oneshot::channel();
                backend::spawn_preview(self.plans.clone(), OpKind::Update, pkg, tx);
                cx.spawn(async move |this, cx| {
                    let result = rx
                        .await
                        .unwrap_or_else(|_| Err("Could not prepare the update preview.".into()));
                    this.update(cx, |this, cx| {
                        let Some(queue) = this.update_queue.as_mut() else {
                            return;
                        };
                        if !queue.is_running(request, index) {
                            return;
                        }
                        match queue.accept_refresh(index, result) {
                            Some(plan_id) => this.apply_queued(request, index, plan_id, cx),
                            None => this.advance_update_queue(cx),
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Step::Finished => {}
        }
    }

    fn apply_queued(
        &mut self,
        request: u64,
        index: usize,
        plan_id: String,
        cx: &mut Context<Self>,
    ) {
        self.stream_apply(request, plan_id, Vec::new(), cx, move |this, result, cx| {
            let Some(queue) = this.update_queue.as_mut() else {
                return;
            };
            if !queue.is_running(request, index) {
                return;
            }
            let result = result.unwrap_or_else(|| OperationResult::failed(STREAM_ENDED));
            queue.record(index, &result);
            this.advance_update_queue(cx);
        });
    }

    fn finish_update_queue(&mut self, cx: &mut Context<Self>) {
        let Some(queue) = self.update_queue.take() else {
            return;
        };
        if !self.operation.finish_queue(queue.request) {
            return;
        }
        self.operation_status = Some(OperationStatus::QueueDone(queue.summary()));
        self.gate_generation = OperationGate::finish_apply(cx);
        cx.notify();
        self.start_scan(cx);
    }
}

pub(super) fn review_element(
    entity: &WeakEntity<ScopeApp>,
    review: &UpdateAllReview,
    corner_radius: Pixels,
) -> AnyElement {
    let pending = review.pending();
    let preparing = review.preparing();
    let mut actions = vec![button(
        "update-all-cancel",
        if pending == 0 && !preparing {
            "Close"
        } else {
            "Cancel"
        },
        ButtonStyle::Neutral,
        act(entity, |this, cx| this.close_dialog(cx)),
    )
    .into_any_element()];
    if pending > 0 {
        actions.push(
            button(
                "update-all-confirm",
                format!("Update {}", apps(pending)),
                ButtonStyle::Update,
                act(entity, |this, cx| this.confirm_update_all(cx)),
            )
            .loading(preparing)
            .disabled_look(preparing)
            .into_any_element(),
        );
    }
    let body = div()
        .p(px(20.))
        .flex()
        .flex_col()
        .min_h(px(0.))
        .flex_1()
        .child(
            div()
                .id("update-all-content")
                .min_h(px(0.))
                .flex_1()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(
                    review
                        .packages
                        .iter()
                        .zip(&review.items)
                        .map(|(pkg, item)| review_row(pkg, item)),
                ),
        )
        .child(dialog_actions(actions))
        .into_any_element();
    review_modal_shell("Update all".into(), body, entity, corner_radius)
}

/// One app's compact update metadata: package, Flatpak scope, current and
/// target version, and size, as in the single update confirmation.
fn review_row(pkg: &InstalledPackage, item: &ReviewItem) -> AnyElement {
    let (package, scope, current, target) = match item {
        ReviewItem::Ready(plan) => (
            super::dialog::confirmation_package(pkg, plan.target.id()),
            plan.target.install_scope(),
            plan.current_version.clone(),
            plan.target_version.clone(),
        ),
        _ => (
            super::dialog::confirmation_package(pkg, &pkg.package_id),
            pkg.install_scope,
            pkg.version.clone(),
            pkg.update_version.clone().unwrap_or_default(),
        ),
    };
    let package = if pkg.source == PackageSource::AppImage {
        std::path::Path::new(&package)
            .file_name()
            .map_or(package.clone(), |name| name.to_string_lossy().into_owned())
    } else {
        package
    };
    let mut meta = vec![package];
    meta.extend(scope.map(|scope| scope.id().to_string()));
    meta.push(format!(
        "{} → {}",
        if current.is_empty() { "—" } else { &current },
        if target.is_empty() { "latest" } else { &target }
    ));
    let detail = match item {
        ReviewItem::Skipped(message) => div()
            .text_color(theme::accent_text())
            .child(message.clone()),
        ReviewItem::Preparing => div()
            .text_color(theme::text_faint())
            .child(meta.join(" · ")),
        ReviewItem::Ready(_) => div().text_color(theme::text_dim()).child(meta.join(" · ")),
    };
    div()
        .flex()
        .items_start()
        .gap(px(theme::DETAIL_ROW_GAP))
        .py(px(theme::DETAIL_ROW_PADDING))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(theme::display_title(pkg)),
                )
                .child(detail.text_size(px(12.)).line_height(px(16.))),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(theme::text_dim())
                .when(pkg.size_bytes > 0, |size| {
                    size.child(theme::format_size(pkg.size_bytes))
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::operations::{AuthMethod, Operation, OperationTarget, PLAN_TTL};

    fn package(source: PackageSource, id: &str) -> InstalledPackage {
        let mut pkg = InstalledPackage::new(source, id);
        pkg.name = id.into();
        pkg.version = "1".into();
        pkg.update_version = Some("2".into());
        pkg.has_update = true;
        pkg
    }

    fn plan(pkg: &InstalledPackage, target_version: &str) -> OperationPlan {
        let target = match pkg.source {
            PackageSource::Apt => OperationTarget::Apt {
                package_id: pkg.package_id.clone(),
            },
            _ => OperationTarget::Snap {
                package_id: pkg.package_id.clone(),
            },
        };
        OperationPlan {
            plan_id: crate::domain::operations::new_plan_id(),
            operation: Operation::Update,
            target,
            display_name: pkg.name.clone(),
            current_version: pkg.version.clone(),
            target_version: target_version.into(),
            requires_auth: true,
            auth_method: AuthMethod::Pkexec,
            protected: false,
            protection_reason: None,
            steps: Vec::new(),
            created_at_ms: 0,
            apt_transaction_fingerprint: None,
            snap_details: None,
            cleanup: Default::default(),
        }
    }

    fn issued(
        plans: &PlanStore,
        source: PackageSource,
        id: &str,
    ) -> (InstalledPackage, OperationPlan) {
        let pkg = package(source, id);
        let plan = plan(&pkg, "2");
        plans.issue(plan.clone());
        (pkg, plan)
    }

    fn result(success: bool, exit_code: i32, message: &str) -> OperationResult {
        OperationResult {
            success,
            exit_code: Some(exit_code),
            ..OperationResult::failed(message)
        }
    }

    #[test]
    fn applies_stored_plans_in_order_and_continues_after_a_failure() {
        let plans = PlanStore::default();
        let first = issued(&plans, PackageSource::Snap, "firefox");
        let second = issued(&plans, PackageSource::Snap, "gimp");
        let mut queue = UpdateQueue::new(7, vec![first.clone(), second.clone()]);

        assert_eq!(
            queue.next_step(&plans),
            Step::Apply {
                index: 0,
                plan_id: first.1.plan_id
            }
        );
        assert!(queue.is_running(7, 0));
        assert!(!queue.is_running(8, 0));
        queue.record(
            0,
            &result(false, 1, "error: snap \"firefox\" has running apps\nmore"),
        );
        assert_eq!(
            queue.next_step(&plans),
            Step::Apply {
                index: 1,
                plan_id: second.1.plan_id
            }
        );
        queue.record(1, &result(true, 0, ""));
        assert_eq!(queue.next_step(&plans), Step::Finished);

        let summary = queue.summary();
        assert_eq!(summary.updated, 1);
        assert_eq!(
            summary.problems,
            [(
                "firefox".to_string(),
                "error: snap \"firefox\" has running apps".to_string()
            )]
        );
        assert_eq!(summary.heading(), "Updated 1 of 2 apps");
    }

    #[test]
    fn cancelled_authentication_stops_the_rest_of_the_queue() {
        let plans = PlanStore::default();
        let items = vec![
            issued(&plans, PackageSource::Snap, "firefox"),
            issued(&plans, PackageSource::Snap, "gimp"),
            issued(&plans, PackageSource::Snap, "vlc"),
        ];
        let mut queue = UpdateQueue::new(1, items);
        queue.next_step(&plans);
        queue.record(
            0,
            &result(false, 126, "Authentication dismissed by the user."),
        );

        assert_eq!(queue.next_step(&plans), Step::Finished);
        let summary = queue.summary();
        assert_eq!(summary.updated, 0);
        assert_eq!(
            summary.problems,
            [
                (
                    "firefox".to_string(),
                    "Authentication cancelled".to_string()
                ),
                ("gimp".to_string(), "Not updated".to_string()),
                ("vlc".to_string(), "Not updated".to_string()),
            ]
        );
        assert_eq!(summary.heading(), "No apps were updated");
    }

    #[test]
    fn an_expired_plan_is_previewed_again_and_kept_only_at_the_shown_version() {
        let plans = PlanStore::default();
        let pkg = package(PackageSource::Snap, "firefox");
        let expired = plan(&pkg, "2");
        let other = package(PackageSource::Snap, "gimp");
        let other_plan = plan(&other, "2");
        let mut queue = UpdateQueue::new(1, vec![(pkg.clone(), expired), (other, other_plan)]);

        assert_eq!(queue.next_step(&plans), Step::Refresh(0));
        let fresh = plan(&pkg, "2");
        assert_eq!(
            queue.accept_refresh(0, Ok(fresh.clone())),
            Some(fresh.plan_id)
        );

        queue.record(0, &result(true, 0, ""));
        assert_eq!(queue.next_step(&plans), Step::Refresh(1));
        assert_eq!(queue.accept_refresh(1, Ok(plan(&pkg, "3"))), None);
        assert_eq!(queue.next_step(&plans), Step::Finished);
        let summary = queue.summary();
        assert_eq!(
            summary.problems,
            [(
                "gimp".to_string(),
                "Available version changed to 3".to_string()
            )]
        );
    }

    #[test]
    fn a_failed_or_protected_refresh_skips_the_item() {
        let plans = PlanStore::default();
        let pkg = package(PackageSource::Snap, "firefox");
        let mut queue = UpdateQueue::new(1, vec![(pkg.clone(), plan(&pkg, "2"))]);
        queue.next_step(&plans);
        let mut protected = plan(&pkg, "2");
        protected.protected = true;
        protected.protection_reason = Some("Protected".into());
        assert_eq!(queue.accept_refresh(0, Ok(protected)), None);
        assert_eq!(queue.summary().problems[0].1, "Protected");

        let mut queue = UpdateQueue::new(1, vec![(pkg.clone(), plan(&pkg, "2"))]);
        queue.next_step(&plans);
        assert_eq!(queue.accept_refresh(0, Err("offline".into())), None);
        assert_eq!(queue.summary().problems[0].1, "offline");
    }

    #[test]
    fn a_plan_close_to_expiry_is_previewed_again() {
        let plans = PlanStore::default();
        let (pkg, stored) = issued(&plans, PackageSource::Snap, "firefox");
        assert!(plans.remaining(&stored.plan_id).unwrap() > APPLY_MARGIN);
        assert!(APPLY_MARGIN < PLAN_TTL);
        let mut queue = UpdateQueue::new(1, vec![(pkg, stored)]);
        assert!(matches!(queue.next_step(&plans), Step::Apply { .. }));
    }

    #[test]
    fn apt_plans_after_an_earlier_apt_apply_get_a_fresh_simulation() {
        let plans = PlanStore::default();
        let items = vec![
            issued(&plans, PackageSource::Apt, "gimp"),
            issued(&plans, PackageSource::Snap, "firefox"),
            issued(&plans, PackageSource::Apt, "vlc"),
        ];
        let mut queue = UpdateQueue::new(1, items);
        assert!(matches!(
            queue.next_step(&plans),
            Step::Apply { index: 0, .. }
        ));
        queue.record(0, &result(false, 100, "E: failed"));
        assert!(matches!(
            queue.next_step(&plans),
            Step::Apply { index: 1, .. }
        ));
        queue.record(1, &result(true, 0, ""));
        assert_eq!(queue.next_step(&plans), Step::Refresh(2));
    }

    #[test]
    fn review_queues_only_ready_previews() {
        let gimp = package(PackageSource::Snap, "gimp");
        let vlc = package(PackageSource::Snap, "vlc");
        let systemd = package(PackageSource::Snap, "core22");
        let mut review = UpdateAllReview::new(1, vec![gimp.clone(), vlc, systemd.clone()]);
        assert!(review.preparing());
        assert_eq!(review.pending(), 3);

        review.accept(0, Ok(plan(&gimp, "2")));
        review.accept(1, Err("Installed version is unknown.".into()));
        let mut protected = plan(&systemd, "2");
        protected.protected = true;
        review.accept(2, Ok(protected));

        assert!(!review.preparing());
        assert_eq!(review.pending(), 1);
        let ready = review.into_ready();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].0.package_id, "gimp");
    }

    #[test]
    fn a_closed_preview_stream_skips_unfinished_items() {
        let pkg = package(PackageSource::Snap, "gimp");
        let mut review = UpdateAllReview::new(1, vec![pkg]);
        review.fail_unfinished();
        assert!(!review.preparing());
        assert_eq!(review.pending(), 0);
    }

    #[test]
    fn summary_headings_count_apps() {
        let summary = |updated, total, problems: usize| QueueSummary {
            updated,
            total,
            problems: vec![("a".into(), "b".into()); problems],
        };
        assert_eq!(summary(1, 1, 0).heading(), "Updated 1 app");
        assert_eq!(summary(3, 3, 0).heading(), "Updated 3 apps");
        assert_eq!(summary(2, 3, 1).heading(), "Updated 2 of 3 apps");
        assert_eq!(summary(0, 2, 2).heading(), "No apps were updated");
    }
}
