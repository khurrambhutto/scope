use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use anyhow::{Context, Result};
use futures::StreamExt;

use crate::domain::desktop_entries::{DesktopApp, DesktopIndex};
use crate::domain::package::{AppKind, InstalledPackage, PackageSource};
use crate::domain::rpm;
use crate::domain::scanner::{ScanReport, Scanner};

const COMMAND_DIRS: &[&str] = &["/usr/bin"];
const SERVICE_DIRS: &[&str] = &["/usr/lib/systemd/system"];
const OWNER_QUERIES: usize = 8;

pub struct DnfScanner;

impl Scanner for DnfScanner {
    fn source(&self) -> PackageSource {
        PackageSource::Dnf
    }

    fn is_available(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async { rpm::is_available() })
    }

    fn scan(&self) -> Pin<Box<dyn Future<Output = Result<ScanReport>> + Send + '_>> {
        Box::pin(async { scan().await.map(ScanReport::ok) })
    }

    fn scan_desktop_apps<'a>(
        &'a self,
        report: &'a mut ScanReport,
        desktop: &'a DesktopIndex,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let apps: Vec<_> = desktop.visible_apps().cloned().collect();
            add_desktop_apps(report, &apps).await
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
            let result = rpm::upgrades().await;
            apply_updates(report, result);
        })
    }
}

async fn scan() -> Result<Vec<InstalledPackage>> {
    let names = rpm::user_installed().await?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let rows = rpm::installed(&names)
        .await
        .context("read installed package details")?;
    let (command_files, service_files) = tokio::task::spawn_blocking(|| {
        (files_in(COMMAND_DIRS, true), files_in(SERVICE_DIRS, false))
    })
    .await
    .unwrap_or_default();
    let (commands, services) =
        tokio::join!(rpm::owners(&command_files), rpm::owners(&service_files),);
    let commands = commands?;
    let services = services?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let mut pkg = package(row);
            pkg.app_kind = classify(&pkg.name, &commands, &services);
            pkg
        })
        .collect())
}

fn package(row: rpm::Installed) -> InstalledPackage {
    let mut pkg = InstalledPackage::new(PackageSource::Dnf, &row.name);
    pkg.name = row.name;
    pkg.version = row.version;
    pkg.display_version = Some(row.display_version);
    pkg.size_bytes = row.size_bytes;
    pkg.description = (!row.summary.is_empty()).then_some(row.summary);
    pkg
}

fn classify(name: &str, commands: &HashSet<String>, services: &HashSet<String>) -> AppKind {
    if commands.contains(name) && !services.contains(name) && !is_support_package(name) {
        AppKind::Cli
    } else {
        AppKind::Unknown
    }
}

fn is_support_package(name: &str) -> bool {
    name.starts_with("lib")
        || [
            "-libs",
            "-devel",
            "-common",
            "-data",
            "-doc",
            "-docs",
            "-fonts",
            "-filesystem",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
        || name.contains("-langpack")
}

fn files_in(dirs: &[&str], executable: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten().take(20_000) {
            let path = entry.path();
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if metadata.is_file() && (!executable || metadata.permissions().mode() & 0o111 != 0) {
                files.push(path);
            }
        }
    }
    files
}

async fn add_desktop_apps(report: &mut ScanReport, apps: &[DesktopApp]) -> Result<()> {
    let paths: BTreeSet<_> = apps
        .iter()
        .map(|app| app.file_path.clone())
        .filter(|path| path.starts_with("/usr/"))
        .collect();
    let results: Vec<(PathBuf, Result<Vec<String>>)> =
        futures::stream::iter(paths.into_iter().map(|path| async move {
            let owners = rpm::owner_of(&path).await;
            (path, owners)
        }))
        .buffer_unordered(OWNER_QUERIES)
        .collect()
        .await;
    let mut launchers: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for (path, owners) in results {
        for owner in owners.context("read desktop app owners")? {
            launchers.entry(owner).or_default().push(path.clone());
        }
    }
    for paths in launchers.values_mut() {
        paths.sort();
    }
    for pkg in &mut report.packages {
        if let Some(paths) = launchers.remove(&pkg.package_id) {
            pkg.native_launchers = paths;
        }
    }
    if launchers.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = launchers.keys().cloned().collect();
    let rows = rpm::installed(&names)
        .await
        .context("read installed desktop apps")?;
    report
        .packages
        .extend(automatic_apps(rows, &launchers, apps));
    Ok(())
}

