use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui_kit::Context;

use crate::backend::{self, CleanMsg};
use crate::domain::clean::{total, CleanItem, CleanPlan, CleanResult, Group, Report, ScanUpdate};
use crate::domain::operations::PlanStore;
use crate::domain::package::{InstalledPackage, PackageSource};
use crate::theme;
use crate::ui::app_view::ScopeApp;
use crate::ui::operation_footer::OperationStatus;
use crate::ui::operation_gate::OperationGate;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    #[default]
    Closed,
    Group(Group),

    Reports,
}

#[derive(Default)]
pub(in crate::ui) struct CleanState {
    pub(super) items: Vec<CleanItem>,
    pub(super) show_warnings: bool,
    pub(super) warnings: Vec<String>,
    pub(super) reports: Vec<Report>,
    pub(super) scanning: bool,
    pub(super) section: Section,
    pub(super) detail: Option<String>,
    pub(super) reviewing: bool,
    pub(super) error: Option<String>,
    pub(in crate::ui) confirm: Option<CleanPlan>,
    /// Choices that differ from an item's own default.
    chosen: HashMap<String, bool>,
    plans: PlanStore<CleanPlan>,
    started: bool,
    generation: u64,
    cancel: Option<Arc<AtomicBool>>,
}

pub(super) struct Category {
    pub group: Group,
    pub bytes: u64,
    pub partial: bool,
}

impl CleanState {
    fn begin_scan(&mut self) -> (u64, Arc<AtomicBool>) {
        if let Some(previous) = self.cancel.take() {
            previous.store(true, Ordering::Relaxed);
        }
        self.generation += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.items.clear();
        self.reports.clear();
        self.show_warnings = false;
        self.warnings.clear();
        // Preserve opt-outs, never carry an opt-in to a fresh scan.
        self.chosen.retain(|_, selected| !*selected);
        self.section = Section::Closed;
        self.detail = None;
        self.started = true;
        self.scanning = true;
        self.reviewing = false;
        self.error = None;
        (self.generation, cancel)
    }

    fn add(&mut self, update: ScanUpdate) {
        match update {
            ScanUpdate::Item(item) => {
                self.items.push(*item);
                self.items.sort_by(|a, b| {
                    b.size
                        .rank()
                        .cmp(&a.size.rank())
                        .then_with(|| a.label.cmp(&b.label))
                });
            }
            ScanUpdate::Report(report) => {
                self.reports.push(report);
                self.reports
                    .sort_by_key(|report| std::cmp::Reverse(report.bytes));
            }
            ScanUpdate::Warning(message) => self.warnings.push(message),
            ScanUpdate::Failed(message) => self.error = Some(message),
        }
    }

    pub(super) fn is_selected(&self, item: &CleanItem) -> bool {
        item.blocked.is_none()
            && self
                .chosen
                .get(&item.id)
                .copied()
                .unwrap_or(item.default_selected)
    }

    pub(super) fn selected(&self) -> impl Iterator<Item = &CleanItem> {
        self.items.iter().filter(|item| self.is_selected(item))
    }

    pub(super) fn available(&self) -> impl Iterator<Item = &CleanItem> + Clone {
        self.items.iter().filter(|item| item.blocked.is_none())
    }

    pub(super) fn group(&self, group: Group) -> impl Iterator<Item = &CleanItem> {
        self.available().filter(move |item| item.group == group)
    }

    pub(super) fn categories<'a>(
        items: impl Iterator<Item = &'a CleanItem> + Clone,
    ) -> Vec<Category> {
        let mut categories: Vec<_> = Group::ALL
            .into_iter()
            .filter_map(|group| {
                let mut entries = items.clone().filter(|item| item.group == group).peekable();
                entries.peek()?;
                let (bytes, partial) = total(entries);
                Some(Category {
                    group,
                    bytes,
                    partial,
                })
            })
            .collect();
        categories.sort_by_key(|category| std::cmp::Reverse(category.bytes));
        categories
    }

    fn select_group(&mut self, group: Group, checked: bool) {
        let items = self
            .items
            .iter()
            .filter(|item| item.group == group && item.blocked.is_none());
        self.chosen
            .extend(items.map(|item| (item.id.clone(), checked)));
    }
}

