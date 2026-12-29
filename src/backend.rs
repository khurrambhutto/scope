use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::{mpsc, oneshot};

mod scan_cache;

use crate::domain::clean::{self, CleanItem, CleanPlan, CleanResult};
use crate::domain::disk_usage::{self, ScanOptions, ScanProgress};
use crate::domain::operations::{
    now_ms, uninstall, update, Operation, OperationPlan, OperationResult, OperationStage,
    OperationTarget, PlanStore,
};
use crate::domain::package::InstalledPackage;
use crate::domain::scanner::{scan_all_with_inventory, ScanAvailability};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Scan {
    pub packages: Vec<InstalledPackage>,
    #[serde(default)]
    pub availability: ScanAvailability,
    pub scanned_at_ms: u64,
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        // Scan, preview and apply threads each block_on this runtime; worker
        // threads keep their spawned process I/O moving independently.
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to build Tokio runtime")
    })
}

fn block_on<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

pub enum ScanUpdate {
    Inventory(Arc<Scan>),
    Complete(Arc<Scan>),
    Failed(String),
}

pub fn spawn_scan(load_cache: bool, tx: mpsc::UnboundedSender<ScanUpdate>) {
    std::thread::spawn(move || {
        if load_cache {
            if let Some(scan) = read_cache() {
                let _ = tx.unbounded_send(ScanUpdate::Inventory(Arc::new(scan)));
            }
        }
        let snapshot = |(packages, availability)| {
            Arc::new(Scan {
                packages,
                availability,
                scanned_at_ms: now_ms(),
            })
        };
        let result = block_on(scan_all_with_inventory(|inventory| {
            let _ = tx.unbounded_send(ScanUpdate::Inventory(snapshot(inventory)));
        }));
        let update = match result {
            Ok(checked) => ScanUpdate::Complete(snapshot(checked)),
            Err(error) => ScanUpdate::Failed(format!("Scan failed: {error}")),
        };
        let _ = tx.unbounded_send(update);
    });
}

pub fn spawn_open_jetbrains_toolbox(tx: oneshot::Sender<Result<(), String>>) {
    std::thread::spawn(move || {
        let _ = tx.send(block_on(crate::domain::jetbrains_toolbox::open()));
    });
}

