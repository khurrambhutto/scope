//! Read-only export of the installed apps list to CSV, JSON or plain text.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use super::package::{AppKind, InstalledPackage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Text,
}

impl ExportFormat {
    /// The save dialog has no format picker, so the chosen extension decides.
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("json") => ExportFormat::Json,
            Some("txt") => ExportFormat::Text,
            _ => ExportFormat::Csv,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportedApp {
    pub name: String,
    pub source: &'static str,
    pub package_id: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<&'static str>,
    pub kind: &'static str,
}

pub fn records<'a>(packages: impl IntoIterator<Item = &'a InstalledPackage>) -> Vec<ExportedApp> {
    let mut records: Vec<_> = packages
        .into_iter()
        .map(|pkg| ExportedApp {
            name: pkg.display_name.clone().unwrap_or_else(|| pkg.name.clone()),
            source: pkg.source.id(),
            package_id: package_id(&pkg.package_id),
            version: pkg.version_label().to_owned(),
            scope: pkg.install_scope.map(|scope| scope.id()),
            kind: match pkg.app_kind {
                AppKind::Gui => "gui",
                AppKind::Cli => "cli",
                AppKind::Game => "game",
                AppKind::Unknown => "unknown",
            },
        })
        .collect();
    records.sort_by(|a, b| {
        (a.source, a.name.to_lowercase(), &a.package_id, a.scope).cmp(&(
            b.source,
            b.name.to_lowercase(),
            &b.package_id,
            b.scope,
        ))
    });
    records
}

/// Path-based IDs (AppImage, Desktop, JetBrains Toolbox) keep only their last
/// component so a shared export never reveals the user's home directory.
fn package_id(id: &str) -> String {
    if id.starts_with('/') {
        if let Some(name) = Path::new(id).file_name() {
            return name.to_string_lossy().into_owned();
        }
    }
    id.to_owned()
}

pub fn render(records: &[ExportedApp], format: ExportFormat) -> String {
    match format {
        ExportFormat::Csv => {
            let mut out = String::from("name,source,package_id,version,scope,kind\n");
            for app in records {
                let fields = [
                    app.name.as_str(),
                    app.source,
                    app.package_id.as_str(),
                    app.version.as_str(),
                    app.scope.unwrap_or(""),
                    app.kind,
                ];
                let line: Vec<_> = fields.iter().map(|field| csv_field(field)).collect();
                out.push_str(&line.join(","));
                out.push('\n');
            }
            out
        }
        ExportFormat::Json => {
            let mut out = serde_json::to_string_pretty(records).unwrap_or_else(|_| "[]".into());
            out.push('\n');
            out
        }
        ExportFormat::Text => records
            .iter()
            .map(|app| {
                let origin = match app.scope {
                    Some(scope) => format!("{} {scope}", app.source),
                    None => app.source.to_owned(),
                };
                let mut line = format!(
                    "{} ({origin}: {})",
                    single_line(&app.name),
                    single_line(&app.package_id)
                );
                if !app.version.is_empty() {
                    line.push(' ');
                    line.push_str(&single_line(&app.version));
                }
                line.push('\n');
                line
            })
            .collect(),
    }
}

/// Quotes per RFC 4180 and defuses spreadsheet formulas, because names and
/// versions come from package metadata Scope does not control.
fn csv_field(value: &str) -> String {
    let mut value = value.to_owned();
    if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        value.insert(0, '\'');
    }
    if value.contains([',', '"', '\n', '\r']) || value.trim() != value {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

fn single_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn default_file_name(now: std::time::SystemTime) -> String {
    let date = chrono::DateTime::<chrono::Utc>::from(now).date_naive();
    format!("scope-apps-{date}.csv")
}

pub fn default_directory() -> PathBuf {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return PathBuf::from("/");
    };
    let documents = crate::domain::disk_usage::classify::XdgDirs::current(&home).documents;
    if documents.is_dir() {
        documents
    } else {
        home
    }
}

