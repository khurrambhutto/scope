use crate::domain::package::{AppKind, InstalledPackage, PackageSource};
use crate::domain::safety;

pub fn is_listable(pkg: &InstalledPackage) -> bool {
    if pkg.source == PackageSource::Steam {
        return matches!(pkg.app_kind, AppKind::Game | AppKind::Gui);
    }
    if pkg.source == PackageSource::JetBrainsToolbox {
        return pkg.app_kind == AppKind::Gui;
    }
    if !matches!(pkg.app_kind, AppKind::Gui | AppKind::Cli) {
        return false;
    }
    matches!(pkg.source, PackageSource::AppImage | PackageSource::Desktop)
        || (pkg.source == PackageSource::Apt && pkg.apt_automatic && pkg.app_kind == AppKind::Gui)
        || can_uninstall(pkg)
}

pub fn is_visible(pkg: &InstalledPackage, show_all: bool) -> bool {
    show_all || is_listable(pkg)
}

pub fn can_uninstall(pkg: &InstalledPackage) -> bool {
    matches!(pkg.app_kind, AppKind::Gui | AppKind::Cli)
        && (pkg.source != PackageSource::AppImage || pkg.appimage_installation.is_some())
        && (!crate::domain::tool_managers::is_tool_source(pkg.source)
            || pkg
                .tool_installation
                .as_ref()
                .is_some_and(|i| i.protection_reason.is_none()))
        && (if pkg.source == PackageSource::Desktop {
            pkg.extracted_installation.is_some() || pkg.web_app.is_some()
        } else {
            !safety::check_package(pkg.source, &pkg.package_id).protected
        })
}

/// Rows that Update all may queue: an available update from a source Scope
/// can update, with the metadata its preview needs and no protection.
/// Preview and apply still run every safety check for each queued row.
pub fn can_update(pkg: &InstalledPackage) -> bool {
    if !pkg.has_update {
        return false;
    }
    let supported = match pkg.source {
        PackageSource::Steam | PackageSource::Desktop | PackageSource::JetBrainsToolbox => false,
        PackageSource::AppImage => pkg.appimage_installation.is_some(),
        PackageSource::Flatpak => pkg.install_scope.is_some(),
        source if crate::domain::tool_managers::is_tool_source(source) => pkg
            .tool_installation
            .as_ref()
            .is_some_and(|i| i.protection_reason.is_none()),
        _ => true,
    };
    let known_version = pkg.source == PackageSource::AppImage
        || !(pkg.version.trim().is_empty() || pkg.version.eq_ignore_ascii_case("unknown"));
    supported && known_version && !safety::check_package(pkg.source, &pkg.package_id).protected
}

pub fn uninstall_warning(pkg: &InstalledPackage) -> Option<&'static str> {
    (pkg.source == PackageSource::Apt && pkg.apt_automatic)
        .then_some("Other apps or desktop features may depend on this app.")
}

