mod batches;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::domain::apt::{native_alias, native_architecture};
use crate::domain::package::{AppKind, InstalledPackage, PackageSource};
use crate::domain::package_files::PackageFiles;
use crate::domain::scanner::{ScanReport, Scanner};
use crate::domain::system::{capture_stdout_env, which, SCAN_TIMEOUT};

pub struct AptScanner {
    files: Arc<PackageFiles>,
    native: tokio::sync::OnceCell<String>,
}

impl AptScanner {
    pub fn new(files: Arc<PackageFiles>) -> Self {
        Self {
            files,
            native: Default::default(),
        }
    }

    async fn architecture(&self) -> Result<&str> {
        self.native
            .get_or_try_init(native_architecture)
            .await
            .map(String::as_str)
    }
}

impl Scanner for AptScanner {
    fn source(&self) -> PackageSource {
        PackageSource::Apt
    }

    fn is_available(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async {
            crate::domain::apt::native_system() && which("dpkg-query") && which("apt-mark")
        })
    }

    fn scan(&self) -> Pin<Box<dyn Future<Output = Result<ScanReport>> + Send + '_>> {
        Box::pin(async { self.inventory().await.map(ScanReport::ok) })
    }

    fn scan_desktop_apps<'a>(
        &'a self,
        report: &'a mut ScanReport,
        desktop: &'a crate::domain::desktop_entries::DesktopIndex,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let apps: Vec<_> = desktop.visible_apps().collect();
            super::apt_desktop::extend(report, &apps, self.architecture().await?).await
        })
    }

    fn check_updates<'a>(
        &'a self,
        report: &'a mut ScanReport,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if report.packages.is_empty() {
                return;
            }
            let result = async {
                let native = self.architecture().await?;
                let output = capture_stdout_env(
                    "apt",
                    &["list", "--upgradable"],
                    &[("LC_ALL", "C")],
                    Duration::from_secs(30),
                )
                .await?;
                Ok((native, output))
            }
            .await;
            apply_update_result(report, result);
        })
    }
}

const SEP: &str = "\x1f";

impl AptScanner {
    async fn inventory(&self) -> Result<Vec<InstalledPackage>> {
        let (manual, native) = tokio::join!(
            capture_stdout_env(
                "apt-mark",
                &["showmanual"],
                &[("LC_ALL", "C")],
                SCAN_TIMEOUT
            ),
            self.architecture()
        );
        let manual = manual.context("read manually-installed packages")?;
        let native = native?;
        let names: Vec<_> = manual
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let format = format!(
            "-f=${{binary:Package}}{SEP}${{Version}}{SEP}${{Installed-Size}}{SEP}${{binary:Summary}}{SEP}${{Section}}{SEP}${{db:Status-Status}}\\n"
        );
        batches::read(&names, |batch| self.manual_batch(batch, &format, native)).await
    }

    async fn manual_batch(
        &self,
        names: &[&str],
        format: &str,
        native: &str,
    ) -> Result<Vec<InstalledPackage>> {
        let mut args = vec!["-W", format, "--"];
        args.extend_from_slice(names);
        let output = capture_stdout_env(
            "dpkg-query",
            &args,
            &[("LC_ALL", "C")],
            Duration::from_secs(20),
        )
        .await
        .context("query dpkg metadata for manual packages")?;
        let files = self.files.clone();
        let manual = names.join("\n");
        let native = native.to_owned();
        tokio::task::spawn_blocking(move || parse_manual(&output, &manual, &native, &files)).await?
    }
}

pub(super) fn marked(names: &HashSet<&str>, id: &str, native: &str) -> bool {
    names.contains(id) || native_alias(id, native).is_some_and(|name| names.contains(name))
}

fn parse_manual(
    output: &str,
    manual: &str,
    native: &str,
    files: &PackageFiles,
) -> Result<Vec<InstalledPackage>> {
    let manual: HashSet<_> = manual.lines().map(str::trim).collect();
    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    for line in output.lines() {
        let mut fields = line.split(SEP);
        let [Some(id), Some(version), Some(kib), Some(summary), Some(section), Some(status)] =
            std::array::from_fn(|_| fields.next())
        else {
            anyhow::bail!("Incomplete dpkg package record");
        };
        if status != "installed" || !marked(&manual, id, native) || !seen.insert(id) {
            continue;
        }
        let mut pkg = InstalledPackage::new(PackageSource::Apt, id);
        pkg.name = id.to_owned();
        pkg.version = version.to_owned();
        pkg.size_bytes = kib.parse::<u64>().unwrap_or(0).saturating_mul(1024);
        if !summary.is_empty() {
            pkg.description = Some(summary.to_owned());
        }
        if is_user_cli_section(section) {
            pkg.app_kind = classify(&files.list(id));
        }
        packages.push(pkg);
    }
    Ok(packages)
}

fn classify(files: &str) -> AppKind {
    let mut has_command = false;
    let mut has_service = false;
    for file in files.lines().map(Path::new) {
        if is_system_service_path(file) {
            has_service = true;
            break;
        }
        if !has_command && is_public_command_path(file) {
            has_command =
                fs::metadata(file).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0);
        }
    }
    classify_from_signals(has_command, has_service)
}