pub fn spawn_disk_scan(
    cancel: Arc<AtomicBool>,
    tx: tokio::sync::watch::Sender<Option<ScanProgress>>,
) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    std::thread::spawn(move || {
        let options = ScanOptions {
            home,
            include_system: true,
            snapshot_depth: 6,
            snapshot_interval: Duration::from_millis(150),
            threads: None,
        };
        disk_usage::scan(&options, &cancel, |progress| {
            if tx.send(Some(progress)).is_err() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
    });
}

/// Streams what the Clean view can clean. The channel closes when the scan ends.
pub fn spawn_clean_scan(
    names: std::collections::HashMap<String, String>,
    cancel: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<clean::ScanUpdate>,
) {
    let runtimes = tx.clone();
    std::thread::spawn(move || {
        if let Some(update) = block_on(clean::unused_runtimes()) {
            let _ = runtimes.unbounded_send(update);
        }
    });
    let reports = tx.clone();
    std::thread::spawn(move || {
        for report in block_on(clean::tool_reports()) {
            let _ = reports.unbounded_send(clean::ScanUpdate::Report(report));
        }
    });
    std::thread::spawn(move || {
        clean::scan(&names, &cancel, &|update| {
            if tx.unbounded_send(update).is_err() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
    });
}

pub fn spawn_clean_preview(
    plans: PlanStore<CleanPlan>,
    items: Vec<CleanItem>,
    tx: oneshot::Sender<CleanPlan>,
) {
    std::thread::spawn(move || {
        let plan = CleanPlan::prepare(items);
        plans.issue(plan.clone());
        let _ = tx.send(plan);
    });
}

pub enum CleanMsg {
    /// The index of the item being cleaned.
    Item(usize),
    Done(CleanResult),
}

pub fn spawn_clean_apply(
    plans: PlanStore<CleanPlan>,
    plan_id: String,
    tx: mpsc::UnboundedSender<CleanMsg>,
) {
    std::thread::spawn(move || {
        let Some(plan) = plans.take(&plan_id) else {
            let _ = tx.unbounded_send(CleanMsg::Done(CleanResult {
                freed: 0,
                problems: vec!["The preview expired. Nothing was cleaned.".into()],
            }));
            return;
        };
        let steps = tx.clone();
        let result = block_on(clean::apply(plan, &move |index| {
            let _ = steps.unbounded_send(CleanMsg::Item(index));
        }));
        let _ = tx.unbounded_send(CleanMsg::Done(result));
    });
}

pub fn spawn_open_folder(path: PathBuf) {
    std::thread::spawn(move || {
        let _ = std::process::Command::new(crate::domain::system::abs("gio"))
            .arg("open")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

pub fn read_cache() -> Option<Scan> {
    scan_cache::read()
}

pub fn cache_scan(scan: Arc<Scan>) {
    scan_cache::store(scan);
}

pub fn spawn_package_details(
    pkg: InstalledPackage,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tx: mpsc::UnboundedSender<crate::domain::package_details::InspectionUpdate>,
) {
    std::thread::spawn(move || {
        let progress = tx.clone();
        let details = block_on(crate::domain::package_details::inspect_progressive(
            pkg,
            cancel,
            move |update| {
                let _ = progress.unbounded_send(update);
            },
        ));
        let _ = tx.unbounded_send(crate::domain::package_details::InspectionUpdate {
            details,
            complete: true,
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Uninstall,
    Update,
    Install,
}

pub enum OpMsg {
    Stage(OperationStage),
    Log(String),
    Progress {
        label: String,
        fraction: Option<f32>,
    },
    Done(OperationResult),
}

pub fn spawn_preview(
    plans: PlanStore,
    kind: OpKind,
    pkg: InstalledPackage,
    tx: oneshot::Sender<Result<OperationPlan, String>>,
) {
    std::thread::spawn(move || {
        let plan = match block_on(async {
            match kind {
                OpKind::Uninstall => uninstall::preview(&pkg).await,
                OpKind::Update => {
                    if !pkg.has_update {
                        anyhow::bail!(
                            "'{}' has no updates available.",
                            crate::theme::display_title(&pkg)
                        );
                    }
                    update::preview(&pkg).await
                }
                OpKind::Install => install_preview(&pkg).await,
            }
        }) {
            Ok(plan) => plan,
            Err(error) => {
                let _ = tx.send(Err(error.to_string()));
                return;
            }
        };
        register_preview(&plans, &plan);
        let _ = tx.send(Ok(plan));
    });
}

fn register_preview(plans: &PlanStore, plan: &OperationPlan) {
    if !plan.protected {
        plans.issue(plan.clone());
    }
}

pub fn opened_package(path: &std::path::Path) -> InstalledPackage {
    let mut pkg = InstalledPackage::new(
        if is_deb(path) {
            crate::domain::package::PackageSource::Apt
        } else {
            crate::domain::package::PackageSource::AppImage
        },
        path.to_string_lossy(),
    );
    pkg.name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "AppImage".into());
    if let Ok(size) = std::fs::metadata(path).map(|m| m.len()) {
        pkg.size_bytes = size;
    }
    pkg
}

fn is_deb(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("deb"))
}

async fn install_preview(pkg: &InstalledPackage) -> anyhow::Result<OperationPlan> {
    if pkg.source == crate::domain::package::PackageSource::Apt {
        return crate::domain::operations::deb_install::preview(std::path::Path::new(
            &pkg.package_id,
        ))
        .await;
    }
    let install =
        crate::domain::appimage::install::preview(std::path::Path::new(&pkg.package_id)).await?;
    Ok(OperationPlan {
        plan_id: crate::domain::operations::new_plan_id(),
        operation: Operation::Install,
        display_name: install.name.clone(),
        current_version: String::new(),
        target_version: install.version.clone().unwrap_or_default(),
        requires_auth: false,
        auth_method: crate::domain::operations::AuthMethod::None,
        protected: false,
        protection_reason: None,
        steps: install_steps(&install),
        created_at_ms: now_ms(),
        apt_transaction_fingerprint: None,
        snap_details: None,
        cleanup: Default::default(),
        target: OperationTarget::AppImageInstall {
            plan: Box::new(install),
        },
    })
}

fn install_steps(
    install: &crate::domain::appimage::install::InstallPlan,
) -> Vec<crate::domain::operations::PlanStep> {
    use crate::domain::operations::PlanStep;
    let mut steps = vec![PlanStep {
        description: if install.move_source {
            "Move the AppImage into ~/AppImages.".into()
        } else {
            "Keep the AppImage in ~/AppImages.".into()
        },
        command_summary: install.destination.display().to_string(),
    }];
    steps.push(PlanStep {
        description: "Create its app-menu launcher.".into(),
        command_summary: install.launcher.display().to_string(),
    });
    if let Some(icon) = &install.icon {
        steps.push(PlanStep {
            description: "Save its icon.".into(),
            command_summary: icon.display().to_string(),
        });
    }
    steps
}

pub fn spawn_apply(
    plans: PlanStore,
    plan_id: String,
    selected_cleanup: Vec<String>,
    tx: mpsc::UnboundedSender<OpMsg>,
) {
    std::thread::spawn(move || {
        block_on(async move {
            let Some(mut plan) = plans.take(&plan_id) else {
                let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(
                    "Stale or unknown plan. Please preview again.",
                )));
                return;
            };
            if let Err(error) =
                crate::domain::app_data::validate_selection(&plan.cleanup, &selected_cleanup)
            {
                let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(error.to_string())));
                return;
            }
            plan.cleanup.items.iter_mut().for_each(|item| {
                item.default_selected = selected_cleanup.contains(&item.id);
            });

            let _ = tx.unbounded_send(OpMsg::Stage(OperationStage::Verifying));
            if let Some(expected) = plan
                .apt_transaction_fingerprint
                .as_deref()
                .filter(|_| !matches!(plan.target, OperationTarget::DebInstall { .. }))
            {
                let transaction = match crate::domain::operations::apt_transaction::simulate(
                    plan.operation,
                    plan.target.id(),
                )
                .await
                {
                    Ok(transaction) => transaction,
                    Err(error) => {
                        let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(format!(
                            "Could not re-simulate the APT transaction: {error}"
                        ))));
                        return;
                    }
                };
                if transaction.fingerprint != expected {
                    let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(
                        "The APT transaction changed since preview. Preview it again.",
                    )));
                    return;
                }
            }
            let probed = match crate::domain::operations::probe::probe_target(&plan).await {
                Ok(probed) => probed,
                Err(e) => {
                    let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(format!(
                        "Could not verify package state before continuing: {e}"
                    ))));
                    return;
                }
            };

            let revalidation = match plan.operation {
                Operation::Uninstall => uninstall::revalidate(&plan, &probed),
                Operation::Update => update::revalidate(&plan, &probed),
                Operation::Install => match &plan.target {
                    OperationTarget::AppImageInstall { .. }
                    | OperationTarget::DebInstall { .. } => Ok(()),
                    _ => Err(anyhow::anyhow!(
                        "Only AppImage and Debian package files can be installed."
                    )),
                },
            };
            if let Err(e) = revalidation {
                let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(e.to_string())));
                return;
            }

            let _ = tx.unbounded_send(OpMsg::Stage(OperationStage::Executing));
            let line_tx = tx.clone();
            let on_line = move |line: &str| {
                let _ = line_tx.unbounded_send(OpMsg::Log(line.to_string()));
            };
            let progress_tx = tx.clone();
            let on_progress = move |label: &str, fraction: Option<f32>| {
                let _ = progress_tx.unbounded_send(OpMsg::Progress {
                    label: label.to_string(),
                    fraction,
                });
            };

            let result = match (&plan.operation, &plan.target) {
                (Operation::Uninstall, _) => uninstall::apply(&plan, &on_line).await,
                (Operation::Update, _) => update::apply(&plan, &on_line).await,
                (Operation::Install, OperationTarget::DebInstall { .. }) => {
                    match crate::domain::operations::deb_install::apply(
                        &plan,
                        &on_line,
                        &on_progress,
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(error) => OperationResult::failed(format!("Install failed: {error}")),
                    }
                }
                (Operation::Install, OperationTarget::AppImageInstall { plan: install }) => {
                    match crate::domain::appimage::install::apply(install, &on_line, &on_progress)
                        .await
                    {
                        Ok(message) => OperationResult {
                            cleanup: Vec::new(),
                            warnings: Vec::new(),
                            success: true,
                            message,
                            logs: String::new(),
                            exit_code: Some(0),
                        },
                        Err(error) => OperationResult::failed(format!("Install failed: {error}")),
                    }
                }
                (Operation::Install, _) => OperationResult::failed(
                    "Only AppImage and Debian package files can be installed.",
                ),
            };
            let _ = tx.unbounded_send(OpMsg::Done(result));
        });
    });
}

