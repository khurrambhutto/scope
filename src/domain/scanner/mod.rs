pub mod appimage;
pub mod apt;
mod apt_desktop;
pub mod dnf;
pub mod flatpak;
pub mod jetbrains_toolbox;
#[cfg(test)]
mod performance;
mod pipeline;
pub mod snap;
mod snap_version;
pub mod steam;
mod tools;
mod update_status;

use std::future::Future;

use anyhow::Result;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::{AppKind, PackageSource};

    #[tokio::test]
    #[ignore = "runs the live package managers; run with `cargo test -- --ignored`"]
    async fn scan_all_runs_on_live_system() {
        let (pkgs, avail) = scan_all_with_inventory(|_| {}).await.unwrap();
        assert!(
            pkgs.iter().all(|p| !p.key.is_empty()),
            "every package needs a key"
        );

        let mut keys = std::collections::HashSet::new();
        for p in &pkgs {
            assert!(
                keys.insert(p.key.clone()),
                "duplicate package key: {}",
                p.key
            );
        }

        if avail.apt {
            let apt = pkgs
                .iter()
                .filter(|p| p.source == PackageSource::Apt)
                .count();
            assert!(apt > 0, "APT available but no packages returned");
        }
        if avail.flatpak {
            let fp = pkgs
                .iter()
                .filter(|p| p.source == PackageSource::Flatpak)
                .count();
            assert!(fp > 0, "Flatpak available but no packages returned");
        }
        let enriched = pkgs.iter().filter(|p| p.display_name.is_some()).count();
        println!(
            "scan_all: {} packages, enriched={}, avail apt={}/snap={}/flatpak={}/appimage={}/steam={}",
            pkgs.len(),
            enriched,
            avail.apt,
            avail.snap,
            avail.flatpak,
            avail.appimage,
            avail.steam
        );
        let _ = AppKind::Gui;
    }

    fn desktop_app(id: &str, name: &str, exec: &str) -> crate::domain::desktop_entries::DesktopApp {
        crate::domain::desktop_entries::DesktopApp {
            id: id.into(),
            file_path: std::path::PathBuf::from(format!("/usr/share/applications/{id}.desktop")),
            name: name.into(),
            comment: None,
            exec: exec.into(),
            executable: None,
            icon: None,
            categories: Vec::new(),
            terminal: false,
            menu_visible: true,
        }
    }

    #[test]
    fn enrich_gives_a_matching_package_its_desktop_display_name() {
        let index = DesktopIndex::from_apps(vec![desktop_app("firefox", "Firefox", "firefox %U")]);
        let mut pkg = InstalledPackage::new(PackageSource::Apt, "firefox");
        pkg.name = "firefox".into();
        enrich(&mut pkg, &index);
        assert_eq!(pkg.display_name.as_deref(), Some("Firefox"));
    }

    #[test]
    fn inventory_limit_notice_uses_plain_language() {
        let error = crate::domain::system::SystemError::OutputLimit {
            program: "dpkg-query".into(),
            stream: "stdout",
            limit: 2 * 1024 * 1024,
        };
        assert_eq!(
            scan_error_message(&error.into()),
            "The package list was too large to read in full."
        );
    }

    #[test]
    fn failed_commands_show_readable_exit_statuses() {
        for (exit_code, expected) in [
            (Some(1), "snap exited with status 1."),
            (None, "snap stopped unexpectedly."),
        ] {
            let error = crate::domain::system::SystemError::NonZero {
                program: "snap".into(),
                exit_code,
                stderr: String::new(),
            };
            assert_eq!(scan_error_message(&error.into()), expected);
        }
    }

    #[test]
    fn enrich_marks_a_matching_package_as_gui() {
        let index = DesktopIndex::from_apps(vec![desktop_app("firefox", "Firefox", "firefox %U")]);
        let mut pkg = InstalledPackage::new(PackageSource::Apt, "firefox");
        pkg.name = "firefox".into();
        enrich(&mut pkg, &index);
        assert_eq!(pkg.app_kind, AppKind::Gui);
    }

    #[test]
    fn enrich_preserves_steam_appinfo_classification() {
        let index = DesktopIndex::from_apps(vec![desktop_app(
            "steam-game",
            "SteamVR",
            "steam steam://rungameid/250820",
        )]);
        let mut pkg = InstalledPackage::new(PackageSource::Steam, "250820");
        pkg.name = "SteamVR".into();
        pkg.app_kind = AppKind::Unknown;
        enrich(&mut pkg, &index);
        assert_eq!(pkg.app_kind, AppKind::Unknown);
    }
    #[test]
    fn enrich_leaves_an_unmatched_package_alone() {
        let mut pkg = InstalledPackage::new(PackageSource::Apt, "htop");
        pkg.name = "htop".into();
        pkg.app_kind = AppKind::Cli;
        enrich(&mut pkg, &DesktopIndex::empty());
        assert_eq!(pkg.app_kind, AppKind::Cli);
    }

    #[test]
    fn cached_availability_without_toolbox_fields_deserializes() {
        let mut cached = serde_json::to_value(ScanAvailability::default()).unwrap();
        let fields = cached.as_object_mut().unwrap();
        fields.remove("jetbrains_toolbox");
        fields.remove("jetbrains_toolbox_error");

        let availability: ScanAvailability = serde_json::from_value(cached).unwrap();
        assert!(!availability.jetbrains_toolbox);
        assert_eq!(availability.jetbrains_toolbox_error, None);
    }

    #[test]
    fn enrich_keeps_toolbox_ide_gui_and_suppresses_its_terminal_launcher() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("Toolbox/apps/pycharm");
        let executable = root.join("bin/pycharm");
        let user_apps = directory.path().join("applications");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&user_apps).unwrap();
        std::fs::write(&executable, "").unwrap();
        std::fs::write(
            root.join("product-info.json"),
            r#"{"launch":[{"os":"Linux","launcherPath":"bin/pycharm"}]}"#,
        )
        .unwrap();

        let mut launcher = desktop_app("pycharm", "PyCharm", executable.to_str().unwrap());
        launcher.file_path = user_apps.join("pycharm.desktop");
        launcher.executable = Some(executable);
        launcher.terminal = true;
        let index = DesktopIndex::from_apps(vec![launcher]);
        let mut pkg = InstalledPackage::new(
            PackageSource::JetBrainsToolbox,
            root.to_string_lossy().to_string(),
        );
        pkg.name = "PyCharm".into();
        pkg.app_kind = AppKind::Gui;

        enrich(&mut pkg, &index);

        assert_eq!(pkg.app_kind, AppKind::Gui);
        assert!(crate::domain::listing::is_listable(&pkg));
        assert!(index.lookup_package(&pkg).is_some());
    }
}

