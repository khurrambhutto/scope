use std::time::Duration;

use anyhow::Result;

use crate::domain::package::{InstallScope, PackageSource};
use crate::domain::system::{capture_output, capture_output_env};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedPackage {
    pub present: bool,
    pub version: Option<String>,
    pub has_update: Option<bool>,
}

impl ProbedPackage {
    fn absent() -> Self {
        Self {
            present: false,
            version: None,
            has_update: None,
        }
    }

    fn installed(version: Option<String>) -> Self {
        Self {
            present: true,
            version,
            has_update: None,
        }
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const SNAP_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

pub async fn probe_target(plan: &super::OperationPlan) -> Result<ProbedPackage> {
    if let super::OperationTarget::Extracted { installation } = &plan.target {
        crate::domain::extracted_app::verify(installation)?;
        return Ok(ProbedPackage::installed(Some(plan.current_version.clone())));
    }
    if let super::OperationTarget::Tool {
        package_id,
        installation,
    } = &plan.target
    {
        Box::pin(crate::domain::tool_managers::operations::verify(
            package_id,
            installation,
            &plan.current_version,
        ))
        .await?;
        Ok(ProbedPackage::installed(Some(plan.current_version.clone())))
    } else if let super::OperationTarget::AppImage {
        installation: Some(installation),
        ..
    } = &plan.target
    {
        crate::domain::appimage::operations::verify(installation)?;
        Ok(ProbedPackage::installed(Some(plan.current_version.clone())))
    } else if let super::OperationTarget::DebInstall { plan: install } = &plan.target {
        super::deb_install::revalidate(&plan.plan_id, install).await?;
        Ok(ProbedPackage::installed(None))
    } else if let super::OperationTarget::AppImageInstall { plan: install } = &plan.target {
        crate::domain::appimage::install::revalidate(install)?;
        Ok(ProbedPackage::installed(None))
    } else {
        probe_package(
            plan.target.source(),
            plan.target.id(),
            plan.target.install_scope(),
        )
        .await
    }
}

pub async fn probe_package(
    source: PackageSource,
    package_id: &str,
    install_scope: Option<InstallScope>,
) -> Result<ProbedPackage> {
    match source {
        PackageSource::Uv
        | PackageSource::Pipx
        | PackageSource::Cargo
        | PackageSource::Npm
        | PackageSource::Bun => {
            anyhow::bail!("Tool probe requires recorded installation metadata.")
        }
        PackageSource::Apt => probe_apt(package_id).await,
        PackageSource::Dnf => probe_dnf(package_id).await,
        PackageSource::Snap => probe_snap(package_id).await,
        PackageSource::Flatpak => probe_flatpak(package_id, install_scope).await,
        PackageSource::AppImage => probe_appimage(package_id).await,
        PackageSource::Desktop => {
            anyhow::bail!("Desktop-launched apps are not managed by a supported package manager.")
        }
        PackageSource::Steam => {
            anyhow::bail!("Steam items are read-only in Scope. Manage updates in Steam.")
        }
        PackageSource::JetBrainsToolbox => {
            anyhow::bail!("JetBrains Toolbox manages IDE updates and uninstall.")
        }
    }
}

async fn probe_dnf(name: &str) -> Result<ProbedPackage> {
    let Some(installed) = crate::domain::rpm::installed(&[name.to_string()])
        .await?
        .into_iter()
        .find(|row| row.name == name)
    else {
        return Ok(ProbedPackage::absent());
    };
    let mut probed = ProbedPackage::installed(Some(installed.version));
    probed.has_update = crate::domain::rpm::upgrades(&[name])
        .await
        .ok()
        .map(|upgrades| upgrades.contains_key(name));
    Ok(probed)
}

async fn probe_apt(pkg: &str) -> Result<ProbedPackage> {
    let Some(version) = dpkg_version(pkg).await? else {
        return Ok(ProbedPackage::absent());
    };
    let mut probed = ProbedPackage::installed(Some(version));
    probed.has_update = apt_has_update(pkg).await;
    Ok(probed)
}

/// Returns the installed version recorded by dpkg, or `None` when `pkg` is
/// not installed. Unlike [`probe_package`], it never consults `apt-cache`.
pub async fn dpkg_version(pkg: &str) -> Result<Option<String>> {
    let out = capture_output_env(
        "dpkg-query",
        &["-W", "-f=${Status}\t${Version}\n", "--", pkg],
        &[("LC_ALL", "C")],
        PROBE_TIMEOUT,
    )
    .await?;
    if !out.success {
        if is_dpkg_not_found(&out.stderr) {
            return Ok(None);
        }
        anyhow::bail!("dpkg-query failed: {}", out.stderr.trim());
    }
    let Some((status, version)) = parse_dpkg_query(&out.stdout) else {
        anyhow::bail!("unexpected dpkg-query output: {}", out.stdout.trim());
    };
    Ok(dpkg_status_installed(&status).then_some(version))
}

async fn apt_has_update(pkg: &str) -> Option<bool> {
    let out = capture_output_env(
        "apt-cache",
        &["policy", pkg],
        &[("LC_ALL", "C")],
        PROBE_TIMEOUT,
    )
    .await
    .ok()?;
    if !out.success {
        return None;
    }
    let (installed, candidate) = parse_apt_policy(&out.stdout);
    match (installed, candidate) {
        (Some(installed), Some(candidate)) => Some(has_update_from_policy(&installed, &candidate)),
        _ => None,
    }
}

async fn probe_snap(pkg: &str) -> Result<ProbedPackage> {
    let out = capture_output("snap", &["list", pkg], SNAP_PROBE_TIMEOUT).await?;
    if !out.success {
        if is_snap_not_installed(&out.stderr) {
            return Ok(ProbedPackage::absent());
        }
        anyhow::bail!("snap list failed: {}", out.stderr.trim());
    }
    match parse_snap_list_version(&out.stdout) {
        Some(version) => Ok(ProbedPackage::installed(Some(version))),
        None => anyhow::bail!("unexpected snap list output: {}", out.stdout.trim()),
    }
}

async fn probe_flatpak(app_id: &str, scope: Option<InstallScope>) -> Result<ProbedPackage> {
    let scope_flag = match scope {
        Some(InstallScope::User) => "--user",
        Some(InstallScope::System) => "--system",
        None => anyhow::bail!("Flatpak installation scope is missing."),
    };
    let out = capture_output(
        "flatpak",
        &["list", scope_flag, "--app", "--columns=application,version"],
        PROBE_TIMEOUT,
    )
    .await?;
    if !out.success {
        anyhow::bail!("flatpak list failed: {}", out.stderr.trim());
    }
    match find_flatpak_version(&out.stdout, app_id) {
        Some(version) => Ok(ProbedPackage::installed(if version.is_empty() {
            None
        } else {
            Some(version)
        })),
        None => Ok(ProbedPackage::absent()),
    }
}

async fn probe_appimage(path: &str) -> Result<ProbedPackage> {
    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.is_file() => Ok(ProbedPackage::installed(None)),
        Ok(_) => Ok(ProbedPackage::absent()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProbedPackage::absent()),
        Err(e) => anyhow::bail!("could not stat AppImage '{path}': {e}"),
    }
}

fn parse_dpkg_query(stdout: &str) -> Option<(String, String)> {
    let mut lines = stdout.lines();
    let line = lines.next()?.trim();
    if lines.next().is_some() {
        return None;
    }
    let (status, version) = line.split_once('\t')?;
    Some((status.trim().to_string(), version.trim().to_string()))
}

fn dpkg_status_installed(status: &str) -> bool {
    status.split_whitespace().last() == Some("installed")
}

fn parse_apt_policy(stdout: &str) -> (Option<String>, Option<String>) {
    let mut installed = None;
    let mut candidate = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("Installed:") {
            installed = Some(v.trim().to_string());
        } else if let Some(v) = trimmed.strip_prefix("Candidate:") {
            candidate = Some(v.trim().to_string());
        }
    }
    (installed, candidate)
}