impl ScopeApp {
    pub(in crate::ui) fn clean_escape(&mut self, cx: &mut Context<Self>) {
        if self.clean.show_warnings {
            self.clean.show_warnings = false;
        } else {
            self.clean.reviewing = false;
        }
        cx.notify();
    }

    pub(in crate::ui) fn ensure_clean_scan(&mut self, cx: &mut Context<Self>) {
        if !self.clean.started {
            self.restart_clean_scan(cx);
        }
    }

    pub(in crate::ui) fn restart_clean_scan(&mut self, cx: &mut Context<Self>) {
        let names = self
            .packages
            .scan()
            .into_iter()
            .flat_map(|scan| &scan.packages)
            .filter_map(app_name)
            .collect();
        let (generation, cancel) = self.clean.begin_scan();
        let (tx, mut rx) = mpsc::unbounded();
        backend::spawn_clean_scan(names, cancel, tx);
        cx.spawn(async move |this, cx| loop {
            let update = rx.next().await;
            let listening = this
                .update(cx, |this, cx| {
                    if this.clean.generation != generation {
                        return false;
                    }
                    let more = update.is_some();
                    match update {
                        Some(update) => this.clean.add(update),
                        None => this.clean.scanning = false,
                    }
                    cx.notify();
                    more
                })
                .unwrap_or(false);
            if !listening {
                return;
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn choose_clean_item(&mut self, id: &str, checked: bool, cx: &mut Context<Self>) {
        self.clean.chosen.insert(id.to_string(), checked);
        cx.notify();
    }

    pub(super) fn choose_clean_group(
        &mut self,
        group: Group,
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        self.clean.select_group(group, checked);
        cx.notify();
    }

    pub(super) fn open_clean_folder(&mut self, path: PathBuf) {
        backend::spawn_open_folder(path);
    }

    pub(super) fn preview_clean(&mut self, cx: &mut Context<Self>) {
        let items: Vec<CleanItem> = self.clean.selected().cloned().collect();
        if items.is_empty() || self.clean.scanning {
            return;
        }
        let Some(request) = self.operation.begin_preview() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        backend::spawn_clean_preview(self.clean.plans.clone(), items, tx);
        cx.spawn(async move |this, cx| {
            let plan = rx.await.ok();
            this.update(cx, |this, cx| {
                let id = plan.as_ref().map(|plan| plan.plan_id.clone());
                if this.operation.accept_preview(request, id) {
                    this.clean.confirm = plan;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn confirm_clean(&mut self, cx: &mut Context<Self>) {
        if OperationGate::busy(cx) {
            return;
        }
        let Some(plan) = &self.clean.confirm else {
            return;
        };
        let plan_id = plan.plan_id.clone();
        let labels: Vec<String> = plan.items.iter().map(|item| item.label.clone()).collect();
        let requires_auth = plan.items.iter().any(CleanItem::requires_auth);
        let Some(request) = self.operation.begin_apply(&plan_id, self.updater_busy) else {
            return;
        };
        OperationGate::begin_apply(cx);
        self.clean.confirm = None;
        self.operation_status = Some(OperationStatus::Cleaning {
            label: labels[0].clone(),
            done: 0,
            total: labels.len(),
            requires_auth,
            elapsed: 0,
        });
        cx.notify();

        let (tx, mut rx) = mpsc::unbounded();
        backend::spawn_clean_apply(self.clean.plans.clone(), plan_id, tx);
        cx.spawn(async move |this, cx| loop {
            let message = rx.next().await.unwrap_or_else(|| {
                CleanMsg::Done(CleanResult {
                    freed: 0,
                    problems: vec!["Cleaning stopped unexpectedly.".into()],
                })
            });
            let running = this
                .update(cx, |this, cx| {
                    let running = match message {
                        CleanMsg::Item(index) => {
                            if let Some(OperationStatus::Cleaning { label, done, .. }) =
                                &mut this.operation_status
                            {
                                *done = index;
                                label.clone_from(&labels[index]);
                            }
                            true
                        }
                        CleanMsg::Done(result) => {
                            this.finish_clean(request, result, cx);
                            false
                        }
                    };
                    cx.notify();
                    running
                })
                .unwrap_or(false);
            if !running {
                return;
            }
        })
        .detach();

        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let running = this
                .update(cx, |this, cx| {
                    if !this.operation.accepts_apply(request) {
                        return false;
                    }
                    if let Some(OperationStatus::Cleaning { elapsed, .. }) =
                        &mut this.operation_status
                    {
                        *elapsed += 1;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !running {
                return;
            }
        })
        .detach();
    }

    fn finish_clean(&mut self, request: u64, result: CleanResult, cx: &mut Context<Self>) {
        let Some(result) = self.operation.finish_apply(request, result) else {
            return;
        };
        self.operation_status = Some(OperationStatus::Cleaned { result });
        self.gate_generation = OperationGate::finish_apply(cx);
        self.restart_clean_scan(cx);
    }
}

/// The name the app list shows, keyed the way the clean scan asks for it.
fn app_name(pkg: &InstalledPackage) -> Option<(String, String)> {
    let source = match pkg.source {
        PackageSource::Flatpak => "flatpak",
        PackageSource::Snap => "snap",
        _ => return None,
    };
    Some((
        format!("{source}:{}", pkg.package_id),
        theme::display_title(pkg),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::clean::Size;

    #[test]
    fn deselecting_a_default_item_survives_section_changes() {
        let mut state = CleanState::default();
        let mut item = CleanItem::test_cache("trash", Size::Bytes(40));
        item.default_selected = true;
        item.group = Group::System;
        state.items.push(item);
        assert_eq!(state.selected().count(), 1);
        state.section = Section::Group(Group::System);
        state.select_group(Group::System, false);
        state.section = Section::Closed;
        assert_eq!(state.selected().count(), 0);
    }

    #[test]
    fn rescan_keeps_trash_opt_out_and_drops_opt_ins() {
        let mut state = CleanState::default();
        state.chosen.insert("trash".into(), false);
        state.chosen.insert("apt-downloads".into(), true);
        state.begin_scan();
        assert_eq!(state.chosen.get("trash"), Some(&false));
        assert!(!state.chosen.contains_key("apt-downloads"));
    }

    #[test]
    fn running_tools_change_availability_only() {
        let mut state = CleanState::default();
        for (id, size) in [
            ("cache", Size::Bytes(40)),
            ("npm", Size::Bytes(70)),
            ("uv", Size::UpTo(20)),
        ] {
            state.items.push(CleanItem::test_cache(id, size));
        }
        for blocked in [true, false, true] {
            for item in &mut state.items[1..] {
                item.blocked = blocked.then(|| "In use".into());
            }
            let detected = CleanState::categories(state.items.iter());
            assert_eq!(detected.len(), 1);
            assert_eq!((detected[0].bytes, detected[0].partial), (110, true));
            state.select_group(Group::Developer, true);
            let available = CleanState::categories(state.available());
            let expected = if blocked { (40, false) } else { (110, true) };
            assert_eq!((available[0].bytes, available[0].partial), expected);
            assert_eq!(total(state.selected()), expected);
        }
        state.items[0].blocked = Some("In use".into());
        assert!(CleanState::categories(state.available()).is_empty());
        assert_eq!(state.selected().count(), 0);
        assert_eq!(CleanState::categories(state.items.iter())[0].bytes, 110);
    }
}
