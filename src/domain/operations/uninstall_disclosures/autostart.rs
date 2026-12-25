use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use super::{read_bounded, shell_hooks, InstalledPackage, PackageSource};
use crate::domain::appimage::desktop::{exec_program, DesktopFile, LaunchSettings};

pub(super) fn remains(
    config: &Path,
    pkg: &InstalledPackage,
    commands: &[PathBuf],
    search: &[PathBuf],
    apt_files: Option<&str>,
) -> bool {
    let dir = config.join("autostart");
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let targets = Targets {
        paths: commands
            .iter()
            .map(PathBuf::as_path)
            .chain(apt_files.unwrap_or_default().lines().map(Path::new))
            .collect(),
        names: shell_hooks::command_names(commands, search),
        root: pkg
            .extracted_installation
            .as_ref()
            .map(|app| app.root.as_path()),
        flatpak: (pkg.source == PackageSource::Flatpak).then_some(&pkg.package_id),
    };
    entries.take(256).flatten().any(|entry| {
        let path = entry.path();
        path.extension().is_some_and(|ext| ext == "desktop")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && read_bounded(&path, 64 * 1024).is_some_and(|text| targets.matches(&text))
    })
}

#[derive(Default)]
struct Targets<'a> {
    paths: HashSet<&'a Path>,
    names: Vec<String>,
    root: Option<&'a Path>,
    flatpak: Option<&'a str>,
}

impl Targets<'_> {
    fn matches(&self, text: &str) -> bool {
        let Ok(file) = DesktopFile::parse_strict(text) else {
            return false;
        };
        if file
            .entry("Hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            return false;
        }
        ["Exec", "TryExec"].into_iter().filter_map(|key| file.entry(key)).any(|exec| {
            let Some(program) = exec_program(exec) else { return false };
            let path = Path::new(&program);
            if self.names.contains(&program) || self.paths.contains(path) {
                return true;
            }
            if self.root.is_some_and(|root| path != root && path.starts_with(root)
                && !path.components().any(|c| c == Component::ParentDir)) {
                return true;
            }
            self.flatpak.is_some_and(|id| {
                matches!(program.as_str(), "flatpak" | "/usr/bin/flatpak" | "/bin/flatpak")
                    && matches!(LaunchSettings::from_exec(exec).args.as_slice(), [run, app, ..] if run == "run" && app == id)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_main_entry_program_and_exact_flatpak_id() {
        let targets = Targets {
            paths: [Path::new("/opt/My App"), Path::new("/snap/bin/demo.agent")].into(),
            root: Some(Path::new("/home/me/.local/opt/Handy")),
            flatpak: Some("org.example.App"),
            ..Default::default()
        };
        let matches = |body: &str| targets.matches(&format!("[Desktop Entry]\n{body}\n"));
        for body in [
            "Exec=env A=x \"/opt/My App\" %U",
            "TryExec=/snap/bin/demo.agent",
            "Exec=/home/me/.local/opt/Handy/usr/bin/handy",
            "Exec=/usr/bin/flatpak run org.example.App --start",
        ] {
            assert!(matches(body), "{body}");
        }
        for body in [
            "Hidden=true\nExec=/snap/bin/demo.agent",
            "Exec=other /snap/bin/demo.agent",
            "Exec=flatpak run org.example.AppBeta",
            "Exec=/home/me/.local/opt/Handy/../other",
            "[Desktop Action Other]\nExec=/snap/bin/demo.agent",
        ] {
            assert!(!matches(body), "{body}");
        }
    }

    #[test]
    fn skips_other_providers_links_and_large_files() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path();
        let dir = config.join("autostart");
        std::fs::create_dir(&dir).unwrap();
        let entry = dir.join("demo.desktop");
        let pkg = InstalledPackage::new(PackageSource::Apt, "demo");
        let check = || {
            remains(
                config,
                &pkg,
                &["/usr/bin/demo".into()],
                &[config.to_owned()],
                Some("/opt/demo/bin/private"),
            )
        };
        let body = "[Desktop Entry]\nExec=demo";
        std::fs::write(&entry, body).unwrap();
        assert!(check());
        std::fs::write(config.join("demo"), "").unwrap();
        assert!(!check());
        std::fs::write(&entry, "[Desktop Entry]\nExec=/opt/demo/bin/private").unwrap();
        assert!(check());
        std::fs::rename(&entry, config.join("target")).unwrap();
        std::os::unix::fs::symlink(config.join("target"), &entry).unwrap();
        std::fs::write(
            dir.join("large.desktop"),
            format!(
                "[Desktop Entry]\nExec=/usr/bin/demo\n#{}",
                "x".repeat(65536)
            ),
        )
        .unwrap();
        assert!(!check());
    }
}
