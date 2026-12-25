use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::desktop::{self, LaunchSettings};
use super::extract::{self, Metadata};
use super::staging::{self, Method, Progress};
use super::transaction::{self, PreparedFile, Replaced};
use super::{managed, AppImageInstallation, Roots};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallPlan {
    pub source: PathBuf,
    pub source_size: u64,
    pub source_modified_ns: u128,
    #[serde(default)]
    pub source_device: u64,
    #[serde(default)]
    pub source_inode: u64,
    #[serde(default)]
    pub source_owner: u32,
    pub source_sha256: String,
    pub name: String,
    #[serde(default)]
    pub metadata: crate::domain::install_metadata::InstallMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub destination: PathBuf,
    pub launcher: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Box<AppImageInstallation>>,
    pub move_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_source: Option<String>,
    pub notes: Vec<String>,
}

pub async fn preview(source: &Path) -> Result<InstallPlan> {
    preview_with(&Roots::current()?, source).await
}

async fn preview_with(roots: &Roots, source: &Path) -> Result<InstallPlan> {
    super::stale::sweep(roots).await;
    let source = std::path::absolute(source)?;
    let (source_device, source_inode, source_size, source_modified_ns, source_owner) =
        staging::path_identity(&source)
            .with_context(|| format!("{} could not be opened", source.display()))?;
    let integrations = managed::discover(roots);
    if integrations.contains_key(&source) {
        bail!("This AppImage is already installed. Find it in the list to update or remove it.");
    }
    let meta = extract::read(&source).await?;
    let host = super::host_architecture();
    if meta.runtime.architecture != host && meta.runtime.architecture != "unknown" {
        bail!(
            "This AppImage is built for {}, but this computer is {host}.",
            meta.runtime.architecture
        );
    }
    let hashed = source.clone();
    let source_sha256 = tokio::task::spawn_blocking(move || super::hashes::sha256(&hashed))
        .await
        .context("Hash worker stopped")??;

    let mut installed: Vec<&PathBuf> = integrations.keys().collect();
    installed.sort();
    for path in installed {
        let Ok((size, _)) = super::identity(path) else {
            continue;
        };
        if size == source_size
            && super::hashes::digests(path).is_ok_and(|d| d.sha256 == source_sha256)
        {
            bail!("This AppImage is already installed as {}.", path.display());
        }
    }
    let replacement = super::replacement::find(roots, &integrations, &meta).await;

    let in_place = roots.is_managed_location(&source);
    let (destination, launcher) = match &replacement {
        Some(existing) => (
            existing.installation.path.clone(),
            existing.installation.launcher.clone(),
        ),
        None if in_place => {
            let stem = source
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                source.clone(),
                roots.applications.join(format!("{stem}.desktop")),
            )
        }
        None => free_names(roots, &meta)?,
    };
    if replacement.is_none() && launcher.exists() {
        bail!(
            "A launcher already exists at {}. Remove it before installing.",
            launcher.display()
        );
    }
    let icon = meta.icon.as_ref().map(|icon| {
        let stem = destination
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        roots.icons().join(format!("{stem}.{}", icon.extension))
    });

    let mut notes = Vec::new();
    if let Some(existing) = &replacement {
        notes.push(super::replacement::version_note(
            existing.version.as_deref(),
            meta.version.as_deref(),
            &existing.installation.path,
        )?);
    }
    let update_source = match meta.runtime.update_info.as_deref() {
        None => {
            notes.push(
                "This AppImage does not publish update information, so Scope cannot update it."
                    .into(),
            );
            None
        }
        Some(info) => match super::updates::Source::parse(info) {
            Ok(source) => Some(source.describe()),
            Err(error) => {
                notes.push(format!("{error}; Scope cannot update it."));
                None
            }
        },
    };
    notes.extend(super::fuse_note(&meta.runtime));
    let launch_args = match &replacement {
        Some(existing) => desktop::DesktopFile::read_strict(&existing.installation.launcher)
            .ok()
            .and_then(|file| file.entry("Exec").map(desktop::unescape))
            .map(|exec| LaunchSettings::from_exec(&exec).args)
            .unwrap_or_default(),
        None => {
            LaunchSettings::from_exec(&desktop::unescape(
                meta.launcher.entry("Exec").unwrap_or(""),
            ))
            .args
        }
    };
    notes.extend(super::sandbox_note(meta.chrome_sandbox, &launch_args));

    let homepage = [
        "X-AppImage-Homepage",
        "X-AppImage-Website",
        "X-Website",
        "Homepage",
    ]
    .into_iter()
    .find_map(|key| meta.launcher.entry(key));
    let mut metadata = crate::domain::install_metadata::InstallMetadata::new(
        meta.launcher
            .entry("Comment")
            .or_else(|| meta.launcher.entry("GenericName")),
        homepage,
    );
    if let Some(icon) = &meta.icon {
        metadata = metadata.with_icon(&icon.bytes, icon.extension);
    }

    Ok(InstallPlan {
        move_source: source != destination,
        source,
        source_size,
        source_modified_ns,
        source_device,
        source_inode,
        source_owner,
        source_sha256,
        name: meta.name,
        metadata,
        version: meta.version,
        destination,
        launcher,
        icon,
        replaces: replacement.map(|found| Box::new(found.installation)),
        update_source,
        notes,
    })
}

