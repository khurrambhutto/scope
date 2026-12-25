//! Read-only uninstall preview disclosures for effects outside the reviewed data
//! choices: background services an APT package runs, Snap-managed data that
//! leaves with the snap, and shell startup lines that still run the removed
//! commands. They are informational and never block or change the plan.

mod autostart;
mod shell_hooks;
mod system_services;

use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::domain::package::{InstallScope, InstalledPackage, PackageSource};
use crate::domain::snap_details::{RemovalEffect, SnapDetails};

/// Disclosures for `pkg`, in the order the preview shows them.
pub(super) async fn collect(pkg: &InstalledPackage, snap: Option<&SnapDetails>) -> Vec<String> {
    let pkg = pkg.clone();
    let snap = snap.cloned();
    tokio::task::spawn_blocking(move || {
        let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
        else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let apt_files = (pkg.source == PackageSource::Apt)
            .then(|| crate::domain::package_files::PackageFiles::default().list(&pkg.package_id));
        if let Some(files) = &apt_files {
            lines.extend(system_services::disclosures(
                Path::new("/"),
                files,
                &maintainer_scripts(&pkg.package_id),
            ));
        }
        if let Some(details) = &snap {
            lines.extend(snap_data(details, &home, &pkg.package_id));
        }
        let files = shell_hooks::Files {
            config: crate::domain::system::xdg_base_dir(&home, "XDG_CONFIG_HOME", ".config"),
            home: home.clone(),
        };
        let commands = commands(&pkg, &home, apt_files.as_deref());
        let search = search_dirs(&home);
        lines.extend(shell_hooks::disclosures(&files, &commands, &search));
        if autostart::remains(
            &files.config,
            &pkg,
            &commands,
            &search,
            apt_files.as_deref(),
        ) {
            lines.push("A startup entry for this app will remain.".into());
        }
        lines
    })
    .await
    .unwrap_or_default()
}

/// Executables the package itself exposes as commands.
fn commands(pkg: &InstalledPackage, home: &Path, apt_files: Option<&str>) -> Vec<PathBuf> {
    if let Some(tool) = &pkg.tool_installation {
        return tool.executables.clone();
    }
    if let Some(app) = &pkg.appimage_installation {
        return vec![app.path.clone()];
    }
    match pkg.source {
        PackageSource::Apt => apt_files
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .filter(|path| {
                path.parent().is_some_and(|dir| {
                    [
                        "/usr/bin",
                        "/usr/sbin",
                        "/bin",
                        "/sbin",
                        "/usr/games",
                        "/usr/local/bin",
                    ]
                    .iter()
                    .any(|bin| dir == Path::new(bin))
                })
            })
            .collect(),
        PackageSource::Snap => snap_commands(Path::new("/snap/bin"), &pkg.package_id),
        PackageSource::Flatpak => {
            let exports = match pkg.install_scope {
                Some(InstallScope::User) => {
                    crate::domain::system::xdg_base_dir(home, "XDG_DATA_HOME", ".local/share")
                        .join("flatpak")
                }
                Some(InstallScope::System) => PathBuf::from("/var/lib/flatpak"),
                None => return Vec::new(),
            };
            vec![exports.join("exports/bin").join(&pkg.package_id)]
        }
        _ => Vec::new(),
    }
}

/// `/snap/bin/<name>` and its `<name>.<app>` commands.
fn snap_commands(bin: &Path, name: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(bin) else {
        return Vec::new();
    };
    let prefix = format!("{name}.");
    entries
        .take(20_000)
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|file| file.to_str())
                .is_some_and(|file| file == name || file.starts_with(&prefix))
        })
        .collect()
}

/// Directories where another installation could still provide a command.
fn search_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.extend([
        home.join(".local/bin"),
        home.join(".cargo/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/snap/bin"),
    ]);
    dirs.retain(|dir| dir.is_absolute());
    dirs.sort();
    dirs.dedup();
    dirs
}