fn classify_from_signals(has_public_command: bool, has_system_service: bool) -> AppKind {
    if has_system_service {
        AppKind::Unknown
    } else if has_public_command {
        AppKind::Cli
    } else {
        AppKind::Unknown
    }
}

fn is_user_cli_section(section: &str) -> bool {
    matches!(
        section.rsplit('/').next().unwrap_or(section),
        "devel"
            | "editors"
            | "education"
            | "games"
            | "graphics"
            | "net"
            | "python"
            | "science"
            | "shells"
            | "sound"
            | "text"
            | "utils"
            | "vcs"
            | "video"
            | "web"
            | "x11"
    )
}

fn is_public_command_path(file: &Path) -> bool {
    let Some(parent) = Path::new(file).parent().and_then(Path::to_str) else {
        return false;
    };
    matches!(
        parent,
        "/usr/bin" | "/bin" | "/usr/local/bin" | "/usr/games"
    )
}

fn is_system_service_path(file: &Path) -> bool {
    file.starts_with("/etc/init.d")
        || file.starts_with("/lib/systemd/system")
        || file.starts_with("/usr/lib/systemd/system")
}

fn parse_upgrades(output: &str) -> Result<HashMap<(&str, &str), &str>> {
    let mut updates = HashMap::new();
    for line in output.lines().map(str::trim) {
        if line.is_empty() || line == "Listing..." || line.starts_with("WARNING:") {
            continue;
        }
        let mut fields = line.split_whitespace();
        let [Some(package), Some(candidate), Some(arch), Some("[upgradable"), Some("from:"), Some(previous)] =
            std::array::from_fn(|_| fields.next())
        else {
            anyhow::bail!("Unexpected apt list output");
        };
        let Some((name, _)) = package.split_once('/') else {
            anyhow::bail!("Unexpected apt list output");
        };
        if name.is_empty() || !previous.ends_with(']') || previous == "]" {
            anyhow::bail!("Unexpected apt list output");
        }
        if updates
            .insert((name, arch), candidate)
            .is_some_and(|old| old != candidate)
        {
            anyhow::bail!("Conflicting APT update candidates for {name}:{arch}");
        }
    }
    Ok(updates)
}