fn free_names(roots: &Roots, meta: &Metadata) -> Result<(PathBuf, PathBuf)> {
    let base = slug(&meta.name);
    let mut candidates = vec![base.clone()];
    if let Some(version) = &meta.version {
        candidates.push(format!("{base}_{}", slug(&version.replace('.', "_"))));
    }
    candidates.extend((1..100).map(|i| format!("{base}_{i}")));
    for stem in candidates {
        let destination = roots.appimages.join(format!("{stem}.appimage"));
        let launcher = roots.applications.join(format!("{stem}.desktop"));
        if std::fs::symlink_metadata(&destination).is_err()
            && std::fs::symlink_metadata(&launcher).is_err()
        {
            return Ok((destination, launcher));
        }
    }
    bail!("Could not find a free file name in ~/AppImages")
}

pub fn slug(name: &str) -> String {
    let slug: String = name
        .to_lowercase()
        .replace(' ', "_")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        .take(64)
        .collect();
    let slug = slug.trim_matches('.').to_string();
    if slug.is_empty() {
        "appimage".into()
    } else {
        slug
    }
}

pub fn revalidate(plan: &InstallPlan) -> Result<()> {
    if !staging::same_identity(staging::path_identity(&plan.source)?, source_identity(plan)) {
        bail!("The AppImage changed since the preview. Open it again.");
    }
    let roots = Roots::current()?;
    match &plan.replaces {
        Some(existing) => managed::verify(&roots, existing)?,
        None => {
            if plan.destination != plan.source && plan.destination.exists() {
                bail!(
                    "{} already exists. Open the AppImage again.",
                    plan.destination.display()
                );
            }
            if plan.launcher.exists() {
                bail!(
                    "{} already exists. Open the AppImage again.",
                    plan.launcher.display()
                );
            }
        }
    }
    Ok(())
}

fn source_identity(plan: &InstallPlan) -> staging::SourceIdentity {
    (
        plan.source_device,
        plan.source_inode,
        plan.source_size,
        plan.source_modified_ns,
        plan.source_owner,
    )
}

/// Installs the previewed AppImage. `on_progress` receives a stage label and,
/// while bytes are being read, the completed fraction.
pub async fn apply(
    plan: &InstallPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
    on_progress: Progress<'_>,
) -> Result<String> {
    let result = apply_with(&Roots::current()?, plan, on_line, on_progress).await;
    if result.is_err() && plan.move_source && crate::domain::system::trash::is_missing(&plan.source)
    {
        return result.context(
            "The opened AppImage could not be returned; look for it in a hidden .scope-install folder in ~/AppImages",
        );
    }
    result
}

