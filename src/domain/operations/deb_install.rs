use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use super::apt_progress::{self, AptStatus};
use super::deb_archive::{self, Archive};
use super::{
    apt_transaction, probe, AuthMethod, Operation, OperationPlan, OperationResult, OperationTarget,
    PlanStep,
};
use crate::domain::{package::PackageSource, safety, system};

const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Keeps modified configuration files without prompting (stdin is closed),
/// and waits for another package manager instead of failing at once.
pub const APT_NONINTERACTIVE_OPTIONS: [&str; 6] = [
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
    "-o",
    "DPkg::Lock::Timeout=300",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebInstallPlan {
    pub source: PathBuf,
    pub sha256: String,
    /// dpkg's `${binary:Package}` identity: bare for native and
    /// architecture-independent packages, `name:arch` for foreign ones.
    pub package_id: String,
    pub version: String,
    pub architecture: String,
    pub installed_version: Option<String>,
    #[serde(default)]
    pub metadata: crate::domain::install_metadata::InstallMetadata,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub changes: Vec<String>,
}

async fn query(program: &str, args: &[&str]) -> Result<String> {
    let output =
        system::capture_output_env(program, args, &[("LC_ALL", "C")], QUERY_TIMEOUT).await?;
    if !output.success {
        bail!("{program} failed: {}", output.stderr.trim());
    }
    Ok(output.stdout)
}

fn metadata(stdout: &str) -> Result<(String, String, String)> {
    let mut lines = stdout.lines();
    let package = lines.next().unwrap_or_default();
    let version = lines.next().unwrap_or_default();
    let architecture = lines.next().unwrap_or_default();
    if package.len() < 2
        || !package.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !package
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"+.-".contains(&c))
        || version.is_empty()
        || version.starts_with('-')
        || version.chars().any(char::is_whitespace)
        || architecture.is_empty()
        || !architecture
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        bail!("The archive has invalid Debian package metadata.");
    }
    ensure_allowed(package)?;
    Ok((package.into(), version.into(), architecture.into()))
}

fn ensure_allowed(package: &str) -> Result<()> {
    let protection = safety::check_package(PackageSource::Apt, package);
    if protection.protected {
        bail!(
            "Cannot install a protected package: {}",
            protection.reason.unwrap_or_default()
        );
    }
    Ok(())
}

/// Resolves dpkg's `${binary:Package}` identity for an archive. Native and
/// `all` packages keep their bare name; architectures enabled with
/// `dpkg --add-architecture` are qualified. Anything else is rejected.
fn package_identity(name: &str, architecture: &str, host: &str, foreign: &str) -> Result<String> {
    let host = host.trim();
    if architecture == "all" || architecture == host {
        return Ok(name.into());
    }
    if foreign.lines().any(|line| line.trim() == architecture) {
        return Ok(format!("{name}:{architecture}"));
    }
    bail!("This package is built for {architecture}, but this computer uses {host}.")
}

async fn installed_version(package_id: &str) -> Result<Option<String>> {
    match probe::dpkg_version(package_id).await? {
        None => Ok(None),
        Some(version) if !version.trim().is_empty() => Ok(Some(version)),
        Some(_) => bail!("Cannot verify the installed version"),
    }
}

async fn version_is(left: &str, relation: &str, right: &str) -> Result<bool> {
    let output = system::capture_output(
        "dpkg",
        &["--compare-versions", left, relation, right],
        QUERY_TIMEOUT,
    )
    .await?;
    match output.exit_code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "Could not compare package versions: {}",
            output.stderr.trim()
        ),
    }
}

async fn ensure_newer(name: &str, version: &str, current: &str) -> Result<()> {
    if version_is(version, "gt", current).await? {
        return Ok(());
    }
    if version_is(version, "eq", current).await? {
        bail!("{name} {version} is already installed.");
    }
    bail!("A newer version ({current}) is already installed.")
}

/// The simulation preview and apply both run. Its output, including action
/// versions, is fingerprinted, so its arguments must not change between them.
fn simulation_args(archive: &str) -> [&str; 5] {
    ["-s", "install", "-y", "--", archive]
}

/// The real installation. `--no-remove` makes APT refuse any removal when
/// the verified simulation planned none.
pub fn install_args(archive: &str, no_remove: bool) -> Vec<&str> {
    let mut args = APT_NONINTERACTIVE_OPTIONS.to_vec();
    args.extend(["-o", "APT::Status-Fd=1", "install", "-y"]);
    if no_remove {
        args.push("--no-remove");
    }
    args.extend(["--", archive]);
    args
}