use crate::domain::desktop_entries::DesktopIndex;
use crate::domain::package::{AppKind, InstalledPackage, PackageSource};

pub trait Scanner: Send + Sync {
    fn source(&self) -> PackageSource;

    fn is_available(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;

    fn scan(&self) -> Pin<Box<dyn Future<Output = Result<ScanReport>> + Send + '_>>;

    fn scan_desktop_apps<'a>(
        &'a self,
        _report: &'a mut ScanReport,
        _desktop: &'a DesktopIndex,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn check_updates<'a>(
        &'a self,
        _report: &'a mut ScanReport,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

use std::pin::Pin;

#[derive(Debug, Default)]
pub struct ScanReport {
    pub packages: Vec<InstalledPackage>,
    pub warning: Option<String>,
}

impl ScanReport {
    pub fn ok(packages: Vec<InstalledPackage>) -> Self {
        Self {
            packages,
            warning: None,
        }
    }
}

fn scanners(
    files: std::sync::Arc<crate::domain::package_files::PackageFiles>,
) -> Vec<Box<dyn Scanner>> {
    vec![
        Box::new(apt::AptScanner::new(files)),
        Box::new(dnf::DnfScanner),
        Box::new(snap::SnapScanner),
        Box::new(flatpak::FlatpakScanner),
        Box::new(appimage::AppImageScanner::new()),
        Box::new(steam::SteamScanner::new()),
        Box::new(jetbrains_toolbox::JetBrainsToolboxScanner::new()),
        Box::new(tools::ToolScanner(PackageSource::Uv)),
        Box::new(tools::ToolScanner(PackageSource::Pipx)),
        Box::new(tools::ToolScanner(PackageSource::Cargo)),
        Box::new(tools::ToolScanner(PackageSource::Npm)),
        Box::new(tools::ToolScanner(PackageSource::Bun)),
    ]
}

pub async fn scan_all_with_inventory(
    on_inventory: impl FnOnce((Vec<InstalledPackage>, ScanAvailability)),
) -> Result<(Vec<InstalledPackage>, ScanAvailability)> {
    let files = std::sync::Arc::default();
    let sources = scanners(std::sync::Arc::clone(&files));
    let desktop = tokio::task::spawn_blocking(move || {
        DesktopIndex::with_files(
            crate::domain::desktop_entries::discover_desktop_apps(),
            files,
        )
    });
    pipeline::scan_sources(sources, desktop, on_inventory).await
}

fn kind_rank(k: AppKind) -> u8 {
    match k {
        AppKind::Game | AppKind::Gui => 0,
        AppKind::Cli => 1,
        AppKind::Unknown => 2,
    }
}

fn scan_error_message(error: &anyhow::Error) -> String {
    match error.downcast_ref::<crate::domain::system::SystemError>() {
        Some(crate::domain::system::SystemError::Timeout { program, timeout }) => {
            format!("{program} timed out after {timeout:?}")
        }
        Some(crate::domain::system::SystemError::Spawn { program, .. }) => {
            format!("could not run {program}")
        }
        Some(crate::domain::system::SystemError::OutputLimit {
            stream: "stdout", ..
        }) => "The package list was too large to read in full.".into(),
        Some(crate::domain::system::SystemError::NonZero {
            program, exit_code, ..
        }) => match exit_code {
            Some(code) => format!("{program} exited with status {code}."),
            None => format!("{program} stopped unexpectedly."),
        },
        Some(other) => other.to_string(),
        None => error.to_string(),
    }
}

fn enrich(pkg: &mut InstalledPackage, desktop: &DesktopIndex) {
    if let Some(app) = desktop.lookup_package(pkg) {
        if pkg.display_name.is_none() {
            pkg.display_name = Some(app.name.clone());
        }
        if pkg.icon.is_none() {
            if let Some(name) = app.icon.as_deref() {
                if let Some(path) = desktop.resolve_icon_for_app(name, app.executable.as_deref()) {
                    pkg.icon = Some(crate::domain::icons::icon_url(&path));
                }
            }
        }
        if pkg.description.is_none() {
            pkg.description = app.comment.clone();
        }
        if !app.categories.is_empty() {
            pkg.categories = Some(app.categories.join(", "));
        }
        pkg.terminal = app.terminal;
        if !matches!(
            pkg.source,
            PackageSource::Steam | PackageSource::JetBrainsToolbox
        ) {
            pkg.app_kind = if app.terminal {
                AppKind::Cli
            } else {
                AppKind::Gui
            };
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ScanAvailability {
    #[serde(skip)]
    pub incomplete_inventory: bool,
    #[serde(default)]
    pub uv: bool,
    #[serde(default)]
    pub pipx: bool,
    #[serde(default)]
    pub cargo: bool,
    #[serde(default)]
    pub npm: bool,
    #[serde(default)]
    pub bun: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bun_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipx_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_error: Option<String>,
    pub apt: bool,
    #[serde(default)]
    pub dnf: bool,
    pub snap: bool,
    pub flatpak: bool,
    pub appimage: bool,
    #[serde(default)]
    pub steam: bool,
    #[serde(default)]
    pub jetbrains_toolbox: bool,
    pub apt_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub dnf_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub snap_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub flatpak_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub steam_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub jetbrains_toolbox_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub appimage_error: Option<String>,
    pub appimage_dirs: Vec<String>,
}
