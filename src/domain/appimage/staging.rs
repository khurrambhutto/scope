//! Brings an opened AppImage into `~/AppImages` with a single read: on the
//! same filesystem the file is renamed into a private staging directory and
//! hashed there; otherwise it is copied and hashed in one pass. Either way the
//! staged file is made executable through its open handle before commit.

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::hashes::{self, Digests};
use super::install::InstallPlan;
use super::transaction::{self, MovedSource, PreparedFile};

pub(super) type Progress<'a> = &'a (dyn Fn(&str, Option<f32>) + Send + Sync);

pub(super) enum Method {
    /// The original was renamed into staging; nothing is left to remove.
    Moved,
    /// The original was copied; it is moved to Trash after a successful install.
    Copied,
    /// The file was already at its destination.
    InPlace,
}

pub(super) struct Staged {
    pub file: Option<PreparedFile>,
    pub read_path: PathBuf,
    pub digests: Digests,
    /// `(size, mtime)` of the staged file, which the commit preserves.
    pub identity: (u64, u128),
    pub method: Method,
}

pub(super) async fn stage(
    appimages: &Path,
    plan: &InstallPlan,
    on_progress: Progress<'_>,
) -> Result<Staged> {
    let total = plan.source_size;
    let replace = plan.replaces.is_some();
    if plan.source == plan.destination {
        let source = plan.source.clone();
        let plan_identity = expected(plan);
        let sha = plan.source_sha256.clone();
        let (digests, identity) = with_progress("Verifying", total, on_progress, move |done| {
            verify_handle(&source, plan_identity, &sha, done)
        })
        .await?;
        return Ok(Staged {
            file: None,
            read_path: plan.source.clone(),
            digests,
            identity,
            method: Method::InPlace,
        });
    }
    if plan.move_source && plan.source_inode != 0 {
        let moved = MovedSource::take(
            &plan.source,
            appimages,
            (plan.source_device, plan.source_inode),
        )?;
        if let Some(moved) = moved {
            let plan_identity = expected(plan);
            let sha = plan.source_sha256.clone();
            let (moved, digests, identity) =
                with_progress("Verifying", total, on_progress, move |done| {
                    let (digests, identity) =
                        verify_handle(moved.path(), plan_identity, &sha, done)?;
                    Ok((moved, digests, identity))
                })
                .await?;
            let read_path = moved.path().to_path_buf();
            return Ok(Staged {
                file: Some(PreparedFile::moved(moved, &plan.destination, replace)?),
                read_path,
                digests,
                identity,
                method: Method::Moved,
            });
        }
    }
    let source = plan.source.clone();
    let destination = plan.destination.clone();
    let plan_identity = expected(plan);
    let sha = plan.source_sha256.clone();
    let (file, digests, identity) = with_progress("Copying", total, on_progress, move |done| {
        check_path_identity(&source, plan_identity)?;
        PreparedFile::appimage(&source, &destination, &sha, replace, &|n| {
            done.store(n, Ordering::Relaxed)
        })
    })
    .await?;
    Ok(Staged {
        read_path: file.staged_path().to_path_buf(),
        file: Some(file),
        digests,
        identity,
        method: Method::Copied,
    })
}

/// `(device, inode, size, mtime_ns, owner)` recorded at preview; device and
/// inode are zero for plans that did not record them.
pub(super) type SourceIdentity = (u64, u64, u64, u128, u32);

fn expected(plan: &InstallPlan) -> SourceIdentity {
    (
        plan.source_device,
        plan.source_inode,
        plan.source_size,
        plan.source_modified_ns,
        plan.source_owner,
    )
}

pub(super) fn path_identity(path: &Path) -> Result<SourceIdentity> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("{} is no longer present", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("{} is not a regular file", path.display());
    }
    Ok(identity_of(&metadata))
}

fn identity_of(metadata: &std::fs::Metadata) -> SourceIdentity {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        modified,
        metadata.uid(),
    )
}

/// Device and inode are compared only when the plan recorded them.
pub(super) fn same_identity(found: SourceIdentity, expected: SourceIdentity) -> bool {
    let (dev, ino, size, modified, owner) = expected;
    (found.2, found.3, found.4) == (size, modified, owner)
        && (ino == 0 || (found.0, found.1) == (dev, ino))
}

fn check_path_identity(path: &Path, expected: SourceIdentity) -> Result<()> {
    if !same_identity(path_identity(path)?, expected) {
        bail!("The AppImage changed since the preview. Open it again.");
    }
    Ok(())
}

/// Hashes the file through one open handle, checks it against the preview,
/// then makes it executable with fchmod on that same handle.
fn verify_handle(
    path: &Path,
    expected: SourceIdentity,
    sha256: &str,
    done: &AtomicU64,
) -> Result<(Digests, (u64, u128))> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .with_context(|| format!("Could not open {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() || !same_identity(identity_of(&metadata), expected) {
        bail!("The AppImage changed since the preview. Open it again.");
    }
    let digests = hashes::stream(&file, |_| Ok(()), &|n| done.store(n, Ordering::Relaxed))?;
    if digests.sha256 != sha256 {
        bail!("The AppImage changed since the preview. Nothing was installed.");
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    let identity = transaction::handle_identity(&file)?;
    Ok((digests, identity))
}

/// Runs blocking work while reporting `done / total` every 100 ms.
async fn with_progress<T: Send + 'static>(
    label: &str,
    total: u64,
    on_progress: Progress<'_>,
    work: impl FnOnce(&AtomicU64) -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = Arc::new(AtomicU64::new(0));
    let counter = done.clone();
    let mut task = tokio::task::spawn_blocking(move || work(&counter));
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    let fraction = |bytes: u64| Some((bytes as f64 / total.max(1) as f64).min(1.0) as f32);
    loop {
        tokio::select! {
            result = &mut task => {
                let result = result.context("Install worker stopped")?;
                if result.is_ok() {
                    on_progress(label, Some(1.0));
                }
                return result;
            }
            _ = ticker.tick() => on_progress(label, fraction(done.load(Ordering::Relaxed))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_ignores_device_and_inode_only_when_unrecorded() {
        let found = (1, 2, 3, 4, 5);
        assert!(same_identity(found, (1, 2, 3, 4, 5)));
        assert!(same_identity(found, (0, 0, 3, 4, 5)));
        assert!(!same_identity(found, (1, 9, 3, 4, 5)));
        assert!(!same_identity(found, (1, 2, 3, 4, 6)));
        assert!(!same_identity(found, (1, 2, 3, 7, 5)));
    }

    #[tokio::test]
    async fn progress_reaches_completion() {
        let seen = std::sync::Mutex::new(Vec::new());
        let value = with_progress(
            "Copying",
            10,
            &|label, fraction| seen.lock().unwrap().push((label.to_string(), fraction)),
            |done| {
                done.store(10, Ordering::Relaxed);
                Ok(7)
            },
        )
        .await
        .unwrap();
        assert_eq!(value, 7);
        assert_eq!(
            seen.lock().unwrap().last(),
            Some(&("Copying".to_string(), Some(1.0)))
        );
    }
}