async fn transaction(archive: &Archive, package: &str) -> Result<apt_transaction::AptTransaction> {
    let output = system::capture_output_env(
        "apt-get",
        &simulation_args(archive.argument()?),
        &[("LC_ALL", "C")],
        QUERY_TIMEOUT,
    )
    .await?;
    if !output.success {
        bail!(
            "{}",
            apt_transaction::simulation_failure(&output.stdout, &output.stderr)
        );
    }
    let transaction = apt_transaction::parse(&output.stdout, Operation::Install, package)?;
    safety::login_shell::check(&transaction.removals).await?;
    validate_transaction(&transaction)?;
    Ok(transaction)
}

fn validate_transaction(transaction: &apt_transaction::AptTransaction) -> Result<()> {
    for upgraded in &transaction.upgrades {
        ensure_allowed(upgraded)?;
    }
    Ok(())
}

pub async fn preview(source: &Path) -> Result<OperationPlan> {
    anyhow::ensure!(
        crate::domain::apt::native_system(),
        "Installing .deb files requires a Debian-based system."
    );
    let source = std::path::absolute(source)?;
    let archive = Archive::snapshot(source.clone()).await?;
    let output = query(
        "dpkg-deb",
        &[
            "--show",
            "--showformat=${Package}\n${Version}\n${Architecture}\n${Homepage}\n${Description}\n",
            archive.argument()?,
        ],
    )
    .await?;
    let (name, version, architecture) = metadata(&output)?;
    let metadata = app_metadata(&output);
    query("dpkg", &["--validate-version", &version]).await?;
    let host = query("dpkg", &["--print-architecture"]).await?;
    let foreign = if architecture == "all" || architecture == host.trim() {
        String::new()
    } else {
        query("dpkg", &["--print-foreign-architectures"]).await?
    };
    let package_id = package_identity(&name, &architecture, &host, &foreign)?;
    ensure_allowed(&package_id)?;
    let installed_version = installed_version(&package_id).await?;
    if let Some(current) = &installed_version {
        ensure_newer(&name, &version, current).await?;
    }
    let transaction = transaction(&archive, &package_id).await?;
    let changes = transaction_changes(&transaction, &package_id);
    let command = install_args("<verified private copy>", transaction.removals.is_empty());
    let steps = vec![
        PlanStep {
            description: format!("Install {package_id} {version} system-wide with APT. Only install files from publishers you trust. Package scripts run with administrator privileges."),
            command_summary: format!(
                "pkexec env DEBIAN_FRONTEND=noninteractive apt-get {} of {source:?}",
                command.join(" ")
            ),
        },
        PlanStep {
            description: format!("APT installs: {}. Upgrades: {}. Removes: {}.", list(&transaction.installs), list(&transaction.upgrades), list(&transaction.removals)),
            command_summary: "apt-get -s install -y -- <verified private copy> (checked again before installation)".into(),
        },
        PlanStep {
            description: "The package will be managed by APT. Updates use your configured repositories, including any repository this package sets up. If none provides this package, open a newer .deb in Scope. Scope does not add repositories or signing keys. The downloaded file is kept.".into(),
            command_summary: String::new(),
        },
    ];
    let plan_id = super::new_plan_id();
    let plan = OperationPlan {
        plan_id: plan_id.clone(),
        operation: Operation::Install,
        display_name: package_id.clone(),
        current_version: installed_version.clone().unwrap_or_default(),
        target_version: version.clone(),
        requires_auth: true,
        auth_method: AuthMethod::Pkexec,
        protected: false,
        protection_reason: None,
        steps,
        created_at_ms: super::now_ms(),
        transaction_fingerprint: Some(transaction.fingerprint),
        snap_details: None,
        cleanup: Default::default(),
        target: OperationTarget::DebInstall {
            plan: Box::new(DebInstallPlan {
                source: source.clone(),
                sha256: archive.sha256().to_owned(),
                package_id,
                version,
                architecture,
                installed_version,
                metadata,
                size_bytes: archive.size(),
                changes,
            }),
        },
    };
    deb_archive::register(&plan_id, &source, archive);
    Ok(plan)
}

