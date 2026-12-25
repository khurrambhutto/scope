pub mod app_data;
pub mod desktop;
pub mod elf;
pub mod extract;
pub mod hashes;
pub mod icon;
pub mod install;
#[cfg(test)]
mod live_tests;
pub mod managed;
pub mod metadata;
pub mod operations;
mod replacement;
mod squashfs;
mod staging;
mod stale;
mod transaction;
pub mod updates;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppImageInstallation {
    pub path: PathBuf,
    pub launcher: PathBuf,
    pub launchers: Vec<PathBuf>,
    pub icons: Vec<PathBuf>,
    pub size: u64,
    pub modified_ns: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_info: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<updates::AppImageUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    pub home: PathBuf,
    pub appimages: PathBuf,
    pub applications: PathBuf,
}

impl Roots {
    pub fn current() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .context("HOME is not set")?;
        let applications =
            crate::domain::system::xdg_base_dir(&home, "XDG_DATA_HOME", ".local/share")
                .join("applications");
        Ok(Self::new(home, applications))
    }

    pub fn new(home: PathBuf, applications: PathBuf) -> Self {
        Self {
            appimages: home.join("AppImages"),
            home,
            applications,
        }
    }

    pub fn icons(&self) -> PathBuf {
        self.appimages.join(".icons")
    }

    /// `~/AppImages` is a real directory directly in HOME. HOME itself may be
    /// a symlink, so both sides are compared in canonical form.
    pub fn appimages_dir_is_direct(&self) -> bool {
        matches!(
            (self.appimages.canonicalize(), self.home.canonicalize()),
            (Ok(dir), Ok(home)) if dir == home.join("AppImages")
        )
    }

    /// `~/AppImages/.icons` is a real directory inside a direct `~/AppImages`.
    pub fn icons_dir_is_direct(&self) -> bool {
        self.appimages_dir_is_direct()
            && matches!(
                (self.icons().canonicalize(), self.home.canonicalize()),
                (Ok(dir), Ok(home)) if dir == home.join("AppImages/.icons")
            )
    }

    pub fn is_managed_location(&self, path: &Path) -> bool {
        path.is_absolute()
            && path.parent() == Some(self.appimages.as_path())
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.starts_with('.'))
            && path.components().all(|component| {
                matches!(
                    component,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            })
    }

    pub fn verify_owned_file(&self, path: &Path) -> Result<()> {
        if !self.is_managed_location(path) {
            bail!("Scope only manages AppImages kept directly in ~/AppImages");
        }
        if !self.appimages_dir_is_direct() {
            bail!("Scope cannot manage a symlinked AppImages directory");
        }
        if !self.is_owned_regular(path) {
            bail!("{} is not a regular file owned by you", path.display());
        }
        if elf::appimage_type(path) != Some(elf::AppImageType::Two) {
            bail!("{} is no longer a valid AppImage", path.display());
        }
        Ok(())
    }

    pub(super) fn is_owned_regular(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(home) = std::fs::metadata(&self.home) else {
            return false;
        };
        std::fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.uid() == home.uid())
    }
}

pub fn identity(path: &Path) -> Result<(u64, u128)> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("{} is no longer present", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok((metadata.len(), modified))
}

pub fn host_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armhf",
        _ => "unknown",
    }
}

fn fuse2_available() -> bool {
    [
        "/usr/lib/x86_64-linux-gnu",
        "/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/lib/aarch64-linux-gnu",
        "/usr/lib64",
        "/usr/lib",
        "/lib",
    ]
    .iter()
    .any(|dir| Path::new(dir).join("libfuse.so.2").exists())
}

/// A dynamically linked runtime loads libfuse.so.2; the static type 2
/// runtime only needs `fusermount3` (or `fusermount`) and `/dev/fuse`.
pub fn fuse_note(runtime: &elf::RuntimeInfo) -> Option<String> {
    if runtime.dynamic {
        return (!fuse2_available()).then(|| {
            let package = if crate::domain::rpm::fedora() {
                "fuse-libs"
            } else {
                "libfuse2t64"
            };
            format!("FUSE 2 ({package}) is not installed. This AppImage needs it to start.")
        });
    }
    let fusermount =
        crate::domain::system::which("fusermount3") || crate::domain::system::which("fusermount");
    (!fusermount || !Path::new("/dev/fuse").exists()).then(|| {
        "FUSE (the fuse3 package) is not available. This AppImage needs it to start.".into()
    })
}

const USERNS_RESTRICTION: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