fn apply_update_result(report: &mut ScanReport, result: Result<(&str, String)>) {
    let result = result.and_then(|(native, output)| {
        let updates = parse_upgrades(&output)?;
        for package in &mut report.packages {
            super::update_status::checked(package);
            let id = package.package_id.as_str();
            let (name, arch) = id.split_once(':').unwrap_or((id, native));
            let candidate = updates.get(&(name, arch)).or_else(|| {
                if arch == native {
                    updates.get(&(name, "all"))
                } else {
                    None
                }
            });
            package.update_version = candidate.map(|&version| version.to_owned());
            package.has_update = package.update_version.is_some();
        }
        Ok(())
    });
    if let Err(error) = result {
        let message = format!("APT update check failed: {error}");
        for package in &mut report.packages {
            package.has_update = false;
            package.update_version = None;
            super::update_status::unavailable(package, &mut report.warning, &message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::system::SystemError;

    #[test]
    fn manual_architectures_are_distinct_and_automatic_variants_stay_out() {
        let rows = "demo:amd64\x1f1\x1f1\x1fDemo\x1flibs\x1finstalled\ndemo:i386\x1f2\x1f2\x1fDemo\x1flibs\x1finstalled\n";
        let files = PackageFiles::default();
        let native = parse_manual(rows, "demo", "amd64", &files).unwrap();
        assert_eq!(native.len(), 1);
        assert_eq!(native[0].key, "apt:demo:amd64");
        let both = parse_manual(rows, "demo\ndemo:i386", "amd64", &files).unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[1].key, "apt:demo:i386");
        assert_eq!(both[1].version, "2");
        let target = crate::domain::operations::OperationTarget::from_package(&both[1]).unwrap();
        assert_eq!(target.id(), "demo:i386");
        let mut report = ScanReport::ok(both);
        apply_update_result(
            &mut report,
            Ok(("amd64", "demo/stable 3 i386 [upgradable from: 2]".into())),
        );
        assert!(!report.packages[0].has_update);
        assert_eq!(report.packages[1].update_version.as_deref(), Some("3"));
    }

    #[test]
    fn foreign_update_cannot_fall_back_to_a_bare_native_id() {
        let mut report = ScanReport::ok(vec![pending_package()]);
        apply_update_result(
            &mut report,
            Ok((
                "amd64",
                "firefox/stable 2.0 i386 [upgradable from: 1.0]".into(),
            )),
        );
        assert!(!report.packages[0].has_update);
    }

    #[test]
    fn partial_ambiguous_or_translated_output_never_looks_current() {
        for invalid in [
            "other/stable 2 amd64 [aktualisierbar von: 1]",
            "other/stable 2 amd64 [upgradable from: 1",
            "firefox/other 3.0 amd64 [upgradable from: 1.0]",
        ] {
            let mut report = ScanReport::ok(vec![pending_package()]);
            let output = format!("firefox/stable 2.0 amd64 [upgradable from: 1.0]\n{invalid}");
            apply_update_result(&mut report, Ok(("amd64", output)));
            assert!(report.warning.is_some(), "{invalid}");
            assert_eq!(report.packages[0].update_note, report.warning);
            assert!(!report.packages[0].has_update);
        }
    }

    #[test]
    fn architecture_independent_update_is_available_for_a_bare_name() {
        let mut report = ScanReport::ok(vec![pending_package()]);
        apply_update_result(
            &mut report,
            Ok((
                "arm64",
                "firefox/stable 2.0 all [upgradable from: 1.0]".into(),
            )),
        );
        assert_eq!(report.packages[0].update_version.as_deref(), Some("2.0"));
    }

    #[test]
    fn cli_sections_are_user_facing_not_system_infrastructure() {
        for section in ["utils", "x11", "web", "vcs", "universe/net"] {
            assert!(is_user_cli_section(section), "{section} should be included");
        }
        for section in [
            "libs",
            "libdevel",
            "metapackages",
            "oldlibs",
            "database",
            "admin",
        ] {
            assert!(
                !is_user_cli_section(section),
                "{section} should be excluded"
            );
        }
    }

    #[test]
    fn public_commands_are_distinguished_from_services_and_libraries() {
        assert!(is_public_command_path(Path::new("/usr/bin/wl-copy")));
        assert!(is_public_command_path(Path::new("/usr/games/steam")));
        assert!(!is_public_command_path(Path::new(
            "/usr/sbin/wpa_supplicant"
        )));
        assert!(!is_public_command_path(Path::new("/usr/lib/libexample.so")));
        assert!(is_system_service_path(Path::new(
            "/lib/systemd/system/example.service"
        )));
        assert!(is_system_service_path(Path::new("/etc/init.d/example")));
        assert!(!is_system_service_path(Path::new("/usr/bin/example")));
    }

    #[test]
    fn cli_classification_requires_a_candidate_section_and_no_system_service() {
        assert_eq!(classify_from_signals(true, false), AppKind::Cli);
        assert_eq!(classify_from_signals(false, false), AppKind::Unknown);
        assert_eq!(classify_from_signals(true, true), AppKind::Unknown);
    }

    fn pending_package() -> InstalledPackage {
        let mut package = InstalledPackage::new(PackageSource::Apt, "firefox");
        package.version = "1.0".into();
        package.update_note = Some("Checking for updates...".into());
        package
    }

    #[test]
    fn failed_update_result_retains_packages_and_reports_unknown_status() {
        let mut report = ScanReport::ok(vec![pending_package()]);
        let error = SystemError::Timeout {
            program: "apt".into(),
            timeout: Duration::from_secs(30),
        };

        apply_update_result(&mut report, Err(error.into()));

        assert_eq!(report.packages.len(), 1);
        assert_eq!(
            report.packages[0].update_note.as_deref(),
            Some("APT update check failed: apt timed out after 30s")
        );
        assert_eq!(
            report.warning.as_deref(),
            report.packages[0].update_note.as_deref()
        );
        assert!(!report.packages[0].has_update);
    }

    #[test]
    fn successful_empty_update_result_clears_pending_status() {
        let mut report = ScanReport::ok(vec![pending_package()]);

        apply_update_result(&mut report, Ok(("amd64", "Listing...\n".into())));

        assert_eq!(report.packages[0].update_note, None);
        assert!(!report.packages[0].has_update);
        assert_eq!(report.warning, None);
    }

    #[test]
    fn automatic_desktop_apps_receive_native_update_candidates() {
        let mut package = InstalledPackage::new(PackageSource::Apt, "gnome-calculator:amd64");
        package.auto_installed = true;
        package.app_kind = AppKind::Gui;
        package.version = "1.0".into();
        let mut report = ScanReport::ok(vec![package]);
        apply_update_result(
            &mut report,
            Ok((
                "amd64",
                "gnome-calculator/stable 2.0 amd64 [upgradable from: 1.0]\n".into(),
            )),
        );
        assert!(report.packages[0].has_update);
        assert_eq!(report.packages[0].update_version.as_deref(), Some("2.0"));
        assert!(report.packages[0].auto_installed);
        assert!(
            crate::domain::operations::OperationTarget::from_package(&report.packages[0]).is_ok()
        );
    }

    #[test]
    fn successful_update_result_maps_the_candidate_version() {
        let mut report = ScanReport::ok(vec![pending_package()]);

        apply_update_result(
            &mut report,
            Ok((
                "amd64",
                "Listing...\nfirefox/stable 2.0 amd64 [upgradable from: 1.0]\n".into(),
            )),
        );

        assert!(report.packages[0].has_update);
        assert_eq!(report.packages[0].update_version.as_deref(), Some("2.0"));
        assert_eq!(report.packages[0].update_note, None);
    }
}