fn app_metadata(output: &str) -> crate::domain::install_metadata::InstallMetadata {
    let mut fields = output.splitn(5, '\n');
    let homepage = fields.nth(3);
    crate::domain::install_metadata::InstallMetadata::new(fields.next(), homepage)
}

fn transaction_changes(
    transaction: &apt_transaction::AptTransaction,
    package: &str,
) -> Vec<String> {
    [
        ("Also installs", &transaction.installs),
        ("Also upgrades", &transaction.upgrades),
        ("Removes", &transaction.removals),
    ]
    .into_iter()
    .filter_map(|(label, packages)| {
        let others = packages
            .iter()
            .filter(|id| id.as_str() != package)
            .cloned()
            .collect::<Vec<_>>();
        (!others.is_empty()).then(|| format!("{label}: {}.", others.join(", ")))
    })
    .collect()
}

fn list(packages: &[String]) -> String {
    if packages.is_empty() {
        "none".into()
    } else {
        packages.join(", ")
    }
}

fn validate_installed_state(expected: Option<&str>, actual: Option<&str>) -> Result<()> {
    if expected != actual {
        bail!("The installed package changed since preview. Open the .deb again.");
    }
    Ok(())
}

/// Checks protection, that the preview's verified private copy is still held
/// for this plan, and the installed state. It never copies the archive;
/// apply re-hashes the copy immediately before simulating and installing.
pub async fn revalidate(plan_id: &str, install: &DebInstallPlan) -> Result<()> {
    ensure_allowed(&install.package_id)?;
    deb_archive::registered(plan_id, &install.sha256)?;
    validate_installed_state(
        install.installed_version.as_deref(),
        installed_version(&install.package_id).await?.as_deref(),
    )
}

async fn verified_archive(plan_id: &str, install: &DebInstallPlan) -> Result<Arc<Archive>> {
    ensure_allowed(&install.package_id)?;
    let archive = deb_archive::take(plan_id, &install.sha256)?;
    archive.verify(&install.sha256).await?;
    validate_installed_state(
        install.installed_version.as_deref(),
        installed_version(&install.package_id).await?.as_deref(),
    )?;
    Ok(archive)
}

pub async fn apply(
    plan: &OperationPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
    on_progress: &(dyn Fn(&str, Option<f32>) + Send + Sync),
) -> Result<OperationResult> {
    let OperationTarget::DebInstall { plan: install } = &plan.target else {
        bail!("Not a Debian installation plan");
    };
    if plan.operation != Operation::Install || plan.protected {
        bail!("Not an allowed installation plan");
    }
    if plan.transaction_fingerprint.is_none() {
        bail!("The installation plan has no verified APT transaction. Preview again.");
    }
    let archive = verified_archive(&plan.plan_id, install).await?;
    let transaction = transaction(&archive, &install.package_id).await?;
    if plan.transaction_fingerprint.as_deref() != Some(transaction.fingerprint.as_str()) {
        bail!("The APT transaction changed since preview. Open the .deb again.");
    }
    on_progress("Waiting for permission", None);
    let errors = Mutex::new(Vec::new());
    let filter = |line: &str| match apt_progress::parse(line) {
        None => false,
        Some(AptStatus::Progress { label, fraction }) => {
            on_progress(&label, fraction);
            true
        }
        Some(AptStatus::Error { item, message }) => {
            on_line(&format!("Error: {item}: {message}"));
            errors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(message);
            true
        }
        Some(AptStatus::Ignored) => true,
    };
    let mut result = system::run_elevated_filtered(
        "apt-get",
        &install_args(archive.argument()?, transaction.removals.is_empty()),
        AuthMethod::Pkexec,
        INSTALL_TIMEOUT,
        on_line,
        &filter,
    )
    .await;
    drop(archive);
    let errors = errors
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !result.success {
        if !errors.is_empty() {
            result.logs.push_str("\n--- dpkg errors ---\n");
            result.logs.push_str(&errors.join("\n"));
        }
        if let Some(first) = errors.first() {
            if result.message.starts_with("Operation failed") {
                result.message = first.clone();
            }
        }
        return Ok(result);
    }
    if installed_version(&install.package_id).await?.as_deref() != Some(&install.version) {
        bail!("APT finished, but the installed version could not be confirmed. Rescan to check the package.");
    }
    result.message = format!(
        "Installed {} {}. Future updates use configured APT repositories.",
        install.package_id, install.version
    );
    Ok(result)
}

#[cfg(test)]
#[path = "deb_install_tests.rs"]
mod tests;