/// Electron AppImages ship `chrome-sandbox`; when Ubuntu restricts
/// unprivileged user namespaces their sandbox cannot start. Scope only notes
/// this; it never adds `--no-sandbox` or writes AppArmor profiles.
pub fn sandbox_note(chrome_sandbox: bool, args: &[String]) -> Option<String> {
    let restricted = std::fs::read_to_string(USERNS_RESTRICTION).is_ok_and(|v| v.trim() == "1");
    sandbox_note_for(chrome_sandbox, restricted, args)
}

fn sandbox_note_for(chrome_sandbox: bool, restricted: bool, args: &[String]) -> Option<String> {
    (chrome_sandbox && restricted && !args.iter().any(|arg| arg == "--no-sandbox"))
        .then(|| "This app may not start because Ubuntu restricts its sandbox.".into())
}

pub async fn refresh_launchers(roots: &Roots, on_line: &(dyn Fn(&str) + Send + Sync)) {
    if !crate::domain::system::which("update-desktop-database") {
        return;
    }
    let dir = roots.applications.to_string_lossy().into_owned();
    let program = crate::domain::system::abs("update-desktop-database");
    if let Ok(out) = crate::domain::system::capture_output(
        &program,
        &["-q", &dir],
        std::time::Duration::from_secs(30),
    )
    .await
    {
        if !out.success {
            on_line(
                "[scope] update-desktop-database reported an error; the menu may refresh later",
            );
        }
    }
}

#[cfg(test)]
pub(crate) fn test_roots(dir: &Path) -> Roots {
    let roots = Roots::new(dir.to_path_buf(), dir.join(".local/share/applications"));
    std::fs::create_dir_all(roots.icons()).unwrap();
    std::fs::create_dir_all(&roots.applications).unwrap();
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_location_is_a_visible_direct_child_of_appimages() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let apps = &roots.appimages;
        assert!(roots.is_managed_location(&apps.join("app.appimage")));
        assert!(!roots.is_managed_location(&apps.join(".scope-update/app.appimage")));
        assert!(!roots.is_managed_location(&apps.join(".hidden.appimage")));
        assert!(!roots.is_managed_location(&apps.join("sub/app.appimage")));
        assert!(!roots.is_managed_location(&apps.join("../AppImages/app.appimage")));
        assert!(!roots.is_managed_location(&dir.path().join("Downloads/app.appimage")));
        assert!(!roots.is_managed_location(Path::new("AppImages/app.appimage")));
    }

    #[test]
    fn owned_file_must_be_a_regular_type_two_appimage() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let app = roots.appimages.join("app.appimage");
        std::fs::write(&app, elf::test_appimage("", b"hsqs")).unwrap();
        assert!(roots.verify_owned_file(&app).is_ok());

        let link = roots.appimages.join("link.appimage");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        assert!(roots.verify_owned_file(&link).is_err());

        std::fs::write(&app, b"not an appimage").unwrap();
        assert!(roots.verify_owned_file(&app).is_err());
    }

    #[test]
    fn sandbox_note_needs_the_helper_the_restriction_and_no_opt_out() {
        assert!(sandbox_note_for(true, true, &[]).is_some());
        assert!(sandbox_note_for(true, true, &["--no-sandbox".into()]).is_none());
        assert!(sandbox_note_for(false, true, &[]).is_none());
        assert!(sandbox_note_for(true, false, &[]).is_none());
    }

    #[test]
    fn static_runtimes_are_not_told_to_install_libfuse2() {
        let runtime = elf::RuntimeInfo {
            payload_offset: 0,
            update_info: None,
            architecture: "x86_64",
            dynamic: false,
        };
        if let Some(note) = fuse_note(&runtime) {
            assert!(!note.contains("libfuse2"), "{note}");
        }
    }

    #[test]
    fn a_symlinked_home_still_manages_its_icons() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        test_roots(&real);
        let link = dir.path().join("home");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let roots = Roots::new(link.clone(), link.join(".local/share/applications"));
        assert!(roots.appimages_dir_is_direct());
        assert!(roots.icons_dir_is_direct());
        let app = roots.appimages.join("demo.appimage");
        std::fs::write(&app, elf::test_appimage("", b"hsqs")).unwrap();
        assert!(roots.verify_owned_file(&app).is_ok());
    }

    #[test]
    fn a_symlinked_appimages_directory_is_not_a_managed_root() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let app = roots.appimages.join("demo.appimage");
        std::fs::write(&app, elf::test_appimage("", b"hsqs")).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::rename(&roots.appimages, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &roots.appimages).unwrap();
        assert!(roots.verify_owned_file(&app).is_err());
    }
}

mod uninstall_cleanup;
