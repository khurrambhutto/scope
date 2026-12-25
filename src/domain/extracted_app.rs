use std::future::Future;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::domain::appimage::desktop::{exec_program, unescape, DesktopFile};
use crate::domain::operations::OperationResult;
use crate::domain::system::trash::is_missing;

mod layout;
mod links;
mod ownership;
use links::LinkIdentity;
use ownership::{check_mounts, collect_launchers, validate_tree};

const ENTRY_LIMIT: usize = 100_000;
const WALK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct Roots {
    pub home: PathBuf,
    pub applications: PathBuf,
    pub other_applications: Vec<PathBuf>,
    pub processes: PathBuf,
}

impl Roots {
    pub fn current() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("HOME is missing or relative")?;
        let applications =
            crate::domain::system::xdg_base_dir(&home, "XDG_DATA_HOME", ".local/share")
                .join("applications");
        let others = std::env::var_os("XDG_DATA_DIRS")
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let mut other_applications = Vec::new();
        for base in std::env::split_paths(&others) {
            if !base.is_absolute() {
                bail!("XDG_DATA_DIRS contains a relative location");
            }
            let path = base.join("applications");
            if path != applications && !other_applications.contains(&path) {
                other_applications.push(path);
            }
        }
        Ok(Self {
            home,
            applications,
            other_applications,
            processes: "/proc".into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    device: u64,
    inode: u64,
    owner: u32,
    length: u64,
    modified: i64,
    modified_ns: i64,
}

impl Identity {
    pub(crate) fn owner(&self) -> u32 {
        self.owner
    }

    pub(crate) fn read(path: &Path) -> Result<Self> {
        let m = path
            .symlink_metadata()
            .with_context(|| format!("Cannot inspect {}", path.display()))?;
        if !(m.is_dir() || m.is_file()) || path.canonicalize()? != path {
            bail!(
                "{} is linked or not an ordinary file/directory",
                path.display()
            );
        }
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            owner: m.uid(),
            length: m.len(),
            modified: m.mtime(),
            modified_ns: m.mtime_nsec(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedInstallation {
    pub root: PathBuf,
    pub executable: PathBuf,
    pub launcher: PathBuf,
    pub launchers: Vec<PathBuf>,
    pub name: String,
    pub version: String,
    home: PathBuf,
    applications: PathBuf,
    identities: Vec<(PathBuf, Identity)>,
    #[serde(default)]
    links: Vec<(PathBuf, LinkIdentity)>,
}

impl ExtractedInstallation {
    /// Command links in `~/.local/bin` that point into the installation.
    pub fn links(&self) -> impl Iterator<Item = &Path> {
        self.links.iter().map(|(path, _)| path.as_path())
    }

    fn expected(&self, path: &Path) -> Option<Expected> {
        self.identities
            .iter()
            .find(|(original, _)| original == path)
            .map(|(_, identity)| Expected::Object(identity.clone()))
            .or_else(|| {
                self.links
                    .iter()
                    .find(|(original, _)| original == path)
                    .map(|(_, identity)| Expected::Link(identity.clone()))
            })
    }
}

enum Expected {
    Object(Identity),
    Link(LinkIdentity),
}

impl Expected {
    fn matches(&self, candidate: &Path) -> Result<()> {
        let same = match self {
            Self::Object(identity) => &Identity::read(candidate)? == identity,
            Self::Link(identity) => &LinkIdentity::read(candidate)? == identity,
        };
        if !same {
            bail!("The extracted object changed before Trash");
        }
        Ok(())
    }
}

pub fn discover(desktop_file: &Path) -> Result<ExtractedInstallation> {
    discover_with_roots(&Roots::current()?, desktop_file)
}

pub fn discover_with_roots(roots: &Roots, desktop_file: &Path) -> Result<ExtractedInstallation> {
    let home = Identity::read(&roots.home)?;
    if desktop_file.parent() != Some(roots.applications.as_path()) {
        bail!(
            "Only a launcher directly in your applications directory can manage an extracted app"
        );
    }
    let launcher_id = Identity::read(desktop_file)?;
    if launcher_id.owner != home.owner || !desktop_file.is_file() {
        bail!("The extracted app launcher is not owned by you");
    }
    let desktop = DesktopFile::read(desktop_file)?;
    let executable = target(&desktop).context("Launcher does not directly name an executable")?;
    let layout = layout::locate(&roots.home, &executable)?;
    let root = layout.root.clone();
    let root_id = Identity::read(&root)?;
    let executable_id = Identity::read(&executable)?;
    if !root.is_dir()
        || !executable.is_file()
        || executable_id.owner != home.owner
        || root_id.owner != home.owner
        || root_id.device != home.device
        || executable_id.device != home.device
        || executable.symlink_metadata()?.mode() & 0o111 == 0
    {
        bail!("The extracted installation is not an owned executable tree on your home filesystem");
    }
    let name = desktop
        .entry("Name")
        .filter(|name| !name.trim().is_empty())
        .context("Launcher has no application name")?
        .to_string();
    let bundled = layout.check(&name)?;
    check_mounts(roots, &root)?;
    validate_tree(&root, home.owner, home.device)?;
    let mut launchers = collect_launchers(roots, &root, &executable, home.owner)?;
    launchers.sort();
    if !launchers.contains(&desktop_file.to_path_buf()) {
        bail!("Launcher ownership changed");
    }
    let links = links::collect(roots, &root, home.owner)?;
    let mut identities = vec![(root.clone(), root_id), (executable.clone(), executable_id)];
    identities.extend(bundled.metadata);
    for path in &launchers {
        identities.push((path.clone(), Identity::read(path)?));
    }
    identities.sort_by(|a, b| a.0.cmp(&b.0));
    identities.dedup_by(|a, b| a.0 == b.0);
    let version = desktop
        .entry("X-AppImage-Version")
        .map(str::to_owned)
        .and_then(|version| crate::domain::app_bundle::clean_version(Some(version)))
        .or(bundled.version)
        .unwrap_or_default();
    Ok(ExtractedInstallation {
        root,
        executable,
        launcher: desktop_file.into(),
        launchers,
        name,
        version,
        home: roots.home.clone(),
        applications: roots.applications.clone(),
        identities,
        links,
    })
}

fn target(file: &DesktopFile) -> Option<PathBuf> {
    if file.entry("Type") != Some("Application") {
        return None;
    }
    let path = PathBuf::from(exec_program(&unescape(file.entry("Exec")?))?);
    if !path.is_absolute() {
        return None;
    }
    if file
        .entry("TryExec")
        .filter(|value| !value.is_empty())
        .is_some_and(|value| Path::new(&unescape(value)) != path)
    {
        return None;
    }
    Some(path)
}

pub fn verify(installation: &ExtractedInstallation) -> Result<()> {
    verify_with_roots(&Roots::current()?, installation)
}

pub fn verify_with_roots(roots: &Roots, installation: &ExtractedInstallation) -> Result<()> {
    if installation.home != roots.home || installation.applications != roots.applications {
        bail!("Extracted installation context changed");
    }
    let fresh = discover_with_roots(roots, &installation.launcher)?;
    if &fresh != installation {
        bail!("Extracted installation changed since preview; rescan first");
    }
    Ok(())
}

pub async fn uninstall(
    installation: &ExtractedInstallation,
    review: &crate::domain::app_data::CleanupPlan,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    let acknowledged = match crate::domain::app_data::extracted_process_review(review, installation)
    {
        Ok(acknowledged) => acknowledged,
        Err(error) => return OperationResult::failed(error.to_string()),
    };
    let roots = match Roots::current() {
        Ok(roots) => roots,
        Err(error) => return OperationResult::failed(error.to_string()),
    };
    remove(
        &roots,
        installation,
        acknowledged,
        |path| {
            let expected = installation.expected(&path);
            async move {
                let expected = expected.context("Reviewed extracted-file identity is missing")?;
                crate::domain::system::trash::trash_checked(&path, move |candidate| {
                    expected.matches(candidate)
                })
                .await
            }
        },
        on_line,
    )
    .await
}

async fn remove<F, Fut>(
    roots: &Roots,
    installation: &ExtractedInstallation,
    acknowledged: &[String],
    trash: F,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult
where
    F: Fn(PathBuf) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    if let Err(error) = verify_with_roots(roots, installation) {
        return OperationResult::failed(error.to_string());
    }
    if let Err(error) = crate::domain::app_data::processes::check_extracted(
        installation,
        &roots.home,
        &roots.processes,
        acknowledged,
    ) {
        return OperationResult::failed(error.to_string());
    }
    if let Err(error) = trash(installation.root.clone()).await {
        return OperationResult::failed(format!(
            "Could not move the extracted app to Trash: {error}"
        ));
    }
    if !is_missing(&installation.root) {
        return OperationResult::failed(
            "The installation path remains or cannot be verified after Trash; cleanup stopped.",
        );
    }
    let mut warnings = Vec::new();
    on_line(&format!(
        "[scope] moved {} to Trash",
        installation.root.display()
    ));
    for launcher in installation
        .launchers
        .iter()
        .map(PathBuf::as_path)
        .chain(installation.links())
    {
        if installation
            .expected(launcher)
            .is_none_or(|expected| expected.matches(launcher).is_err())
        {
            warnings.push(format!(
                "Skipped {}: it changed during uninstall",
                launcher.display()
            ));
            continue;
        }
        match trash(launcher.to_path_buf()).await {
            Err(error) => warnings.push(format!("{}: {error}", launcher.display())),
            Ok(()) if !is_missing(launcher) => warnings.push(format!(
                "{} remains or cannot be verified after Trash",
                launcher.display()
            )),
            Ok(()) => {}
        }
    }
    for warning in &warnings {
        on_line(warning);
    }
    OperationResult {
        success: true,
        message: "The extracted app was moved to Trash.".into(),
        logs: String::new(),
        exit_code: Some(0),
        warnings,
        cleanup: Vec::new(),
    }
}

#[cfg(test)]
mod tests;
