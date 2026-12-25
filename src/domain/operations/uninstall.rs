use std::time::Duration;

use anyhow::Result;

use crate::domain::package::{InstallScope, InstalledPackage, PackageSource};
use crate::domain::safety;
use crate::domain::system::run_elevated;

use super::{
    apt_transaction, dnf_transaction, new_plan_id, now_ms, AuthMethod, Operation, OperationPlan,
    OperationResult, OperationTarget, PlanStep,
};

const UNINSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const APT_UNINSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub async fn preview(pkg: &InstalledPackage) -> Result<OperationPlan> {
    if pkg.source == PackageSource::JetBrainsToolbox {
        anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
    }
    let target = OperationTarget::from_package(pkg)?;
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
                Operation::Uninstall,
                "",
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
            crate::domain::appimage::operations::steps(installation, Operation::Uninstall)?,
        )
    } else {
        build_steps(&target, protection.protected)
    };
    let fingerprint = match (&target, protection.protected) {
        (OperationTarget::Apt { package_id }, false) => {
            let transaction = apt_transaction::simulate(Operation::Uninstall, package_id).await?;
            steps.extend(super::transaction_steps(
                package_id,
                &transaction.removals,
                &transaction.installs,
                &transaction.upgrades,
                format!(
                    "apt-get -s {} (verified again before apply)",
                    apt_transaction::uninstall_args(package_id).join(" ")
                ),
            ));
            Some(transaction.fingerprint)
        }
        (OperationTarget::Dnf { package_id }, false) => {
            let transaction = dnf_transaction::simulate(Operation::Uninstall, package_id).await?;
            steps.extend(super::transaction_steps(
                package_id,
                &transaction.removals,
                &transaction.installs,
                &transaction.upgrades,
                format!(
                    "dnf5 --assumeno {} (verified again before apply)",
                    dnf_transaction::uninstall_args(package_id)
                        .iter()
                        .filter(|arg| **arg != "-y")
                        .copied()
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            ));
            Some(transaction.fingerprint)
        }
        _ => None,
    };
    let snap_details = if matches!(target, OperationTarget::Snap { .. }) && !protection.protected {
        Some(Box::new(
            crate::domain::snap_details::inspect(
                target.id(),
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )
            .await,
        ))
    } else {
        None
    };
    let cleanup = if protection.protected {
        Default::default()
    } else if let OperationTarget::WebApp { web_app } = &target {
        let mut cleanup = crate::domain::app_data::CleanupPlan::default();
        cleanup.disclosures.push(format!(
            "{} still lists this web app. Remove it there too to delete its site data.",
            web_app.browser.as_deref().unwrap_or("The browser")
        ));
        cleanup
    } else {
        let mut cleanup = crate::domain::app_data::preview(pkg).await;
        let notices = super::uninstall_disclosures::collect(pkg, snap_details.as_deref()).await;
        cleanup.disclosures.splice(0..0, notices);
        cleanup
    };
    Ok(OperationPlan {
        plan_id: new_plan_id(),
        operation: Operation::Uninstall,
        target,
        display_name: pkg.display_name.clone().unwrap_or_else(|| pkg.name.clone()),
        current_version: pkg.version.clone(),
        target_version: String::new(),
        requires_auth: matches!(auth, AuthMethod::Pkexec),
        auth_method: auth,
        protected: protection.protected,
        protection_reason: protection.reason,
        steps,
        created_at_ms: now_ms(),
        transaction_fingerprint: fingerprint,
        snap_details,
        cleanup,
    })
}