async fn apply_with(
    roots: &Roots,
    plan: &InstallPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
    on_progress: Progress<'_>,
) -> Result<String> {
    std::fs::create_dir_all(&roots.appimages)?;
    std::fs::create_dir_all(&roots.applications)?;
    if !roots.appimages_dir_is_direct() {
        bail!("Scope cannot install into a symlinked AppImages directory");
    }
    let file_name = plan
        .source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staged = staging::stage(&roots.appimages, plan, on_progress).await?;
    on_progress("Verifying", None);
    let meta = match extract::read_named(&staged.read_path, &file_name).await {
        Ok(meta) if meta.name == plan.name => meta,
        Ok(_) => bail!("The AppImage changed since the preview. Open it again."),
        Err(error) => return Err(error),
    };
    on_line("[scope] read the AppImage launcher and icon");
    on_progress("Adding to app menu", None);
    let replaced = integrate_prepared(
        roots,
        staged.file,
        &meta,
        &Target {
            destination: plan.destination.clone(),
            launcher: plan.launcher.clone(),
            replaces: plan.replaces.as_deref(),
        },
        on_line,
    )
    .await?;
    super::hashes::remember(&plan.destination, staged.identity, staged.digests);

    let mut warnings = Vec::new();
    if let Some(existing) = &plan.replaces {
        for previous in replaced.into_iter().filter(|r| r.path == existing.path) {
            match crate::domain::system::trash::trash_as(&previous.backup_file(), &existing.path)
                .await
            {
                Ok(()) => on_line("[scope] moved the replaced version to Trash"),
                Err(error) => warnings.push(format!(
                    "The replaced version could not be moved to Trash ({error:#}); it is kept in {}.",
                    previous.keep().display()
                )),
            }
        }
    }
    match staged.method {
        Method::Moved => on_line("[scope] moved the original into ~/AppImages"),
        Method::InPlace => {}
        Method::Copied if plan.move_source => match trash_original(plan).await {
            Ok(()) => on_line("[scope] moved the opened original to Trash"),
            Err(error) => warnings.push(format!(
                "The original at {} was left in place: {error:#}",
                plan.source.display()
            )),
        },
        Method::Copied => {}
    }
    super::refresh_launchers(roots, on_line).await;
    let mut message = format!("{} was installed to ~/AppImages", plan.name);
    for warning in warnings {
        on_line(&format!("[scope] {warning}"));
        message.push_str(". ");
        message.push_str(&warning);
    }
    Ok(message)
}

/// After a copy, the opened original goes to Trash only if it is still the
/// exact file the preview checked.
async fn trash_original(plan: &InstallPlan) -> Result<()> {
    if !staging::same_identity(staging::path_identity(&plan.source)?, source_identity(plan)) {
        bail!("it changed after it was opened");
    }
    crate::domain::system::trash::trash(&plan.source).await
}

pub(super) struct Target<'a> {
    pub destination: PathBuf,
    pub launcher: PathBuf,
    pub replaces: Option<&'a AppImageInstallation>,
}

/// Copies `source` (already verified to have `expected_sha256`) into place
/// and writes its launcher and icon. Used by updates.
pub(super) async fn integrate(
    roots: &Roots,
    source: &Path,
    expected_sha256: &str,
    meta: &Metadata,
    target: &Target<'_>,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> Result<()> {
    std::fs::create_dir_all(&roots.appimages)?;
    std::fs::create_dir_all(&roots.applications)?;
    if !roots.appimages_dir_is_direct() {
        bail!("Scope cannot install into a symlinked AppImages directory");
    }
    if source == target.destination {
        bail!("The AppImage is already at its destination");
    }
    let source_path = source.to_path_buf();
    let destination = target.destination.clone();
    let expected = expected_sha256.to_string();
    let replace = target.replaces.is_some();
    let (file, digests, identity) = tokio::task::spawn_blocking(move || {
        PreparedFile::appimage(&source_path, &destination, &expected, replace, &|_| {})
    })
    .await
    .context("Install worker stopped")??;
    integrate_prepared(roots, Some(file), meta, target, on_line).await?;
    super::hashes::remember(&target.destination, identity, digests);
    Ok(())
}