fn maintainer_scripts(package_id: &str) -> String {
    let info = Path::new("/var/lib/dpkg/info");
    let base = crate::domain::apt::base_name(package_id);
    let mut text = String::new();
    for script in ["prerm", "postrm"] {
        if let Some(found) = [package_id, base]
            .iter()
            .find_map(|name| read_bounded(&info.join(format!("{name}.{script}")), 1024 * 1024))
        {
            text.push_str(&found);
            text.push('\n');
        }
    }
    text
}

/// "Removes app data in ~/snap/<name> and /var/snap/<name>." for the managed
/// directories the details mark as removed by Snap and that exist now.
fn snap_data(details: &SnapDetails, home: &Path, name: &str) -> Option<String> {
    let places = [
        home.join("snap").join(name),
        Path::new("/var/snap").join(name),
    ];
    let present: Vec<String> = places
        .iter()
        .filter(|path| {
            details.items.iter().any(|item| {
                item.effect == RemovalEffect::RemovedBySnap
                    && item.location.as_deref().map(Path::new) == Some(path.as_path())
            }) && path.symlink_metadata().is_ok()
        })
        .map(|path| match path.strip_prefix(home) {
            Ok(relative) => format!("~/{}", relative.display()),
            Err(_) => path.display().to_string(),
        })
        .collect();
    (!present.is_empty()).then(|| {
        format!(
            "Removes app data in {}. Snap normally keeps a recovery snapshot.",
            present.join(" and ")
        )
    })
}

/// A regular file's text up to `limit` bytes, following symlinks. Opened
/// non-blocking so a FIFO or device can't stall the preview.
fn read_bounded(path: &Path, limit: u64) -> Option<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snap_details::{DetailItem, Measurement};

    fn details(paths: &[&Path]) -> SnapDetails {
        SnapDetails {
            summary: None,
            warnings: Vec::new(),
            items: paths
                .iter()
                .map(|path| DetailItem {
                    label: "Your managed data".into(),
                    location: Some(path.display().to_string()),
                    size: Measurement::unknown("x"),
                    effect: RemovalEffect::RemovedBySnap,
                })
                .collect(),
        }
    }

    #[test]
    fn snap_disclosure_mentions_only_existing_managed_data() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("snap/paperling-test");
        let system = Path::new("/var/snap/paperling-test");
        assert_eq!(
            snap_data(&details(&[&data, system]), home.path(), "paperling-test"),
            None
        );
        std::fs::create_dir_all(&data).unwrap();
        assert_eq!(
            snap_data(&details(&[&data, system]), home.path(), "paperling-test").as_deref(),
            Some("Removes app data in ~/snap/paperling-test. Snap normally keeps a recovery snapshot.")
        );
        let mut unverified = details(&[&data]);
        unverified.items[0].effect = RemovalEffect::Unverified;
        assert_eq!(snap_data(&unverified, home.path(), "paperling-test"), None);
    }

    #[test]
    fn snap_commands_are_the_snap_name_and_its_apps() {
        let bin = tempfile::tempdir().unwrap();
        for name in ["paperling", "paperling.helper", "paperling-other", "other"] {
            std::fs::write(bin.path().join(name), "").unwrap();
        }
        let mut found = snap_commands(bin.path(), "paperling");
        found.sort();
        assert_eq!(
            found,
            [
                bin.path().join("paperling"),
                bin.path().join("paperling.helper")
            ]
        );
    }

    #[test]
    fn apt_commands_are_files_directly_in_bin_directories() {
        let pkg = InstalledPackage::new(PackageSource::Apt, "anydesk");
        let files = "/usr\n/usr/bin\n/usr/bin/anydesk\n/usr/bin/sub/x\n/usr/share/anydesk/files/init/anydesk\n";
        assert_eq!(
            commands(&pkg, Path::new("/home/u"), Some(files)),
            [PathBuf::from("/usr/bin/anydesk")]
        );
    }

    #[test]
    fn bounded_reads_reject_large_and_special_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, "abc").unwrap();
        assert_eq!(read_bounded(&path, 3).as_deref(), Some("abc"));
        assert_eq!(read_bounded(&path, 2), None);
        assert_eq!(read_bounded(dir.path(), 1024), None);
        assert_eq!(read_bounded(Path::new("/dev/null"), 1024), None);
    }
}