/// Writes through a sibling temporary file so a failed export never leaves a
/// truncated file at the chosen path.
pub fn write(path: &Path, records: &[ExportedApp]) -> Result<()> {
    let contents = render(records, ExportFormat::from_path(path));
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(".scope-export-")
        .tempfile_in(parent)
        .with_context(|| format!("Couldn't write to {}", parent.display()))?;
    file.write_all(contents.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("Couldn't save {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::{InstallScope, PackageSource};

    fn app(source: PackageSource, id: &str, name: &str, version: &str) -> InstalledPackage {
        let mut pkg = InstalledPackage::new(source, id);
        pkg.name = name.into();
        pkg.version = version.into();
        pkg.app_kind = AppKind::Gui;
        pkg
    }

    #[test]
    fn exports_fedora_package_identity_and_display_version() {
        let mut pkg = app(
            PackageSource::Dnf,
            "vim-minimal",
            "Vim",
            "2:9.2.1514-1.fc45",
        );
        pkg.display_version = Some("9.2.1514".into());
        let rows = records([&pkg]);
        assert_eq!(rows[0].source, "dnf");
        assert_eq!(rows[0].package_id, "vim-minimal");
        assert_eq!(rows[0].version, "9.2.1514");
    }

    #[test]
    fn records_sort_by_source_then_name_and_keep_flatpak_scopes_apart() {
        let user = {
            let mut pkg = InstalledPackage::new_scoped(
                PackageSource::Flatpak,
                "org.gimp.GIMP",
                InstallScope::User,
            );
            pkg.name = "GIMP".into();
            pkg
        };
        let system = {
            let mut pkg = InstalledPackage::new_scoped(
                PackageSource::Flatpak,
                "org.gimp.GIMP",
                InstallScope::System,
            );
            pkg.name = "GIMP".into();
            pkg
        };
        let packages = [
            app(PackageSource::Snap, "zoom", "zoom", "1"),
            app(PackageSource::Apt, "vlc", "vlc", "3"),
            system,
            app(PackageSource::Apt, "firefox", "Firefox", "128"),
            user,
        ];
        let ids: Vec<_> = records(&packages)
            .into_iter()
            .map(|r| format!("{}:{}:{}", r.source, r.scope.unwrap_or("-"), r.package_id))
            .collect();
        assert_eq!(
            ids,
            [
                "apt:-:firefox",
                "apt:-:vlc",
                "flatpak:system:org.gimp.GIMP",
                "flatpak:user:org.gimp.GIMP",
                "snap:-:zoom",
            ]
        );
    }

    #[test]
    fn path_based_ids_omit_the_home_directory() {
        let packages = [
            app(
                PackageSource::AppImage,
                "/home/alice/AppImages/tool.appimage",
                "Tool",
                "1",
            ),
            app(
                PackageSource::Desktop,
                "/home/alice/.local/share/applications/thing.desktop",
                "Thing",
                "",
            ),
        ];
        let exported = records(&packages);
        for format in [ExportFormat::Csv, ExportFormat::Json, ExportFormat::Text] {
            let text = render(&exported, format);
            assert!(!text.contains("/home/alice"), "{text}");
            assert!(text.contains("tool.appimage"));
            assert!(text.contains("thing.desktop"));
        }
    }

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        let mut pkg = app(PackageSource::Apt, "evil", "=HYPERLINK(\"x\"), now", "-1");
        pkg.display_name = None;
        let csv = render(&records([&pkg]), ExportFormat::Csv);
        assert_eq!(
            csv,
            "name,source,package_id,version,scope,kind\n\
             \"'=HYPERLINK(\"\"x\"\"), now\",apt,evil,'-1,,gui\n"
        );
    }

    #[test]
    fn json_and_text_list_display_names_and_versions() {
        let mut pkg = InstalledPackage::new_scoped(
            PackageSource::Flatpak,
            "org.example.App",
            InstallScope::User,
        );
        pkg.name = "org.example.App".into();
        pkg.display_name = Some("Example\nApp".into());
        pkg.version = "2.0".into();
        let exported = records([&pkg]);

        let json: serde_json::Value =
            serde_json::from_str(&render(&exported, ExportFormat::Json)).unwrap();
        assert_eq!(json[0]["name"], "Example\nApp");
        assert_eq!(json[0]["scope"], "user");
        assert_eq!(json[0]["kind"], "unknown");

        assert_eq!(
            render(&exported, ExportFormat::Text),
            "Example App (flatpak user: org.example.App) 2.0\n"
        );
    }

    #[test]
    fn format_follows_the_chosen_extension() {
        assert_eq!(
            ExportFormat::from_path(Path::new("a.JSON")),
            ExportFormat::Json
        );
        assert_eq!(
            ExportFormat::from_path(Path::new("a.txt")),
            ExportFormat::Text
        );
        assert_eq!(
            ExportFormat::from_path(Path::new("a.csv")),
            ExportFormat::Csv
        );
        assert_eq!(
            ExportFormat::from_path(Path::new("apps")),
            ExportFormat::Csv
        );
    }

    #[test]
    fn write_replaces_the_target_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("apps.json");
        std::fs::write(&path, "old").unwrap();
        write(
            &path,
            &records([&app(PackageSource::Apt, "vlc", "VLC", "3")]),
        )
        .unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json[0]["package_id"], "vlc");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn default_file_name_is_a_dated_csv() {
        let name = default_file_name(std::time::UNIX_EPOCH);
        assert_eq!(name, "scope-apps-1970-01-01.csv");
    }
}
