//! Finds and opens the app-menu launcher that a finished install added.
//!
//! Lookup is read-only and bounded. Opening goes through `gio launch` with the
//! launcher's absolute path, only after an explicit click; Scope never runs a
//! launcher's `Exec` line itself.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::domain::operations::{OperationPlan, OperationTarget};

const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
const SYSTEM_APPLICATIONS: &str = "/usr/share/applications";

/// The visible launcher of a just-installed package or AppImage, if any.
pub async fn find(plan: &OperationPlan) -> Option<PathBuf> {
    match &plan.target {
        OperationTarget::DebInstall { plan: install } => {
            let files = package_files(&install.package_id).await?;
            let candidates = system_launchers(&files)
                .into_iter()
                .filter(|path| visible_launcher(path, Path::new(SYSTEM_APPLICATIONS)))
                .collect::<Vec<_>>();
            preferred(&candidates, bare_name(&install.package_id)).cloned()
        }
        OperationTarget::AppImageInstall { plan: install } => {
            let parent = install.launcher.parent()?;
            visible_launcher(&install.launcher, parent).then(|| install.launcher.clone())
        }
        _ => None,
    }
}

/// Starts the app the launcher describes.
pub async fn launch(launcher: &Path) -> Result<(), String> {
    let parent = launcher
        .parent()
        .ok_or_else(|| "This app's launcher is no longer available.".to_string())?;
    if !launcher.is_absolute() || !visible_launcher(launcher, parent) {
        return Err("This app's launcher is no longer available.".into());
    }
    let mut command = Command::new(crate::domain::system::abs("gio"));
    command
        .arg("launch")
        .arg(launcher)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(LAUNCH_TIMEOUT, command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(_)) => Err("The app could not be opened.".into()),
        Ok(Err(error)) => Err(format!("The app could not be opened: {error}")),
        Err(_) => Err("Opening the app timed out.".into()),
    }
}

async fn package_files(package_id: &str) -> Option<String> {
    let output = crate::domain::system::capture_output_env(
        "dpkg-query",
        &["-L", "--", package_id],
        &[("LC_ALL", "C")],
        QUERY_TIMEOUT,
    )
    .await
    .ok()?;
    output.success.then_some(output.stdout)
}

/// Launchers dpkg lists directly inside the system applications directory.
fn system_launchers(files: &str) -> Vec<PathBuf> {
    let root = Path::new(SYSTEM_APPLICATIONS);
    let mut launchers = files
        .lines()
        .map(Path::new)
        .filter(|path| {
            path.parent() == Some(root)
                && path
                    .extension()
                    .is_some_and(|extension| extension == "desktop")
        })
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    launchers.sort();
    launchers.dedup();
    launchers
}

/// A regular, non-symlinked application launcher shown in the app menu that
/// stays directly inside `directory`.
fn visible_launcher(path: &Path, directory: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    let (Ok(canonical), Ok(directory)) = (path.canonicalize(), directory.canonicalize()) else {
        return false;
    };
    if canonical.parent() != Some(directory.as_path()) {
        return false;
    }
    crate::domain::desktop_entries::parse_launcher(path).is_some_and(|app| app.menu_visible)
}

fn bare_name(package_id: &str) -> &str {
    package_id.split(':').next().unwrap_or(package_id)
}

/// Prefers the launcher named after the package, then a reverse-DNS launcher
/// ending in it, then the first one in path order.
fn preferred<'a>(candidates: &'a [PathBuf], package: &str) -> Option<&'a PathBuf> {
    let stem = |path: &PathBuf| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default()
    };
    let package = package.to_ascii_lowercase();
    candidates
        .iter()
        .find(|path| stem(path) == package)
        .or_else(|| {
            candidates
                .iter()
                .find(|path| stem(path).rsplit('.').next() == Some(package.as_str()))
        })
        .or_else(|| candidates.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_system_launchers_are_candidates() {
        let files = "/.\n/usr\n/usr/share/applications\n/usr/share/applications/code.desktop\n\
            /usr/share/applications/code-url-handler.desktop\n\
            /usr/share/applications/nested/evil.desktop\n/usr/share/code/code\n\
            /opt/app/share/applications/other.desktop\n/usr/share/applications/readme.txt\n";
        assert_eq!(
            system_launchers(files),
            [
                PathBuf::from("/usr/share/applications/code-url-handler.desktop"),
                PathBuf::from("/usr/share/applications/code.desktop"),
            ]
        );
    }

    #[test]
    fn launcher_named_after_the_package_wins() {
        let candidates = [
            PathBuf::from("/usr/share/applications/code-url-handler.desktop"),
            PathBuf::from("/usr/share/applications/code.desktop"),
        ];
        assert_eq!(preferred(&candidates, "code"), Some(&candidates[1]));

        let reverse_dns = [
            PathBuf::from("/usr/share/applications/com.example.helper.desktop"),
            PathBuf::from("/usr/share/applications/com.example.Viewer.desktop"),
        ];
        assert_eq!(preferred(&reverse_dns, "viewer"), Some(&reverse_dns[1]));
        assert_eq!(preferred(&reverse_dns, "other"), Some(&reverse_dns[0]));
        assert_eq!(preferred(&[], "other"), None);
    }

    #[test]
    fn foreign_architecture_suffix_is_ignored_for_matching() {
        assert_eq!(bare_name("demo:i386"), "demo");
        assert_eq!(bare_name("demo"), "demo");
    }

    #[test]
    fn hidden_symlinked_or_escaping_launchers_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("applications");
        std::fs::create_dir(&apps).unwrap();
        let visible = apps.join("demo.desktop");
        std::fs::write(
            &visible,
            "[Desktop Entry]\nType=Application\nName=Demo\nExec=/usr/bin/true\n",
        )
        .unwrap();
        assert!(visible_launcher(&visible, &apps));

        let hidden = apps.join("hidden.desktop");
        std::fs::write(
            &hidden,
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/usr/bin/true\nNoDisplay=true\n",
        )
        .unwrap();
        assert!(!visible_launcher(&hidden, &apps));

        let outside = root.path().join("outside.desktop");
        std::fs::copy(&visible, &outside).unwrap();
        let link = apps.join("link.desktop");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(!visible_launcher(&link, &apps));
        assert!(!visible_launcher(&apps.join("missing.desktop"), &apps));
    }
}