/// Finds the app-menu launcher a finished install added.
pub fn spawn_find_installed_launcher(plan: OperationPlan, tx: oneshot::Sender<Option<PathBuf>>) {
    std::thread::spawn(move || {
        let _ = tx.send(block_on(crate::domain::install_launch::find(&plan)));
    });
}

/// Opens an installed app through its launcher, only after an explicit click.
pub fn spawn_launch(launcher: PathBuf, tx: oneshot::Sender<Result<(), String>>) {
    std::thread::spawn(move || {
        let _ = tx.send(block_on(crate::domain::install_launch::launch(&launcher)));
    });
}

pub fn spawn_updater_check(
    tx: oneshot::Sender<Result<Option<crate::domain::updater::UpdateCheck>, String>>,
) {
    std::thread::spawn(move || {
        let result = block_on(async {
            let kind = crate::domain::updater::detect();
            let current = env!("CARGO_PKG_VERSION").to_string();
            match crate::domain::updater::fetch_latest().await {
                Ok(release) => Ok(crate::domain::updater::check_update(
                    &current, &release, kind,
                )),
                Err(error) => Err(format!("Could not check for updates: {error}")),
            }
        });
        let _ = tx.send(result);
    });
}

pub fn spawn_updater_install(
    check: crate::domain::updater::UpdateCheck,
    tx: mpsc::UnboundedSender<OpMsg>,
) {
    std::thread::spawn(move || {
        block_on(async move {
            let _ = tx.unbounded_send(OpMsg::Stage(OperationStage::Verifying));
            let _ = tx.unbounded_send(OpMsg::Log(format!(
                "Downloading Scope {} ...",
                check.latest
            )));
            let line_tx = tx.clone();
            let on_line = move |line: &str| {
                let _ = line_tx.unbounded_send(OpMsg::Log(line.to_string()));
            };
            let artifact = match crate::domain::updater::download_verified(&check, &on_line).await {
                Ok(artifact) => artifact,
                Err(e) => {
                    let _ = tx.unbounded_send(OpMsg::Done(OperationResult::failed(format!(
                        "Update verification failed: {e}"
                    ))));
                    return;
                }
            };
            let _ = tx.unbounded_send(OpMsg::Stage(OperationStage::Executing));
            let appimage_target = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from);
            let result = crate::domain::updater::install(
                check.kind,
                &artifact,
                appimage_target.as_deref(),
                &on_line,
            )
            .await;
            let _ = tx.unbounded_send(OpMsg::Done(result));
        });
    });
}