fn automatic_apps(
    rows: Vec<rpm::Installed>,
    launchers: &BTreeMap<String, Vec<PathBuf>>,
    apps: &[DesktopApp],
) -> Vec<InstalledPackage> {
    let by_path: HashMap<&Path, &DesktopApp> = apps
        .iter()
        .map(|app| (app.file_path.as_path(), app))
        .collect();
    rows.into_iter()
        .filter_map(|row| {
            let paths = launchers.get(&row.name)?;
            let app = paths.iter().find_map(|path| by_path.get(path.as_path()))?;
            let summary = row.summary.clone();
            let mut pkg = package(row);
            pkg.auto_installed = true;
            pkg.display_name = Some(app.name.clone());
            pkg.description = app
                .comment
                .clone()
                .or(Some(summary))
                .filter(|s| !s.is_empty());
            pkg.app_kind = if app.terminal {
                AppKind::Cli
            } else {
                AppKind::Gui
            };
            pkg.terminal = app.terminal;
            pkg.native_launchers = paths.clone();
            Some(pkg)
        })
        .collect()
}

fn apply_updates(report: &mut ScanReport, result: Result<HashMap<String, String>>) {
    let upgrades = match result {
        Ok(upgrades) => upgrades,
        Err(error) => {
            let message = format!("DNF update check failed: {error}");
            for pkg in &mut report.packages {
                super::update_status::unavailable(pkg, &mut report.warning, &message);
            }
            return;
        }
    };
    for pkg in &mut report.packages {
        super::update_status::checked(pkg);
        if let Some(version) = upgrades.get(&pkg.package_id) {
            pkg.has_update = true;
            pkg.update_version = Some(version.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires Fedora with the Scope RPM and htop installed"]
    async fn live_fedora_inventory_and_preview() {
        use crate::domain::operations::{dnf_transaction, Operation};
        let (rows, availability) = super::super::scan_all_with_inventory(|_| {}).await.unwrap();
        assert!(availability.dnf && !availability.apt);
        assert_eq!(availability.dnf_error, None);
        assert_eq!(availability.apt_error, None);
        let scope = rows.iter().find(|pkg| pkg.key == "dnf:scope").unwrap();
        assert_eq!(scope.display_name.as_deref(), Some("Scope"));
        assert!(scope.icon.is_some());
        assert_eq!(scope.app_kind, AppKind::Gui);
        assert_eq!(
            scope.native_launchers,
            [PathBuf::from("/usr/share/applications/scope.desktop")]
        );
        let htop = rows.iter().find(|pkg| pkg.key == "dnf:htop").unwrap();
        assert_eq!(htop.version, rpm::installed_version("htop").await.unwrap());
        let transaction = dnf_transaction::simulate(Operation::Uninstall, "htop")
            .await
            .unwrap();
        assert_eq!(transaction.removals, ["htop"]);
        assert!(!rpm::files("htop").await.unwrap().0.is_empty());
        if let Ok(name) = std::env::var("SCOPE_TEST_DNF_UPDATE") {
            use crate::domain::operations::{probe, update};
            let package = rows
                .iter()
                .find(|pkg| pkg.key == format!("dnf:{name}"))
                .unwrap();
            assert!(package.has_update);
            let plan = update::preview(package).await.unwrap();
            let probed = probe::probe_target(&plan).await.unwrap();
            update::revalidate(&plan, &probed).unwrap();
            dnf_transaction::recheck(&plan, Operation::Update)
                .await
                .unwrap();
        }
    }

    fn app(path: &str, name: &str, terminal: bool) -> DesktopApp {
        DesktopApp {
            id: name.to_lowercase(),
            file_path: path.into(),
            name: name.into(),
            comment: None,
            exec: "/usr/bin/true".into(),
            executable: None,
            icon: None,
            categories: vec![],
            terminal,
            menu_visible: true,
        }
    }

    fn row(name: &str) -> rpm::Installed {
        rpm::Installed {
            name: name.into(),
            version: "51.1-1.fc45".into(),
            display_version: "51.1".into(),
            size_bytes: 9_087_011,
            summary: "A desktop calculator".into(),
        }
    }

    #[test]
    fn command_line_tools_need_a_command_and_no_system_service() {
        let commands = HashSet::from(["htop".to_string(), "sshd".to_string(), "libfoo".into()]);
        let services = HashSet::from(["sshd".to_string()]);
        assert_eq!(classify("htop", &commands, &services), AppKind::Cli);
        assert_eq!(classify("sshd", &commands, &services), AppKind::Unknown);
        assert_eq!(classify("libfoo", &commands, &services), AppKind::Unknown);
        assert_eq!(classify("tzdata", &commands, &services), AppKind::Unknown);
    }

    #[test]
    fn support_packages_are_not_listed_as_tools() {
        for name in [
            "glibc-langpack-en",
            "python3-devel",
            "gimp-libs",
            "dejavu-fonts",
        ] {
            assert!(is_support_package(name), "{name}");
        }
        assert!(!is_support_package("htop"));
    }

    #[test]
    fn rows_keep_the_full_version_for_operations_and_show_the_release() {
        let pkg = package(row("gnome-calculator"));
        assert_eq!(pkg.key, "dnf:gnome-calculator");
        assert_eq!(pkg.version, "51.1-1.fc45");
        assert_eq!(pkg.version_label(), "51.1");
    }

    #[test]
    fn launcher_owners_become_removable_desktop_apps() {
        let launcher = app(
            "/usr/share/applications/org.gnome.Calculator.desktop",
            "Calculator",
            false,
        );
        let launchers = BTreeMap::from([(
            "gnome-calculator".to_string(),
            vec![launcher.file_path.clone()],
        )]);
        let packages = automatic_apps(vec![row("gnome-calculator")], &launchers, &[launcher]);
        assert_eq!(packages.len(), 1);
        let pkg = &packages[0];
        assert!(pkg.auto_installed);
        assert_eq!(pkg.app_kind, AppKind::Gui);
        assert_eq!(pkg.display_name.as_deref(), Some("Calculator"));
        assert_eq!(pkg.description.as_deref(), Some("A desktop calculator"));
        assert!(crate::domain::listing::is_listable(pkg));
        assert!(crate::domain::listing::can_uninstall(pkg));
        assert!(crate::domain::listing::uninstall_warning(pkg).is_some());
    }

    #[test]
    fn a_failed_update_check_keeps_packages_and_says_so() {
        let mut pkg = package(row("htop"));
        pkg.update_note = Some("Checking for updates...".into());
        let mut report = ScanReport::ok(vec![pkg]);
        apply_updates(
            &mut report,
            Err(anyhow::anyhow!("package information isn't downloaded yet")),
        );
        assert_eq!(report.packages.len(), 1);
        assert!(!report.packages[0].has_update);
        assert_eq!(
            report.packages[0].update_note.as_deref(),
            Some("DNF update check failed: package information isn't downloaded yet")
        );
        assert_eq!(report.warning, report.packages[0].update_note);
    }

    #[test]
    fn update_results_mark_only_packages_with_a_newer_version() {
        let mut report = ScanReport::ok(vec![package(row("htop")), package(row("curl"))]);
        for pkg in &mut report.packages {
            pkg.update_note = Some("Checking for updates...".into());
        }
        apply_updates(
            &mut report,
            Ok(HashMap::from([(
                "curl".to_string(),
                "8.21.0-9.fc45".to_string(),
            )])),
        );
        assert!(!report.packages[0].has_update);
        assert_eq!(report.packages[0].update_note, None);
        assert!(report.packages[1].has_update);
        assert_eq!(
            report.packages[1].update_version.as_deref(),
            Some("8.21.0-9.fc45")
        );
    }
}
