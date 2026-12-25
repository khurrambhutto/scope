use std::time::Duration;

use anyhow::Result;

use crate::domain::package::{InstallScope, InstalledPackage, PackageSource};
use crate::domain::safety;
use crate::domain::system::run_elevated;

use super::{
    apt_transaction, dnf_transaction, new_plan_id, now_ms, AuthMethod, Operation, OperationPlan,
    OperationResult, OperationTarget, PlanStep,
};

const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);
/// APT may wait up to five minutes for another package manager's lock before
/// it starts, so its update needs room beyond that wait.
const APT_UPDATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub async fn preview(pkg: &InstalledPackage) -> Result<OperationPlan> {
    if pkg.source == PackageSource::JetBrainsToolbox {
        anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
    }
    if !matches!(pkg.source, PackageSource::Steam | PackageSource::AppImage)
        && (pkg.version.trim().is_empty() || pkg.version.eq_ignore_ascii_case("unknown"))
    {
        anyhow::bail!("Installed version is unknown. Rescan before updating.")
    }
    let target = OperationTarget::from_package(pkg)?;
    if matches!(target, OperationTarget::Extracted { .. }) {
        anyhow::bail!("Updates for extracted installations are not supported.");
    }
    if matches!(target, OperationTarget::WebApp { .. }) {
        anyhow::bail!("Web apps update with their browser.");
    }
    if let OperationTarget::Tool {
        package_id,
        installation,
    } = &target
    {
        Box::pin(crate::domain::tool_managers::operations::verify(
            package_id,
            installation,
            &pkg.version,
        ))
        .await?;
    }
    let protection = safety::check_target(&target);
    let (auth, mut steps) = if let OperationTarget::Tool {
        package_id,
        installation,
    } = &target
    {
        (
            AuthMethod::None,
            crate::domain::tool_managers::operations::steps(
                package_id,
                installation,
                Operation::Update,
                pkg.update_version.as_deref().unwrap_or("latest"),
            )?,
        )
    } else if let (
        OperationTarget::AppImage {
            installation: Some(installation),
            ..
        },
        false,
    ) = (&target, protection.protected)
    {
        crate::domain::appimage::operations::verify(installation)?;
        (
            AuthMethod::None,
            crate::domain::appimage::operations::steps(installation, Operation::Update)?,
        )
    } else {
        build_steps(pkg, &target, protection.protected)
    };
    let fingerprint = match (&target, protection.protected) {
        (OperationTarget::Apt { package_id }, false) => {
            let transaction = apt_transaction::simulate(Operation::Update, package_id).await?;
            steps.push(PlanStep {
                description: format!(
                    "APT simulation changes {} package(s) and removes {}.",
                    transaction.installs.len() + transaction.upgrades.len(),
                    transaction.removals.len()
                ),
                command_summary: "apt-get -s install (verified again before apply)".into(),
            });
            Some(transaction.fingerprint)
        }
        (OperationTarget::Dnf { package_id }, false) => {
            let transaction = dnf_transaction::simulate(Operation::Update, package_id).await?;
            if transaction.target_version.as_ref() != pkg.update_version.as_ref() {
                anyhow::bail!("The DNF update changed. Rescan before updating.");
            }
            steps[0].command_summary = format!(
                "pkexec dnf5 {}",
                transaction.update_args(package_id).join(" ")
            );
            steps.push(PlanStep {
                description: format!(
                    "DNF changes {} package(s) and removes {}.",
                    transaction.installs.len() + transaction.upgrades.len(),
                    transaction.removals.len()
                ),
                command_summary: format!(
                    "dnf5 -C --assumeno upgrade -- {package_id} (verified again before apply)"
                ),
            });
            Some(transaction.fingerprint)
        }
        _ => None,
    };
    Ok(OperationPlan {
        plan_id: new_plan_id(),
        operation: Operation::Update,
        target,
        display_name: pkg.display_name.clone().unwrap_or_else(|| pkg.name.clone()),
        current_version: pkg.version.clone(),
        target_version: pkg
            .update_version
            .clone()
            .unwrap_or_else(|| "latest".into()),
        requires_auth: matches!(auth, AuthMethod::Pkexec),
        auth_method: auth,
        protected: protection.protected,
        protection_reason: protection.reason,
        steps,
        created_at_ms: now_ms(),
        transaction_fingerprint: fingerprint,
        snap_details: None,
        cleanup: Default::default(),
    })
}