fn build_steps(target: &OperationTarget, protected: bool) -> (AuthMethod, Vec<PlanStep>) {
    if protected {
        return blocked("This package is protected and cannot be removed.");
    }
    match target {
        OperationTarget::Tool { .. } => blocked("Tool installation requires verified metadata."),
        OperationTarget::Apt { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!(
                    "Purge the APT package '{package_id}' and its package configuration. Personal data is handled separately by the reviewed choices below."
                ),
                command_summary: format!(
                    "pkexec env DEBIAN_FRONTEND=noninteractive apt-get {}",
                    apt_transaction::uninstall_args(package_id).join(" ")
                ),
            }],
        ),
        OperationTarget::Dnf { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!(
                    "Remove the DNF package '{package_id}'. Other packages it needed stay installed. Personal data is handled separately by the reviewed choices below."
                ),
                command_summary: format!(
                    "pkexec dnf5 {}",
                    dnf_transaction::uninstall_args(package_id).join(" ")
                ),
            }],
        ),
        OperationTarget::Snap { package_id } => (
            AuthMethod::Pkexec,
            vec![PlanStep {
                description: format!("Snap removes '{package_id}' and its managed app data. It may create a recovery snapshot; existing snapshots are kept."),
                command_summary: format!("pkexec snap remove {package_id}"),
            }],
        ),
        OperationTarget::Flatpak { app_id, scope } => {
            let (auth, flag, prefix, label) = match scope {
                InstallScope::User => (AuthMethod::None, "--user", "flatpak", "user"),
                InstallScope::System => {
                    (AuthMethod::Pkexec, "--system", "pkexec flatpak", "system")
                }
            };
            (
                auth,
                vec![PlanStep {
                    description: format!("Uninstall Flatpak '{app_id}' from the {label} scope."),
                    command_summary: format!("{prefix} uninstall -y {flag} {app_id}"),
                }],
            )
        }
        OperationTarget::AppImage { .. }
        | OperationTarget::AppImageInstall { .. }
        | OperationTarget::DebInstall { .. } => {
            blocked("AppImage integration metadata is missing. Rescan first.")
        }
        OperationTarget::Extracted { installation } => (
            AuthMethod::None,
            vec![PlanStep {
                description: format!("Move the verified installation {}, its {} launcher(s) and {} command link(s) to Trash.", installation.root.display(), installation.launchers.len(), installation.links().count()),
                command_summary: format!("gio trash -- {}", installation.root.display()),
            }],
        ),
        OperationTarget::WebApp { web_app } => (
            AuthMethod::None,
            vec![PlanStep {
                description: format!(
                    "Move the {} web app shortcut {} and its {} icon(s) to Trash. {} keeps the site and its data.",
                    web_app.browser_name(),
                    web_app.launcher.display(),
                    web_app.icons.len(),
                    web_app.browser_name(),
                ),
                command_summary: format!("gio trash -- {}", web_app.launcher.display()),
            }],
        ),
        OperationTarget::Desktop { .. } => {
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

fn blocked(message: &str) -> (AuthMethod, Vec<PlanStep>) {
    (
        AuthMethod::None,
        vec![PlanStep {
            description: format!("Blocked: {message}"),
            command_summary: "(no command — protected)".into(),
        }],
    )
}

pub fn revalidate(plan: &OperationPlan, probed: &super::probe::ProbedPackage) -> Result<()> {
    if matches!(plan.target, OperationTarget::JetBrainsToolbox { .. }) {
        anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
    }
    if !probed.present {
        anyhow::bail!(
            "This uninstall plan is stale: '{}' is no longer installed. Rescan and try again.",
            plan.display_name
        )
    }
    if matches!(plan.target, OperationTarget::Dnf { .. })
        && (plan.transaction_fingerprint.is_none()
            || probed.version.as_ref() != Some(&plan.current_version))
    {
        anyhow::bail!("The RPM installation changed or was not verified. Preview it again.");
    }
    let protection = safety::check_target(&plan.target);
    if protection.protected {
        anyhow::bail!(
            "Refusing to remove protected package: {}",
            protection.reason.unwrap_or_else(|| "protected".into())
        )
    }
    Ok(())
}

pub async fn apply(
    plan: &OperationPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    let selected = plan.cleanup.default_selection();
    if let Err(error) = crate::domain::app_data::preflight(&plan.cleanup, &selected) {
        return OperationResult {
            success: false,
            message: format!("Uninstall stopped before making changes: {error}"),
            logs: String::new(),
            exit_code: None,
            warnings: Vec::new(),
            cleanup: plan
                .cleanup
                .items
                .iter()
                .map(|item| crate::domain::app_data::CleanupOutcome {
                    label: item.label.clone(),
                    path: item.path.clone(),
                    status: crate::domain::app_data::CleanupStatus::Kept,
                    message: "Kept because uninstall did not start.".into(),
                })
                .collect(),
        };
    }
    let mut result = apply_native(plan, on_line).await;
    if result.success
        && matches!(
            plan.target,
            OperationTarget::Apt { .. }
                | OperationTarget::Dnf { .. }
                | OperationTarget::Snap { .. }
                | OperationTarget::Flatpak { .. }
        )
    {
        if let Err(error) = super::uninstall_verify::verify_absent(&plan.target).await {
            result.success = false;
            result.message = format!("Removal could not be verified: {error}. App data was kept.");
        }
    }
    if result.success {
        let selected = plan.cleanup.default_selection();
        result.cleanup = crate::domain::app_data::apply(&plan.cleanup, &selected, on_line).await;
        for outcome in &result.cleanup {
            use crate::domain::app_data::CleanupStatus;
            if matches!(
                outcome.status,
                CleanupStatus::Shared
                    | CleanupStatus::Changed
                    | CleanupStatus::Failed
                    | CleanupStatus::Unknown
            ) {
                result.warnings.push(format!(
                    "{}: {}",
                    if outcome.path.as_os_str().is_empty() {
                        outcome.label.clone()
                    } else {
                        outcome.path.display().to_string()
                    },
                    outcome.message
                ));
            }
        }
        result
            .warnings
            .extend(plan.cleanup.warnings.iter().cloned());
        result.message = if result.warnings.is_empty() {
            "The app and selected data were removed. Data moved to Trash remains recoverable."
                .into()
        } else {
            "The app was removed; some data was kept or could not be verified.".into()
        };
    }
    if !result.success {
        result.cleanup = plan.cleanup.items.iter().map(|item| crate::domain::app_data::CleanupOutcome {
            label: item.label.clone(), path: item.path.clone(),
            status: crate::domain::app_data::CleanupStatus::Kept,
            message: "App data was kept because installation removal failed or could not be verified.".into(),
        }).collect();
    }
    result
}

async fn apply_native(
    plan: &OperationPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    match &plan.target {
        OperationTarget::Extracted { installation } => {
            crate::domain::extracted_app::uninstall(installation, &plan.cleanup, on_line).await
        }
        OperationTarget::WebApp { web_app } => {
            crate::domain::web_app::uninstall(web_app, on_line).await
        }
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
                "apt-get",
                &apt_transaction::uninstall_args(package_id),
                AuthMethod::Pkexec,
                APT_UNINSTALL_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::Dnf { package_id } => {
            if let Err(error) = dnf_transaction::recheck(plan, Operation::Uninstall).await {
                return OperationResult::failed(error.to_string());
            }
            run_elevated(
                crate::domain::rpm::DNF,
                &dnf_transaction::uninstall_args(package_id),
                AuthMethod::Pkexec,
                UNINSTALL_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::Snap { package_id } => {
            run_elevated(
                "snap",
                &["remove", package_id],
                AuthMethod::Pkexec,
                UNINSTALL_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::Flatpak { app_id, scope } => {
            let (auth, flag) = match scope {
                InstallScope::User => (AuthMethod::None, "--user"),
                InstallScope::System => (AuthMethod::Pkexec, "--system"),
            };
            run_elevated(
                "flatpak",
                &["uninstall", "-y", flag, app_id],
                auth,
                UNINSTALL_TIMEOUT,
                on_line,
            )
            .await
        }
        OperationTarget::AppImage {
            installation: Some(installation),
            ..
        } => crate::domain::appimage::operations::uninstall(installation, &[], on_line).await,
        OperationTarget::AppImage { .. }
        | OperationTarget::AppImageInstall { .. }
        | OperationTarget::DebInstall { .. }
        | OperationTarget::Desktop { .. } => {
            OperationResult::failed("This app cannot be uninstalled through Scope.")
        }
        OperationTarget::Steam { .. } => {
            OperationResult::failed("Steam items are read-only in Scope. Manage updates in Steam.")
        }
        OperationTarget::JetBrainsToolbox { .. } => {
            OperationResult::failed("JetBrains Toolbox manages IDE updates and uninstall.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::operations::probe::ProbedPackage;
    use crate::domain::package::PackageSource;

    fn plan(target: OperationTarget) -> OperationPlan {
        OperationPlan {
            plan_id: "plan".into(),
            operation: Operation::Uninstall,
            target,
            display_name: "Test".into(),
            current_version: "1.0".into(),
            target_version: String::new(),
            requires_auth: true,
            auth_method: AuthMethod::Pkexec,
            protected: false,
            protection_reason: None,
            steps: vec![],
            created_at_ms: 0,
            transaction_fingerprint: None,
            snap_details: None,
            cleanup: Default::default(),
        }
    }

    fn present() -> ProbedPackage {
        ProbedPackage {
            present: true,
            version: Some("1.0".into()),
            has_update: None,
        }
    }

    #[test]
    fn apt_preview_purges_package_configuration_without_autoremove() {
        let target = OperationTarget::Apt {
            package_id: "gimp".into(),
        };
        let (auth, steps) = build_steps(&target, false);
        assert_eq!(auth, AuthMethod::Pkexec);
        assert_eq!(
            steps[0].command_summary,
            "pkexec env DEBIAN_FRONTEND=noninteractive apt-get -o APT::Get::AutomaticRemove=false -o DPkg::Lock::Timeout=300 purge -y -- gimp"
        );
        assert!(steps[0]
            .description
            .contains("Personal data is handled separately"));
    }

    #[test]
    fn dnf_removal_keeps_dependencies_installed() {
        let target = OperationTarget::Dnf {
            package_id: "htop".into(),
        };
        let (auth, steps) = build_steps(&target, false);
        assert_eq!(auth, AuthMethod::Pkexec);
        assert_eq!(
            steps[0].command_summary,
            "pkexec dnf5 -C remove -y --setopt=clean_requirements_on_remove=False -- htop"
        );
    }

    #[test]
    fn revalidate_rejects_a_protected_dnf_package() {
        let target = OperationTarget::Dnf {
            package_id: "gnome-shell".into(),
        };
        let mut plan = plan(target);
        plan.transaction_fingerprint = Some("verified".into());
        assert!(revalidate(&plan, &present()).is_err());
        plan.target = OperationTarget::Dnf {
            package_id: "htop".into(),
        };
        assert!(revalidate(&plan, &present()).is_ok());
        plan.current_version = "changed".into();
        assert!(revalidate(&plan, &present()).is_err());
    }

    #[test]
    fn package_changes_are_listed_in_plain_words() {
        let steps = crate::domain::operations::transaction_steps(
            "demo",
            &["demo".into(), "demo-data".into()],
            &["helper".into()],
            &[],
            "check".into(),
        );
        let descriptions: Vec<_> = steps.iter().map(|step| step.description.as_str()).collect();
        assert_eq!(
            descriptions,
            [
                "Removes these packages: demo, demo-data.",
                "Also removes demo-data.",
                "Also installs helper."
            ]
        );
    }

    #[test]
    fn snap_removal_preserves_normal_snapshot_behavior() {
        let target = OperationTarget::Snap {
            package_id: "code".into(),
        };
        let (auth, steps) = build_steps(&target, false);
        assert_eq!(auth, AuthMethod::Pkexec);
        assert_eq!(steps[0].command_summary, "pkexec snap remove code");
    }

    #[test]
    fn revalidate_rejects_a_protected_package() {
        let target = OperationTarget::Apt {
            package_id: "systemd".into(),
        };
        assert!(revalidate(&plan(target), &present()).is_err());
    }

    #[test]
    fn flatpak_target_requires_an_explicit_scope() {
        let package = InstalledPackage::new(PackageSource::Flatpak, "org.gimp.GIMP");
        assert!(OperationTarget::from_package(&package).is_err());
    }

    #[test]
    fn flatpak_user_command_uses_user_scope_without_auth() {
        let target = OperationTarget::Flatpak {
            app_id: "org.gimp.GIMP".into(),
            scope: InstallScope::User,
        };
        let (auth, steps) = build_steps(&target, false);
        assert_eq!(auth, AuthMethod::None);
        assert_eq!(
            steps[0].command_summary,
            "flatpak uninstall -y --user org.gimp.GIMP"
        );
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
        let plan = plan(OperationTarget::Steam {
            app_id: "570".into(),
        });

        assert!(revalidate(&plan, &present()).is_err());
        let result = futures::executor::block_on(apply(&plan, &|_| {}));
        assert!(!result.success);
    }
    #[test]
    fn toolbox_preview_rejects_even_a_forged_package() {
        let package = InstalledPackage::new(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
        );

        assert!(futures::executor::block_on(preview(&package)).is_err());
    }

    #[test]
    fn toolbox_forged_target_revalidation_and_apply_fail_closed() {
        let plan = plan(OperationTarget::JetBrainsToolbox {
            installation_root: "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm".into(),
        });

        assert!(revalidate(&plan, &present()).is_err());
        let result = futures::executor::block_on(apply(&plan, &|_| {}));
        assert!(!result.success);
    }
}