pub fn uninstall_block_reason(pkg: &InstalledPackage) -> Option<String> {
    if crate::domain::tool_managers::is_tool_source(pkg.source) && pkg.tool_installation.is_none() {
        return Some("Tool installation metadata missing. Rescan before continuing.".into());
    }
    if let Some(reason) = pkg
        .tool_installation
        .as_ref()
        .and_then(|i| i.protection_reason.clone())
    {
        return Some(reason);
    }
    if pkg.source == PackageSource::Desktop
        && (pkg.extracted_installation.is_some() || pkg.web_app.is_some())
    {
        return None;
    }
    let protection = safety::check_package(pkg.source, &pkg.package_id);
    if protection.reason.is_none()
        && pkg.source == PackageSource::AppImage
        && pkg.appimage_installation.is_none()
    {
        return Some(
            "This AppImage has no launcher from Scope or Gear Lever. Open it with Scope to install it."
                .into(),
        );
    }
    protection.reason.or_else(|| {
        matches!(pkg.app_kind, AppKind::Unknown)
            .then(|| "Scope cannot verify this package as a user-facing app or CLI tool.".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::PackageSource;

    fn package(source: PackageSource, id: &str, kind: AppKind) -> InstalledPackage {
        let mut pkg = InstalledPackage::new(source, id);
        pkg.app_kind = kind;
        pkg
    }

    #[test]
    fn keeps_unprotected_gui_apps_and_cli_tools() {
        assert!(is_listable(&package(
            PackageSource::Apt,
            "firefox",
            AppKind::Gui
        )));
        assert!(is_listable(&package(
            PackageSource::Apt,
            "wl-clipboard",
            AppKind::Cli
        )));
    }

    #[test]
    fn hides_unclassified_packages_and_protected_packages() {
        assert!(!is_listable(&package(
            PackageSource::Apt,
            "steam-libs-amd64",
            AppKind::Unknown
        )));
        assert!(!is_listable(&package(
            PackageSource::Apt,
            "systemd",
            AppKind::Cli
        )));
    }

    #[test]
    fn uninstall_caution_is_specific_to_automatic_apt_packages() {
        let mut app = package(PackageSource::Apt, "gnome-calculator", AppKind::Gui);
        assert!(uninstall_warning(&app).is_none());
        app.apt_automatic = true;
        assert_eq!(
            uninstall_warning(&app),
            Some("Other apps or desktop features may depend on this app.")
        );
        app.source = PackageSource::Snap;
        assert!(uninstall_warning(&app).is_none());
    }

    #[test]
    fn automatically_installed_protected_gui_is_visible_but_not_removable() {
        let mut app = package(PackageSource::Apt, "systemd", AppKind::Gui);
        app.apt_automatic = true;
        assert!(is_listable(&app));
        assert!(!can_uninstall(&app));
        app.app_kind = AppKind::Unknown;
        assert!(!is_listable(&app));
    }

    #[test]
    fn lists_appimages_but_disables_uninstall_outside_the_managed_folder() {
        let app = package(PackageSource::AppImage, "/opt/tool.AppImage", AppKind::Gui);
        assert!(is_listable(&app));
        assert!(!can_uninstall(&app));
    }

    #[test]
    fn managed_folder_appimages_need_a_verified_integration() {
        let path = format!("{}/AppImages/tool.appimage", std::env::var("HOME").unwrap());
        let mut app = package(PackageSource::AppImage, &path, AppKind::Gui);
        assert!(!can_uninstall(&app));
        assert!(uninstall_block_reason(&app).unwrap().contains("Gear Lever"));
        app.appimage_installation = Some(Box::new(crate::domain::appimage::AppImageInstallation {
            path: path.into(),
            launcher: "/l.desktop".into(),
            launchers: vec![],
            icons: vec![],
            size: 0,
            modified_ns: 0,
            update_info: None,
            update: None,
        }));
        assert!(can_uninstall(&app));
    }

    #[test]
    fn lists_user_desktop_apps_but_disables_uninstall() {
        let app = package(
            PackageSource::Desktop,
            "/home/user/.local/share/applications/zed.desktop",
            AppKind::Gui,
        );
        assert!(is_listable(&app));
        assert!(!can_uninstall(&app));
    }

    #[test]
    fn lists_steam_games_and_applications_but_keeps_unknown_items_out() {
        let game = package(PackageSource::Steam, "570", AppKind::Game);
        let application = package(PackageSource::Steam, "250820", AppKind::Gui);
        let unknown = package(PackageSource::Steam, "12345", AppKind::Unknown);

        assert!(is_listable(&game));
        assert!(is_listable(&application));
        assert!(!is_listable(&unknown));
        assert!(is_visible(&unknown, true));
        assert!(!can_uninstall(&game));
    }

    #[test]
    fn update_all_queues_only_supported_unprotected_updates() {
        let mut app = package(PackageSource::Apt, "gimp", AppKind::Gui);
        app.version = "2.10".into();
        assert!(!can_update(&app));
        app.has_update = true;
        assert!(can_update(&app));

        let mut protected = package(PackageSource::Apt, "systemd", AppKind::Gui);
        protected.version = "255".into();
        protected.has_update = true;
        assert!(!can_update(&protected));

        let mut unknown_version = app;
        unknown_version.version = "unknown".into();
        assert!(!can_update(&unknown_version));

        for source in [
            PackageSource::Steam,
            PackageSource::Desktop,
            PackageSource::JetBrainsToolbox,
        ] {
            let mut read_only = package(source, "570", AppKind::Game);
            read_only.version = "1".into();
            read_only.has_update = true;
            assert!(!can_update(&read_only));
        }

        let mut flatpak = package(PackageSource::Flatpak, "org.gimp.GIMP", AppKind::Gui);
        flatpak.version = "2.10".into();
        flatpak.has_update = true;
        assert!(!can_update(&flatpak), "missing scope must not be guessed");
        flatpak.install_scope = Some(crate::domain::package::InstallScope::User);
        assert!(can_update(&flatpak));

        let mut appimage = package(PackageSource::AppImage, "/opt/tool.AppImage", AppKind::Gui);
        appimage.has_update = true;
        assert!(!can_update(&appimage));

        let mut tool = package(PackageSource::Cargo, "ripgrep", AppKind::Cli);
        tool.version = "14.0.0".into();
        tool.has_update = true;
        assert!(
            !can_update(&tool),
            "tools need verified installation metadata"
        );
    }

    #[test]
    fn lists_toolbox_ides_but_never_enables_uninstall() {
        let ide = package(
            PackageSource::JetBrainsToolbox,
            "/home/user/.local/share/JetBrains/Toolbox/apps/pycharm",
            AppKind::Gui,
        );

        assert!(is_listable(&ide));
        assert!(!can_uninstall(&ide));
        assert!(uninstall_block_reason(&ide)
            .unwrap()
            .contains("JetBrains Toolbox manages IDE updates and uninstall"));
    }

    #[test]
    fn show_all_includes_unknown_and_protected_packages_without_bypassing_safety() {
        let lib = package(PackageSource::Apt, "libexample1", AppKind::Unknown);
        let system = package(PackageSource::Apt, "systemd", AppKind::Gui);

        assert!(!is_visible(&lib, false));
        assert!(is_visible(&lib, true));
        assert!(!can_uninstall(&lib));
        assert!(!can_uninstall(&system));
        assert!(is_visible(&system, true));
    }
}