fn build_steps(
    pkg: &InstalledPackage,
    operation_target: &OperationTarget,
    protected: bool,
) -> (AuthMethod, Vec<PlanStep>) {
    if protected {
        return (
            AuthMethod::None,
            vec![PlanStep {
                description: "Blocked: this package is protected and cannot be updated.".into(),
                command_summary: "(no command — protected)".into(),
            }],
        );
    }
    let version = pkg.update_version.as_deref().unwrap_or("latest");
    match operation_target {
        OperationTarget::Tool { .. } => blocked("Tool installation requires verified metadata."),
        OperationTarget::Apt { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!(
                    "Update APT package '{package_id}' from {} to {version}.",
                    pkg.version
                ),
                command_summary: format!(
                    "pkexec env DEBIAN_FRONTEND=noninteractive apt {}",
                    apt_update_args(package_id).join(" ")
                ),
            }],
        ),
        OperationTarget::Dnf { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!(
                    "Update DNF package '{package_id}' from {} to {version}.",
                    pkg.version
                ),
                command_summary: String::new(),
            }],
        ),
        OperationTarget::Snap { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!("Update Snap '{package_id}' to {version}."),
                command_summary: format!("pkexec snap refresh {package_id}"),
            }],
        ),
        OperationTarget::Flatpak { app_id, scope } => {
            let (auth, flag, prefix) = match scope {
                InstallScope::User => (AuthMethod::None, "--user", "flatpak"),
                InstallScope::System => (AuthMethod::Pkexec, "--system", "pkexec flatpak"),
            };
            (
                auth,
                vec![PlanStep {
                    description: format!("Update Flatpak '{app_id}' to {version}."),
                    command_summary: format!("{prefix} update -y {flag} {app_id}"),
                }],
            )
        }
        OperationTarget::AppImage { .. }
        | OperationTarget::AppImageInstall { .. }
        | OperationTarget::DebInstall { .. } => {
            blocked("AppImage integration metadata is missing. Rescan first.")
        }
        OperationTarget::Desktop { .. }
        | OperationTarget::Extracted { .. }
        | OperationTarget::WebApp { .. } => {
            blocked("This app is not managed by a supported package manager.")
        }
        OperationTarget::Steam { .. } => {
            blocked("Steam items are read-only in Scope. Manage updates in Steam.")
        }
        OperationTarget::JetBrainsToolbox { .. } => {
            blocked("JetBrains Toolbox manages IDE updates and uninstall.")
        }
    }
}

/// Keeps modified configuration files without prompting and waits for
/// another package manager's lock, as Debian package installs do.
fn apt_update_args(package_id: &str) -> Vec<&str> {
    let mut args = super::deb_install::APT_NONINTERACTIVE_OPTIONS.to_vec();
    args.extend(["install", "-y", package_id]);
    args
}

fn blocked(message: &str) -> (AuthMethod, Vec<PlanStep>) {
    (
        AuthMethod::None,
        vec![PlanStep {
            description: format!("Blocked: {message}"),
            command_summary: "(no command — not supported)".into(),
        }],
    )
}