/// Writes the launcher and icon and commits the staged AppImage (if any)
/// last. Returns the files that were replaced, whose backups the caller may
/// keep or move to Trash.
async fn integrate_prepared(
    roots: &Roots,
    appimage: Option<PreparedFile>,
    meta: &Metadata,
    target: &Target<'_>,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> Result<Vec<Replaced>> {
    let launcher_identity = target
        .replaces
        .map(|existing| super::identity(&existing.launcher))
        .transpose()?;
    let previous = match target.replaces {
        Some(existing) => Some(
            desktop::DesktopFile::read_strict(&existing.launcher)?
                .entry("Exec")
                .map(|exec| LaunchSettings::from_exec(&desktop::unescape(exec)))
                .unwrap_or_default(),
        ),
        None => None,
    };

    let icon = meta.icon.as_ref().map(|icon| {
        let stem = target
            .destination
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        roots.icons().join(format!("{stem}.{}", icon.extension))
    });
    let text = desktop::integrated_launcher(
        &meta.launcher,
        &target.destination,
        icon.as_deref(),
        meta.version.as_deref(),
        previous.as_ref(),
    )?;
    let mut files = Vec::new();
    if let (Some(icon), Some(metadata)) = (&icon, &meta.icon) {
        if super::icon::validate(&metadata.bytes) != Some(metadata.extension) {
            bail!("The AppImage icon is not a valid PNG or SVG");
        }
        std::fs::create_dir_all(roots.icons())?;
        if !roots.icons_dir_is_direct() {
            bail!("Scope cannot install into a symlinked AppImage icon directory");
        }
        let replace = target
            .replaces
            .is_some_and(|existing| existing.icons.contains(icon));
        files.push(PreparedFile::bytes(icon, &metadata.bytes, replace)?);
    }
    files.push(PreparedFile::bytes(
        &target.launcher,
        text.as_bytes(),
        target.replaces.is_some(),
    )?);
    files.extend(appimage);
    let replaces = target.replaces.cloned();
    let roots_for_commit = roots.clone();
    let replaced = tokio::task::spawn_blocking(move || {
        if let Some(existing) = &replaces {
            managed::verify(&roots_for_commit, existing)?;
            if Some(super::identity(&existing.launcher)?) != launcher_identity {
                bail!("The AppImage launch settings changed during installation. Try again.");
            }
        }
        transaction::commit(files)
    })
    .await
    .context("Install worker stopped")??;
    on_line(&format!("[scope] placed {}", target.destination.display()));
    on_line(&format!(
        "[scope] wrote launcher {}",
        target.launcher.display()
    ));

    if let Some(existing) = target.replaces {
        for old in existing
            .icons
            .iter()
            .filter(|old| Some(*old) != icon.as_ref())
        {
            let _ = crate::domain::system::trash::trash(old).await;
        }
    }
    Ok(replaced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::appimage::{elf, test_roots};

    #[test]
    fn slugs_follow_gear_lever_naming() {
        assert_eq!(slug("T3 Code (Nightly)"), "t3_code_nightly");
        assert_eq!(slug("OpenResearch"), "openresearch");
        assert_eq!(slug("../.."), "appimage");
        assert_eq!(slug("Ünïcode App"), "ncode_app");
    }

    fn meta(name: &str, version: Option<&str>) -> Metadata {
        Metadata {
            runtime: elf::RuntimeInfo {
                payload_offset: 0,
                update_info: None,
                architecture: "x86_64",
                dynamic: false,
            },
            launcher: desktop::DesktopFile::parse(&format!(
                "[Desktop Entry]\nType=Application\nName={name}\nExec=AppRun %U\nIcon=demo\n"
            )),
            desktop_id: "demo.desktop".into(),
            name: name.into(),
            version: version.map(str::to_string),
            icon: Some(extract::Icon {
                bytes: crate::domain::appimage::icon::test_png(16, 16),
                extension: "png",
            }),
            chrome_sandbox: false,
        }
    }

    #[test]
    fn free_names_skip_existing_files_and_launchers() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let m = meta("Demo App", Some("1.2"));
        assert_eq!(
            free_names(&roots, &m).unwrap().0,
            roots.appimages.join("demo_app.appimage")
        );
        std::fs::write(roots.appimages.join("demo_app.appimage"), b"x").unwrap();
        assert_eq!(
            free_names(&roots, &m).unwrap().0,
            roots.appimages.join("demo_app_1_2.appimage")
        );
        std::fs::write(roots.applications.join("demo_app_1_2.desktop"), b"x").unwrap();
        assert_eq!(
            free_names(&roots, &m).unwrap().0,
            roots.appimages.join("demo_app_1.appimage")
        );
    }

    #[tokio::test]
    async fn integrate_places_file_icon_and_a_discoverable_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let source = dir.path().join("Demo-1.2-x86_64.AppImage");
        std::fs::write(&source, elf::test_appimage("", b"hsqs")).unwrap();
        let sha = super::super::hashes::compute(&source).unwrap().sha256;
        let target = Target {
            destination: roots.appimages.join("demo_app.appimage"),
            launcher: roots.applications.join("demo_app.desktop"),
            replaces: None,
        };

        integrate(
            &roots,
            &source,
            &sha,
            &meta("Demo App", Some("1.2")),
            &target,
            &|_| {},
        )
        .await
        .unwrap();

        assert!(
            source.exists(),
            "the caller removes the source after success"
        );
        let found = managed::discover(&roots);
        let integration = &found[&target.destination];
        assert_eq!(integration.launcher, target.launcher);
        assert_eq!(integration.version.as_deref(), Some("1.2"));
        assert!(roots.icons().join("demo_app.png").exists());
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&target.destination)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[tokio::test]
    async fn integrate_refuses_bytes_that_differ_from_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let source = dir.path().join("demo.AppImage");
        std::fs::write(&source, elf::test_appimage("", b"hsqs")).unwrap();
        let target = Target {
            destination: roots.appimages.join("demo.appimage"),
            launcher: roots.applications.join("demo.desktop"),
            replaces: None,
        };
        let result = integrate(
            &roots,
            &source,
            &"0".repeat(64),
            &meta("Demo", None),
            &target,
            &|_| {},
        )
        .await;
        assert!(result.is_err());
        assert!(!target.destination.exists());
        assert!(!target.launcher.exists());
    }

    #[tokio::test]
    async fn failed_icon_preparation_keeps_the_previous_appimage_and_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let roots = test_roots(dir.path());
        let source = dir.path().join("demo.AppImage");
        std::fs::write(&source, elf::test_appimage("old", b"hsqs")).unwrap();
        let mut target = Target {
            destination: roots.appimages.join("demo_app.appimage"),
            launcher: roots.applications.join("demo_app.desktop"),
            replaces: None,
        };
        let hash = super::super::hashes::compute(&source).unwrap().sha256;
        integrate(
            &roots,
            &source,
            &hash,
            &meta("Demo App", Some("1.2")),
            &target,
            &|_| {},
        )
        .await
        .unwrap();
        let original = std::fs::read(&target.destination).unwrap();
        let launcher = std::fs::read(&target.launcher).unwrap();
        let integration = managed::discover(&roots)
            .remove(&target.destination)
            .unwrap();
        let existing = managed::installation(&roots, &target.destination, &integration).unwrap();
        target.replaces = Some(&existing);
        std::fs::write(&source, elf::test_appimage("new", b"hsqs-new")).unwrap();
        let hash = super::super::hashes::compute(&source).unwrap().sha256;
        let mut updated = meta("Demo App", Some("2.0"));
        *updated.icon.as_mut().unwrap() = extract::Icon {
            bytes: b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec(),
            extension: "svg",
        };
        std::fs::create_dir(roots.icons().join("demo_app.svg")).unwrap();
        assert!(
            integrate(&roots, &source, &hash, &updated, &target, &|_| {})
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&target.destination).unwrap(), original);
        assert_eq!(std::fs::read(&target.launcher).unwrap(), launcher);
    }

    fn opened_fixture(dir: &Path, desktop: &str) -> Option<(Roots, PathBuf)> {
        let roots = test_roots(dir);
        let png = crate::domain::appimage::icon::test_png(64, 64);
        let fixture = dir.join("fixture");
        std::fs::create_dir_all(&fixture).unwrap();
        let built = extract::test_bundle(
            &fixture,
            &[("demo.desktop", desktop.as_bytes()), ("demo.png", &png)],
            &[],
        )?;
        let downloads = dir.join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let opened = downloads.join("Demo-3.1-x86_64.AppImage");
        std::fs::rename(built, &opened).unwrap();
        Some((roots, opened))
    }

    const BUNDLED: &str = "[Desktop Entry]\nType=Application\nName=Demo App\nExec=AppRun --flag %U\nIcon=demo\nPath=/tmp\nStartupWMClass=demo\n";

    #[tokio::test]
    async fn an_opened_file_on_the_same_filesystem_is_moved_in_with_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let Some((roots, opened)) = opened_fixture(dir.path(), BUNDLED) else {
            return;
        };
        let original = std::fs::read(&opened).unwrap();
        let plan = preview_with(&roots, &opened).await.unwrap();
        assert!(plan.move_source);
        assert_eq!(plan.version.as_deref(), Some("3.1"));
        assert_eq!(plan.destination, roots.appimages.join("demo_app.appimage"));
        let labels = std::sync::Mutex::new(Vec::new());
        let message = apply_with(&roots, &plan, &|_| {}, &|label, _| {
            labels.lock().unwrap().push(label.to_string())
        })
        .await
        .unwrap();
        assert_eq!(message, "Demo App was installed to ~/AppImages");
        assert!(!opened.exists(), "the original was moved, not copied");
        assert_eq!(std::fs::read(&plan.destination).unwrap(), original);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&plan.destination)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let launcher = std::fs::read_to_string(&plan.launcher).unwrap();
        assert!(!launcher.contains("Path="), "{launcher}");
        assert!(managed::discover(&roots).contains_key(&plan.destination));
        assert_eq!(
            super::super::hashes::digests(&plan.destination)
                .unwrap()
                .sha256,
            plan.source_sha256
        );
        let labels = labels.lock().unwrap();
        assert!(labels.iter().any(|l| l == "Verifying"), "{labels:?}");
        assert!(
            labels.iter().any(|l| l == "Adding to app menu"),
            "{labels:?}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&roots.appimages)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".scope-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn a_failed_install_returns_the_moved_original() {
        let dir = tempfile::tempdir().unwrap();
        let Some((roots, opened)) = opened_fixture(dir.path(), BUNDLED) else {
            return;
        };
        let original = std::fs::read(&opened).unwrap();
        let plan = preview_with(&roots, &opened).await.unwrap();
        std::fs::write(&plan.launcher, b"appeared after the preview").unwrap();
        assert!(apply_with(&roots, &plan, &|_| {}, &|_, _| {})
            .await
            .is_err());
        assert_eq!(std::fs::read(&opened).unwrap(), original);
        assert!(!plan.destination.exists());
        assert!(std::fs::read_dir(&roots.appimages)
            .unwrap()
            .flatten()
            .all(|e| !e
                .file_name()
                .to_string_lossy()
                .starts_with(".scope-install-")));
    }

    #[tokio::test]
    async fn changed_bytes_are_refused_and_the_original_stays() {
        let dir = tempfile::tempdir().unwrap();
        let Some((roots, opened)) = opened_fixture(dir.path(), BUNDLED) else {
            return;
        };
        let mut plan = preview_with(&roots, &opened).await.unwrap();
        plan.source_sha256 = "0".repeat(64);
        assert!(apply_with(&roots, &plan, &|_| {}, &|_, _| {})
            .await
            .is_err());
        assert!(opened.exists());
        assert!(!plan.destination.exists());
        assert!(!plan.launcher.exists());
    }

    fn installed(roots: &Roots, name: &str, extra: &str) -> PathBuf {
        let app = roots.appimages.join("demo_app.appimage");
        std::fs::write(&app, elf::test_appimage("", b"hsqs")).unwrap();
        std::fs::write(
            roots.applications.join("demo_app.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName={name}\nExec={}\nX-AppImage-Version=2.0\n{extra}",
                app.display()
            ),
        )
        .unwrap();
        app
    }

    #[tokio::test]
    async fn a_matching_name_alone_installs_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        let Some((roots, opened)) = opened_fixture(dir.path(), BUNDLED) else {
            return;
        };
        let existing = installed(&roots, "Demo App", "");
        let plan = preview_with(&roots, &opened).await.unwrap();
        assert!(plan.replaces.is_none());
        assert_ne!(plan.destination, existing);
        assert_eq!(
            plan.destination,
            roots.appimages.join("demo_app_3_1.appimage")
        );
    }

    #[tokio::test]
    async fn a_shared_window_class_replaces_and_blocks_downgrades() {
        let dir = tempfile::tempdir().unwrap();
        let Some((roots, opened)) = opened_fixture(dir.path(), BUNDLED) else {
            return;
        };
        let existing = installed(&roots, "Demo App", "StartupWMClass=demo\n");
        let plan = preview_with(&roots, &opened).await.unwrap();
        assert_eq!(
            plan.replaces.as_ref().map(|r| r.path.clone()),
            Some(existing.clone())
        );
        assert_eq!(plan.destination, existing);
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("2.0") && n.contains("3.1")),
            "{:?}",
            plan.notes
        );

        std::fs::write(
            roots.applications.join("demo_app.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=Demo App\nExec={}\nX-AppImage-Version=10.0\nStartupWMClass=demo\n",
                existing.display()
            ),
        )
        .unwrap();
        let error = preview_with(&roots, &opened).await.unwrap_err().to_string();
        assert!(error.contains("older"), "{error}");
    }
}