fn has_update_from_policy(installed: &str, candidate: &str) -> bool {
    installed != "(none)" && candidate != "(none)" && installed != candidate
}

fn parse_snap_list_version(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| !l.starts_with("Name"))
        .find_map(|l| l.split_whitespace().nth(1).map(|v| v.to_string()))
}

fn find_flatpak_version(stdout: &str, app_id: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let (id, version) = line.split_once('\t')?;
        (id == app_id).then(|| version.trim().to_string())
    })
}

fn is_dpkg_not_found(stderr: &str) -> bool {
    stderr.to_ascii_lowercase().contains("no packages found")
}

fn is_snap_not_installed(stderr: &str) -> bool {
    stderr.to_ascii_lowercase().contains("no matching snaps")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpkg_query_parses_status_and_version() {
        assert_eq!(
            parse_dpkg_query("install ok installed\t1.2.3-4"),
            Some(("install ok installed".into(), "1.2.3-4".into()))
        );
    }

    #[test]
    fn dpkg_probe_rejects_ambiguous_architectures() {
        assert_eq!(
            parse_dpkg_query("install ok installed\t1\ninstall ok installed\t2\n"),
            None
        );
    }

    #[test]
    fn dpkg_query_rejects_output_without_separator() {
        assert_eq!(parse_dpkg_query("install ok installed"), None);
        assert_eq!(parse_dpkg_query(""), None);
    }

    #[test]
    fn dpkg_status_only_counts_real_installs() {
        assert!(dpkg_status_installed("install ok installed"));
        assert!(!dpkg_status_installed("deinstall ok config-files"));
        assert!(!dpkg_status_installed("purge ok not-installed"));
    }

    #[test]
    fn apt_policy_parses_installed_and_candidate() {
        let out = "firefox:\n  Installed: 130.0\n  Candidate: 131.0\n  Version table:\n";
        assert_eq!(
            parse_apt_policy(out),
            (Some("130.0".into()), Some("131.0".into()))
        );
    }

    #[test]
    fn apt_policy_missing_fields_yield_none() {
        assert_eq!(parse_apt_policy("some-package:"), (None, None));
    }

    #[test]
    fn has_update_from_policy_compares_installed_against_candidate() {
        assert!(has_update_from_policy("1.0", "2.0"));
        assert!(!has_update_from_policy("1.0", "1.0"));
        assert!(!has_update_from_policy("1.0", "(none)"));
        assert!(!has_update_from_policy("(none)", "2.0"));
    }

    #[test]
    fn snap_list_skips_header_and_reads_version() {
        let out = "Name    Version  Rev  Tracking       Publisher  Notes\n\
                   firefox 130.0-1  4567 latest/stable  mozilla*   -\n";
        assert_eq!(parse_snap_list_version(out), Some("130.0-1".into()));
    }

    #[test]
    fn snap_list_header_only_yields_none() {
        assert_eq!(
            parse_snap_list_version("Name Version Rev Tracking Publisher Notes\n"),
            None
        );
    }

    #[test]
    fn flatpak_row_found_by_exact_id() {
        let out = "org.gnome.Builder\t46.3\norg.gnome.Boxes\t46.1\n";
        assert_eq!(
            find_flatpak_version(out, "org.gnome.Boxes"),
            Some("46.1".into())
        );
        assert_eq!(find_flatpak_version(out, "org.gnome.Box"), None);
    }

    #[test]
    fn is_dpkg_not_found_matches_the_dpkg_message() {
        assert!(is_dpkg_not_found(
            "dpkg-query: no packages found matching foo"
        ));
        assert!(!is_dpkg_not_found("dpkg-query: error: something broke"));
    }

    #[test]
    fn is_snap_not_installed_matches_the_snap_message() {
        assert!(is_snap_not_installed("error: no matching snaps installed"));
        assert!(!is_snap_not_installed(
            "error: cannot communicate with server"
        ));
    }

    #[test]
    fn steam_probe_fails_closed() {
        assert!(
            futures::executor::block_on(probe_package(PackageSource::Steam, "570", None,)).is_err()
        );
    }

    #[test]
    fn toolbox_probe_fails_closed() {
        assert!(futures::executor::block_on(probe_package(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
            None,
        ))
        .is_err());
    }
}