pub fn revalidate(plan: &OperationPlan, probed: &super::probe::ProbedPackage) -> Result<()> {
    if matches!(plan.target, OperationTarget::JetBrainsToolbox { .. }) {
        anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
    }
    if !probed.present {
        anyhow::bail!(
            "This update plan is stale: '{}' is no longer installed.",
            plan.display_name
        )
    }
    let protection = safety::check_target(&plan.target);
    if protection.protected {
        anyhow::bail!(
            "Refusing to update protected package: {}",
            protection.reason.unwrap_or_else(|| "protected".into())
        )
    }
    if let OperationTarget::AppImage {
        installation: Some(installation),
        ..
    } = &plan.target
    {
        if installation.update.is_none() {
            anyhow::bail!("'{}' no longer has a verified update.", plan.display_name)
        }
        return Ok(());
    }
    if matches!(plan.target, OperationTarget::Dnf { .. }) && plan.transaction_fingerprint.is_none()
    {
        anyhow::bail!("Missing DNF transaction. Preview it again.");
    }
    if probed.has_update == Some(false) {
        anyhow::bail!("'{}' no longer has an update.", plan.display_name)
    }
    let version = probed
        .version
        .as_deref()
        .filter(|version| !version.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Could not verify the installed version."))?;
    if plan.current_version.trim().is_empty()
        || plan.current_version.eq_ignore_ascii_case("unknown")
        || version != plan.current_version
    {
        anyhow::bail!(
            "This update plan is stale: '{}' changed since the preview.",
            plan.display_name
        )
    }
    Ok(())
}

pub async fn apply(
    plan: &OperationPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    match &plan.target {
        OperationTarget::Tool {
            package_id,
            installation,
        } => {
            Box::pin(crate::domain::tool_managers::operations::apply(
                plan,
                package_id,
                installation,
                on_line,
            ))
            .await
        }
        OperationTarget::Apt { package_id } => {
            run_elevated(
                "apt",
                &apt_update_args(package_id),
                AuthMethod::Pkexec,
                APT_UPDATE_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::Dnf { package_id } => {
            let transaction = match dnf_transaction::recheck(plan, Operation::Update).await {
                Ok(transaction) => transaction,
                Err(error) => return OperationResult::failed(error.to_string()),
            };
            let args = transaction.update_args(package_id);
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            let mut result = run_elevated(
                crate::domain::rpm::DNF,
                &args,
                AuthMethod::Pkexec,
                UPDATE_TIMEOUT,
                on_line,
            )
            .await;
            if result.success
                && !crate::domain::rpm::installed_version(package_id)
                    .await
                    .is_ok_and(|version| version == plan.target_version)
            {
                result.success = false;
                result.message = format!(
                    "Could not verify that {package_id} was updated to {}.",
                    plan.target_version
                );
            }
            result
        }
        OperationTarget::Snap { package_id } => {
            let result = run_elevated(
                "snap",
                &["refresh", package_id],
                AuthMethod::Pkexec,
                UPDATE_TIMEOUT,
                on_line,
            )
            .await;
            snap_update_result(result, package_id, &plan.display_name)
        }
        OperationTarget::Flatpak { app_id, scope } => {
            let (auth, flag) = match scope {
                InstallScope::User => (AuthMethod::None, "--user"),
                InstallScope::System => (AuthMethod::Pkexec, "--system"),
            };
            run_elevated(
                "flatpak",
                &["update", "-y", flag, app_id],
                auth,
                UPDATE_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::AppImage {
            installation: Some(installation),
            ..
        } => crate::domain::appimage::operations::update(installation, on_line).await,
        OperationTarget::AppImage { .. }
        | OperationTarget::AppImageInstall { .. }
        | OperationTarget::DebInstall { .. }
        | OperationTarget::Desktop { .. }
        | OperationTarget::Extracted { .. }
        | OperationTarget::WebApp { .. } => {
            OperationResult::failed("This app cannot be updated through Scope.")
        }
        OperationTarget::Steam { .. } => {
            OperationResult::failed("Steam items are read-only in Scope. Manage updates in Steam.")
        }
        OperationTarget::JetBrainsToolbox { .. } => {
            OperationResult::failed("JetBrains Toolbox manages IDE updates and uninstall.")
        }
    }
}

fn snap_update_result(
    mut result: OperationResult,
    package_id: &str,
    display_name: &str,
) -> OperationResult {
    let running_apps = format!("snap \"{package_id}\" has running apps");
    if !result.success
        && (result.message.contains(&running_apps) || result.logs.contains(&running_apps))
    {
        result.message = format!(
            "{display_name} is still running. Quit it completely, then try updating again."
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::operations::probe::ProbedPackage;
    use crate::domain::package::PackageSource;

    #[test]
    fn apt_update_keeps_modified_conffiles_and_waits_for_the_lock() {
        assert_eq!(
            apt_update_args("gimp"),
            [
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "-o",
                "DPkg::Lock::Timeout=300",
                "install",
                "-y",
                "gimp"
            ]
        );
    }

    #[test]
    fn snap_running_app_error_explains_how_to_retry() {
        let result = OperationResult {
            cleanup: Vec::new(),
            success: false,
            message: "Operation failed (exit Some(1)): error: cannot refresh \"bitwarden\": snap \"bitwarden\" has running apps".into(),
            logs: "error: cannot refresh \"bitwarden\": snap \"bitwarden\" has running apps".into(),
            exit_code: Some(1),
            warnings: Vec::new(),
        };
        let original_logs = result.logs.clone();
        let result = snap_update_result(result, "bitwarden", "Bitwarden");

        assert_eq!(
            result.message,
            "Bitwarden is still running. Quit it completely, then try updating again."
        );
        assert!(!result.success);
        assert_eq!(result.exit_code, Some(1));
        assert_eq!(result.logs, original_logs);
    }

    #[test]
    fn snap_running_app_error_is_found_in_multiline_logs() {
        let result = OperationResult {
            cleanup: Vec::new(),
            success: false,
            message: "Operation failed (exit Some(1)): error: cannot perform the following tasks:".into(),
            logs: "error: cannot perform the following tasks:\n- Ensure prerequisites (snap \"bitwarden\" has running apps (bitwarden), pids: 1234)".into(),
            exit_code: Some(1),
            warnings: Vec::new(),
        };

        assert_eq!(
            snap_update_result(result, "bitwarden", "Bitwarden").message,
            "Bitwarden is still running. Quit it completely, then try updating again."
        );
    }

    #[test]
    fn snap_other_failures_keep_the_original_message() {
        for error in [
            "error: cannot communicate with server",
            "error: snap \"another-app\" has running apps",
        ] {
            let result = OperationResult {
                cleanup: Vec::new(),
                success: false,
                message: error.into(),
                logs: error.into(),
                exit_code: Some(1),
                warnings: Vec::new(),
            };

            assert_eq!(
                snap_update_result(result, "bitwarden", "Bitwarden").message,
                error
            );
        }
    }

    #[test]
    fn snap_success_keeps_the_original_message() {
        let result = OperationResult {
            cleanup: Vec::new(),
            success: true,
            message: "Operation completed successfully.".into(),
            logs: "snap \"bitwarden\" has running apps".into(),
            exit_code: Some(0),
            warnings: Vec::new(),
        };

        assert_eq!(
            snap_update_result(result, "bitwarden", "Bitwarden").message,
            "Operation completed successfully."
        );
    }

    fn plan(version: &str) -> OperationPlan {
        OperationPlan {
            plan_id: "plan".into(),
            operation: Operation::Update,
            target: OperationTarget::Apt {
                package_id: "gimp".into(),
            },
            display_name: "GIMP".into(),
            current_version: version.into(),
            target_version: "2.0".into(),
            requires_auth: true,
            auth_method: AuthMethod::Pkexec,
            protected: false,
            protection_reason: None,
            steps: vec![],
            created_at_ms: 0,
            transaction_fingerprint: Some("fingerprint".into()),
            snap_details: None,
            cleanup: Default::default(),
        }
    }

    fn present(version: Option<&str>, update: Option<bool>) -> ProbedPackage {
        ProbedPackage {
            present: true,
            version: version.map(str::to_string),
            has_update: update,
        }
    }

    #[test]
    fn revalidate_accepts_only_known_unchanged_version_and_confirmed_update() {
        assert!(revalidate(&plan("1.0"), &present(Some("1.0"), Some(true))).is_ok());
    }

    #[test]
    fn revalidate_rejects_unknown_versions() {
        assert!(revalidate(&plan(""), &present(Some("1.0"), Some(true))).is_err());
        assert!(revalidate(&plan("1.0"), &present(None, Some(true))).is_err());
    }

    #[test]
    fn revalidate_accepts_unknown_update_state_when_version_is_known() {
        assert!(revalidate(&plan("1.0"), &present(Some("1.0"), None)).is_ok());
    }

    #[test]
    fn dnf_revalidation_requires_the_same_installation_and_fingerprint() {
        let mut plan = plan("1.0-1.fc45");
        plan.target = OperationTarget::Dnf {
            package_id: "htop".into(),
        };
        let probe = present(Some("1.0-1.fc45"), None);
        assert!(revalidate(&plan, &probe).is_ok());
        assert!(revalidate(&plan, &present(Some("1.0-2.fc45"), None)).is_err());
        plan.transaction_fingerprint = None;
        assert!(revalidate(&plan, &probe).is_err());
    }

    #[test]
    fn dnf_recheck_binds_the_candidate_and_the_whole_transaction() {
        let transaction = dnf_transaction::parse(
            include_str!("fixtures/fedora45-vim.txt"),
            "",
            Operation::Update,
            "vim-minimal",
        )
        .unwrap();
        let mut plan = plan("2:9.2.1202-1.fc45");
        plan.target = OperationTarget::Dnf {
            package_id: "vim-minimal".into(),
        };
        plan.target_version = "2:9.2.1514-1.fc45".into();
        assert!(!transaction.matches_plan(&plan));
        plan.transaction_fingerprint = Some(transaction.fingerprint.clone());
        assert!(transaction.matches_plan(&plan));
        plan.target_version = "other".into();
        assert!(!transaction.matches_plan(&plan));
    }

    #[test]
    fn protected_dnf_packages_cannot_be_updated() {
        let mut package = InstalledPackage::new(PackageSource::Dnf, "systemd");
        package.version = "258-1.fc45".into();
        let target = OperationTarget::from_package(&package).unwrap();
        assert!(safety::check_target(&target).protected);
    }

    #[test]
    fn flatpak_preview_requires_scope() {
        let mut package = InstalledPackage::new(PackageSource::Flatpak, "org.gimp.GIMP");
        package.name = "GIMP".into();
        package.version = "1.0".into();
        assert!(futures::executor::block_on(preview(&package)).is_err());
    }

    #[test]
    fn appimage_preview_allows_unknown_version() {
        let mut package = InstalledPackage::new(PackageSource::AppImage, "/tmp/tool.AppImage");
        package.name = "Tool".into();
        package.version = "unknown".into();

        let plan = futures::executor::block_on(preview(&package)).unwrap();

        assert_eq!(plan.current_version, "unknown");
        assert!(matches!(plan.target, OperationTarget::AppImage { .. }));
    }

    #[test]
    fn steam_preview_is_protected() {
        let package = InstalledPackage::new(PackageSource::Steam, "570");
        let plan = futures::executor::block_on(preview(&package)).unwrap();

        assert!(plan.protected);
        assert!(matches!(plan.target, OperationTarget::Steam { .. }));
    }

    #[test]
    fn steam_revalidation_and_apply_fail_closed() {
        let mut plan = plan("1");
        plan.target = OperationTarget::Steam {
            app_id: "570".into(),
        };

        assert!(revalidate(&plan, &present(Some("1"), Some(true))).is_err());
        let result = futures::executor::block_on(apply(&plan, &|_| {}));
        assert!(!result.success);
    }
    #[test]
    fn toolbox_preview_rejects_even_when_has_update_is_forged() {
        let mut package = InstalledPackage::new(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
        );
        package.version = "2026.2 (build)".into();
        package.has_update = true;
        package.update_version = Some("forged".into());

        assert!(futures::executor::block_on(preview(&package)).is_err());
    }

    #[test]
    fn toolbox_forged_target_revalidation_and_apply_fail_closed() {
        let mut plan = plan("2026.2 (build)");
        plan.target = OperationTarget::JetBrainsToolbox {
            installation_root: "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm".into(),
        };

        assert!(revalidate(&plan, &present(Some("2026.2 (build)"), Some(true))).is_err());
        let result = futures::executor::block_on(apply(&plan, &|_| {}));
        assert!(!result.success);
    }
}