pub fn icon_path(pkg: &InstalledPackage) -> Option<PathBuf> {
    let url = pkg.icon.as_deref()?;
    let encoded = url
        .strip_prefix("scope-icon://localhost")
        .or_else(|| url.strip_prefix("scope-icon://"))?;
    Some(PathBuf::from(percent_decode(encoded)))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::PackageSource;

    #[test]
    fn percent_decode_expands_valid_sequences() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%E2%9C%93"), "✓");
        assert_eq!(percent_decode("plain"), "plain");
    }

    #[test]
    fn percent_decode_keeps_invalid_sequences_verbatim() {
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("trailing%4"), "trailing%4");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode(""), "");
    }

    #[test]
    fn icon_path_accepts_only_scope_urls() {
        let mut pkg = InstalledPackage::new(PackageSource::Apt, "x");

        pkg.icon = Some("scope-icon://localhost/opt/my%20app.png".to_string());
        assert_eq!(icon_path(&pkg), Some(PathBuf::from("/opt/my app.png")));

        pkg.icon = Some("scope-icon://themes/hicolor/icon.svg".to_string());
        assert_eq!(
            icon_path(&pkg),
            Some(PathBuf::from("themes/hicolor/icon.svg"))
        );

        pkg.icon = Some("https://example.com/icon.png".to_string());
        assert_eq!(icon_path(&pkg), None);

        pkg.icon = None;
        assert_eq!(icon_path(&pkg), None);
    }

    fn apt_package(id: &str) -> InstalledPackage {
        let mut pkg = InstalledPackage::new(PackageSource::Apt, id);
        pkg.name = id.to_string();
        pkg
    }

    #[test]
    fn opened_files_route_debs_to_apt_and_appimages_to_appimage() {
        assert_eq!(
            opened_package(std::path::Path::new("/tmp/an app.DEB")).source,
            PackageSource::Apt
        );
        assert_eq!(
            opened_package(std::path::Path::new("/tmp/an app.AppImage")).source,
            PackageSource::AppImage
        );
    }

    #[test]
    fn spawn_preview_rejects_an_update_without_an_update_available() {
        let (tx, rx) = oneshot::channel();
        let mut pkg = apt_package("gimp");
        pkg.has_update = false;
        spawn_preview(PlanStore::default(), OpKind::Update, pkg, tx);
        assert!(block_on(rx).unwrap().is_err());
    }

    fn fixture_uninstall_plan() -> OperationPlan {
        OperationPlan {
            plan_id: "fixture-plan".into(),
            operation: Operation::Uninstall,
            target: OperationTarget::Snap {
                package_id: "fixture".into(),
            },
            display_name: "Fixture".into(),
            current_version: "1".into(),
            target_version: String::new(),
            requires_auth: true,
            auth_method: crate::domain::operations::AuthMethod::Pkexec,
            protected: false,
            protection_reason: None,
            steps: Vec::new(),
            created_at_ms: 0,
            apt_transaction_fingerprint: None,
            snap_details: None,
            cleanup: Default::default(),
        }
    }

    #[test]
    fn register_preview_issues_a_non_protected_plan_without_live_discovery() {
        let store = PlanStore::default();
        let plan = fixture_uninstall_plan();
        register_preview(&store, &plan);
        assert!(store.take(&plan.plan_id).is_some());
    }

    #[test]
    fn forged_data_selection_is_rejected_before_any_native_action() {
        let plans = PlanStore::default();
        let plan = fixture_uninstall_plan();
        plans.issue(plan.clone());
        let (tx, mut rx) = mpsc::unbounded();
        spawn_apply(
            plans.clone(),
            plan.plan_id.clone(),
            vec!["not-reviewed".into()],
            tx,
        );
        let result = block_on(futures::StreamExt::next(&mut rx));
        let Some(OpMsg::Done(result)) = result else {
            panic!("Validation must finish before native execution starts")
        };
        assert!(!result.success);
        assert!(result
            .message
            .contains("Unknown or unavailable cleanup selection"));
        assert!(plans.take(&plan.plan_id).is_none());
    }

    #[test]
    fn spawn_preview_does_not_register_a_protected_plan() {
        let store = PlanStore::default();
        let (tx, rx) = oneshot::channel();
        spawn_preview(store.clone(), OpKind::Uninstall, apt_package("systemd"), tx);
        let plan = block_on(rx).unwrap().unwrap();
        assert!(plan.protected);
        assert!(store.take(&plan.plan_id).is_none());
    }

    #[test]
    fn forged_toolbox_update_availability_cannot_issue_a_plan() {
        let store = PlanStore::default();
        let (tx, rx) = oneshot::channel();
        let mut pkg = InstalledPackage::new(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
        );
        pkg.name = "PyCharm".into();
        pkg.version = "2026.2+build".into();
        pkg.has_update = true;
        pkg.update_version = Some("forged".into());

        spawn_preview(store.clone(), OpKind::Update, pkg, tx);

        assert!(block_on(rx).unwrap().is_err());
        assert!(store.take("any-plan").is_none());
    }

    #[test]
    fn cached_scan_without_availability_deserializes_to_defaults() {
        let scan = Scan {
            packages: vec![],
            availability: ScanAvailability::default(),
            scanned_at_ms: 1,
        };
        let mut cached = serde_json::to_value(scan).unwrap();
        cached.as_object_mut().unwrap().remove("availability");

        let restored: Scan = serde_json::from_value(cached).unwrap();
        assert!(!restored.availability.jetbrains_toolbox);
        assert_eq!(restored.availability.jetbrains_toolbox_error, None);
    }
}
