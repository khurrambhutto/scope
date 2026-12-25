use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageSource {
    Apt,
    Dnf,
    Uv,
    Pipx,
    Cargo,
    Npm,
    Bun,
    Snap,
    Flatpak,
    AppImage,
    Steam,
    #[serde(rename = "jetbrains-toolbox")]
    JetBrainsToolbox,
    Desktop,
}

impl PackageSource {
    pub fn id(self) -> &'static str {
        match self {
            PackageSource::Apt => "apt",
            PackageSource::Dnf => "dnf",
            PackageSource::Uv => "uv",
            PackageSource::Pipx => "pipx",
            PackageSource::Cargo => "cargo",
            PackageSource::Npm => "npm",
            PackageSource::Bun => "bun",
            PackageSource::Snap => "snap",
            PackageSource::Flatpak => "flatpak",
            PackageSource::AppImage => "appimage",
            PackageSource::Steam => "steam",
            PackageSource::JetBrainsToolbox => "jetbrains-toolbox",
            PackageSource::Desktop => "desktop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppKind {
    Gui,
    Cli,
    Game,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamUpdateStatus {
    Unknown,
    NoUpdateRecorded,
    Pending,
    Paused,
    InProgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallScope {
    User,
    System,
}

impl InstallScope {
    pub fn id(self) -> &'static str {
        match self {
            InstallScope::User => "user",
            InstallScope::System => "system",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub key: String,
    pub source: PackageSource,
    pub package_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_scope: Option<InstallScope>,
    #[serde(default, alias = "apt_automatic")]
    pub auto_installed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_launchers: Vec<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_installation: Option<Box<crate::domain::tool_managers::ToolInstallation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appimage_installation: Option<Box<crate::domain::appimage::AppImageInstallation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_installation: Option<Box<crate::domain::extracted_app::ExtractedInstallation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_app: Option<Box<crate::domain::web_app::WebApp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_note: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_version: Option<String>,
    pub size_bytes: u64,
    pub app_kind: AppKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<String>,
    pub terminal: bool,
    pub has_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_update_status: Option<SteamUpdateStatus>,
}

impl InstalledPackage {
    /// The version to display, or empty when unknown. The raw `version` keeps the
    /// scanner's value (including AppImage's `unknown` placeholder) for plans and probes.
    pub fn version_label(&self) -> &str {
        let label = self
            .display_version
            .as_deref()
            .filter(|version| !version.is_empty())
            .unwrap_or(&self.version);
        if label.eq_ignore_ascii_case("unknown") {
            ""
        } else {
            label
        }
    }

    pub fn new(source: PackageSource, package_id: impl Into<String>) -> Self {
        let package_id = package_id.into();
        let key = format!("{}:{}", source.id(), package_id);
        Self {
            key,
            source,
            package_id,
            install_scope: None,
            auto_installed: false,
            native_launchers: Vec::new(),
            tool_installation: None,
            appimage_installation: None,
            extracted_installation: None,
            web_app: None,
            update_note: None,
            name: String::new(),
            display_name: None,
            description: None,
            version: String::new(),
            display_version: None,
            size_bytes: 0,
            app_kind: AppKind::Unknown,
            icon: None,
            categories: None,
            terminal: false,
            has_update: false,
            update_version: None,
            steam_update_status: None,
        }
    }

    pub fn new_scoped(
        source: PackageSource,
        package_id: impl Into<String>,
        scope: InstallScope,
    ) -> Self {
        let package_id = package_id.into();
        Self {
            key: format!("{}:{}:{}", source.id(), scope.id(), package_id),
            install_scope: Some(scope),
            ..Self::new(source, package_id)
        }
    }

    pub fn steam_library_url(&self) -> Option<String> {
        if self.source != PackageSource::Steam {
            return None;
        }
        let bytes = self.package_id.as_bytes();
        if bytes.is_empty()
            || bytes.len() > 10
            || (bytes.len() > 1 && bytes[0] == b'0')
            || !bytes.iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        let app_id = self.package_id.parse::<u32>().ok().filter(|id| *id != 0)?;
        Some(format!("steam://nav/games/details/{app_id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_packages_without_automatic_provenance_default_to_manual() {
        let pkg = InstalledPackage::new(PackageSource::Apt, "example");
        let mut cached = serde_json::to_value(pkg).unwrap();
        cached.as_object_mut().unwrap().remove("auto_installed");
        let restored: InstalledPackage = serde_json::from_value(cached).unwrap();
        assert!(!restored.auto_installed);
        assert!(restored.native_launchers.is_empty());
    }

    #[test]
    fn cached_apt_automatic_provenance_is_still_read() {
        let pkg = InstalledPackage::new(PackageSource::Apt, "example");
        let mut cached = serde_json::to_value(pkg).unwrap();
        let fields = cached.as_object_mut().unwrap();
        fields.remove("auto_installed");
        fields.insert("apt_automatic".into(), true.into());
        let restored: InstalledPackage = serde_json::from_value(cached).unwrap();
        assert!(restored.auto_installed);
    }

    #[test]
    fn cached_packages_without_display_version_keep_the_package_version() {
        let mut pkg = InstalledPackage::new(PackageSource::Snap, "firmware-updater");
        pkg.version = "0+git.64c41a0".into();
        let mut cached = serde_json::to_value(&pkg).unwrap();
        cached.as_object_mut().unwrap().remove("display_version");
        let restored: InstalledPackage = serde_json::from_value(cached).unwrap();
        assert_eq!(restored.version_label(), "0+git.64c41a0");
    }

    #[test]
    fn unknown_version_placeholders_are_not_displayed() {
        let mut pkg = InstalledPackage::new(PackageSource::AppImage, "/a.AppImage");
        pkg.version = "unknown".into();
        assert_eq!(pkg.version_label(), "");
        assert_eq!(pkg.version, "unknown");
    }

    #[test]
    fn new_prefixes_the_key_with_the_source() {
        assert_eq!(
            InstalledPackage::new(PackageSource::Apt, "gimp").key,
            "apt:gimp"
        );
    }

    #[test]
    fn new_records_no_install_scope() {
        assert_eq!(
            InstalledPackage::new(PackageSource::Snap, "code").install_scope,
            None
        );
    }

    #[test]
    fn constructors_leave_steam_update_status_unset() {
        assert_eq!(
            InstalledPackage::new(PackageSource::Steam, "42").steam_update_status,
            None
        );
        assert_eq!(
            InstalledPackage::new_scoped(
                PackageSource::Flatpak,
                "org.gimp.GIMP",
                InstallScope::User
            )
            .steam_update_status,
            None
        );
    }

    #[test]
    fn new_scoped_embeds_the_scope_in_the_key() {
        assert_eq!(
            InstalledPackage::new_scoped(
                PackageSource::Flatpak,
                "org.gimp.GIMP",
                InstallScope::User
            )
            .key,
            "flatpak:user:org.gimp.GIMP"
        );
    }

    #[test]
    fn new_scoped_distinguishes_user_and_system_installs() {
        let user = InstalledPackage::new_scoped(
            PackageSource::Flatpak,
            "org.gimp.GIMP",
            InstallScope::User,
        );
        let system = InstalledPackage::new_scoped(
            PackageSource::Flatpak,
            "org.gimp.GIMP",
            InstallScope::System,
        );
        assert_ne!(user.key, system.key);
    }

    #[test]
    fn new_scoped_records_the_install_scope() {
        assert_eq!(
            InstalledPackage::new_scoped(
                PackageSource::Flatpak,
                "org.gimp.GIMP",
                InstallScope::System
            )
            .install_scope,
            Some(InstallScope::System)
        );
    }

    #[test]
    fn cached_package_without_steam_update_status_deserializes() {
        let old_cache =
            serde_json::to_string(&InstalledPackage::new(PackageSource::Steam, "42")).unwrap();
        assert!(!old_cache.contains("steam_update_status"));

        let package: InstalledPackage = serde_json::from_str(&old_cache).unwrap();
        assert_eq!(package.steam_update_status, None);
    }

    #[test]
    fn steam_update_status_serializes_with_snake_case_names() {
        assert_eq!(
            serde_json::to_string(&SteamUpdateStatus::NoUpdateRecorded).unwrap(),
            "\"no_update_recorded\""
        );
    }

    #[test]
    fn steam_library_url_requires_a_canonical_positive_app_id() {
        let valid = InstalledPackage::new(PackageSource::Steam, "1062520");
        assert_eq!(
            valid.steam_library_url().as_deref(),
            Some("steam://nav/games/details/1062520")
        );

        for invalid in ["0", "001", "+42", "42 ", "4294967296", "not-an-app-id"] {
            let pkg = InstalledPackage::new(PackageSource::Steam, invalid);
            assert_eq!(pkg.steam_library_url(), None, "{invalid}");
        }
        assert_eq!(
            InstalledPackage::new(PackageSource::Apt, "42").steam_library_url(),
            None
        );
    }

    #[test]
    fn jetbrains_toolbox_source_uses_its_stable_protocol_id() {
        assert_eq!(PackageSource::JetBrainsToolbox.id(), "jetbrains-toolbox");
        assert_eq!(
            serde_json::to_string(&PackageSource::JetBrainsToolbox).unwrap(),
            "\"jetbrains-toolbox\""
        );
        assert_eq!(
            serde_json::from_str::<PackageSource>("\"jetbrains-toolbox\"").unwrap(),
            PackageSource::JetBrainsToolbox
        );
    }
}
