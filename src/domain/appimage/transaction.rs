use std::io::Write as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use super::hashes::Digests;

pub(super) struct PreparedFile {
    path: PathBuf,
    staged: Staged,
    previous: Option<PreviousFile>,
}

enum Staged {
    Temp(tempfile::NamedTempFile),
    Moved(MovedSource),
}

struct PreviousFile {
    directory: tempfile::TempDir,
    identity: (u64, u64, u64, i64, i64),
}

/// A file that was replaced by a successful commit. Its previous contents
/// stay in a private backup until this value is dropped or the backup is
/// moved elsewhere (for example to Trash).
pub(super) struct Replaced {
    pub path: PathBuf,
    backup: tempfile::TempDir,
}

impl Replaced {
    pub fn backup_file(&self) -> PathBuf {
        self.backup.path().join("previous")
    }

    /// Keeps the backup directory on disk and returns its path.
    pub fn keep(self) -> PathBuf {
        self.backup.keep()
    }
}

/// An opened AppImage renamed into a private staging directory beside its
/// destination, so installing it needs one read and no copy. Until it is
/// committed it is moved back to where it came from; it is never deleted.
pub(super) struct MovedSource {
    file: PathBuf,
    dir: PathBuf,
    origin: PathBuf,
    settled: bool,
}

impl MovedSource {
    /// Renames `origin` into a new private directory in `parent`, provided
    /// it is still the regular file with `expected` device and inode.
    /// Returns `None` when a rename is not possible (another filesystem,
    /// permissions), so the caller can copy instead.
    pub fn take(origin: &Path, parent: &Path, expected: (u64, u64)) -> Result<Option<Self>> {
        let metadata = std::fs::symlink_metadata(origin)
            .with_context(|| format!("{} is no longer present", origin.display()))?;
        if !metadata.file_type().is_file() || (metadata.dev(), metadata.ino()) != expected {
            bail!("The AppImage changed since the preview. Open it again.");
        }
        let name = origin
            .file_name()
            .context("The AppImage has no file name")?;
        let dir = tempfile::Builder::new()
            .prefix(".scope-install-")
            .tempdir_in(parent)?
            .keep();
        let file = dir.join(name);
        if let Err(error) = rename_noreplace(origin, &file) {
            let _ = std::fs::remove_dir(&dir);
            return match error.raw_os_error() {
                Some(code)
                    if code == rustix::io::Errno::XDEV.raw_os_error()
                        || code == rustix::io::Errno::ACCESS.raw_os_error()
                        || code == rustix::io::Errno::PERM.raw_os_error()
                        || code == rustix::io::Errno::ROFS.raw_os_error() =>
                {
                    Ok(None)
                }
                _ => Err(error).context("Could not move the AppImage into ~/AppImages"),
            };
        }
        let moved = Self {
            file,
            dir,
            origin: origin.to_path_buf(),
            settled: false,
        };
        let now = std::fs::symlink_metadata(&moved.file)?;
        if (now.dev(), now.ino()) != expected {
            bail!("The AppImage changed while it was moved. Open it again.");
        }
        Ok(Some(moved))
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Moves the file back to where it was opened from.
    pub fn restore(&mut self) -> Result<()> {
        if self.settled {
            return Ok(());
        }
        rename_noreplace(&self.file, &self.origin).with_context(|| {
            format!(
                "Could not return the AppImage to {}. It is kept at {}",
                self.origin.display(),
                self.file.display()
            )
        })?;
        self.settled = true;
        let _ = std::fs::remove_dir(&self.dir);
        Ok(())
    }
}

impl Drop for MovedSource {
    fn drop(&mut self) {
        // Best effort: on failure the file stays in its staging directory,
        // which the stale-staging sweep moves to Trash later.
        let _ = self.restore();
    }
}

fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        from,
        rustix::fs::CWD,
        to,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(std::io::Error::from)
}

fn file_identity(path: &Path) -> Result<(u64, u64, u64, i64, i64)> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        bail!("{} is no longer a regular file", path.display());
    }
    Ok((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    ))
}

fn previous_for(path: &Path, replace: bool) -> Result<Option<PreviousFile>> {
    let parent = path.parent().context("Installation path has no parent")?;
    std::fs::create_dir_all(parent)?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if replace && metadata.file_type().is_file() => {
            let backup = tempfile::Builder::new()
                .prefix(".scope-backup-")
                .tempdir_in(parent)?;
            std::fs::hard_link(path, backup.path().join("previous"))?;
            let identity = file_identity(&backup.path().join("previous"))?;
            Ok(Some(PreviousFile {
                directory: backup,
                identity,
            }))
        }
        Ok(_) => bail!("{} already exists or is not a regular file", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !replace => Ok(None),
        Err(error) => Err(error).with_context(|| format!("{} changed", path.display())),
    }
}

impl PreparedFile {
    fn new(path: &Path, replace: bool) -> Result<Self> {
        let previous = previous_for(path, replace)?;
        let parent = path.parent().context("Installation path has no parent")?;
        Ok(Self {
            path: path.to_path_buf(),
            staged: Staged::Temp(
                tempfile::Builder::new()
                    .prefix(".scope-install-")
                    .tempfile_in(parent)?,
            ),
            previous,
        })
    }

    pub(super) fn bytes(path: &Path, bytes: &[u8], replace: bool) -> Result<Self> {
        let mut prepared = Self::new(path, replace)?;
        let Staged::Temp(staged) = &mut prepared.staged else {
            unreachable!("new() stages a temporary file");
        };
        staged.write_all(bytes)?;
        finish(staged.as_file(), 0o644)?;
        Ok(prepared)
    }

    /// Copies `source` into a staged file beside `destination`, hashing it in
    /// the same pass. Returns the digests and the staged file's
    /// `(size, mtime)` identity, which the commit preserves.
    pub(super) fn appimage(
        source: &Path,
        destination: &Path,
        expected_sha256: &str,
        replace: bool,
        progress: &dyn Fn(u64),
    ) -> Result<(Self, Digests, (u64, u128))> {
        let mut prepared = Self::new(destination, replace)?;
        let Staged::Temp(staged) = &mut prepared.staged else {
            unreachable!("new() stages a temporary file");
        };
        let input = std::fs::File::open(source)?;
        let mut writer =
            std::io::BufWriter::with_capacity(super::hashes::BUFFER_BYTES, &mut *staged);
        let digests = super::hashes::stream(input, |chunk| writer.write_all(chunk), progress)?;
        writer.flush()?;
        drop(writer);
        if digests.sha256 != expected_sha256 {
            bail!("The AppImage changed since it was checked. Nothing was installed.");
        }
        finish(staged.as_file(), 0o755)?;
        let identity = handle_identity(staged.as_file())?;
        Ok((prepared, digests, identity))
    }

    pub(super) fn staged_path(&self) -> &Path {
        match &self.staged {
            Staged::Temp(file) => file.path(),
            Staged::Moved(moved) => moved.path(),
        }
    }

    /// Commits an AppImage that was already moved into staging and verified.
    pub(super) fn moved(source: MovedSource, destination: &Path, replace: bool) -> Result<Self> {
        if source.dir.parent() != destination.parent() {
            bail!("The staged AppImage is not beside its destination");
        }
        Ok(Self {
            path: destination.to_path_buf(),
            previous: previous_for(destination, replace)?,
            staged: Staged::Moved(source),
        })
    }
}

fn finish(file: &std::fs::File, mode: u32) -> Result<()> {
    // fchmod on the open handle: never follows a path that could change.
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn handle_identity(file: &std::fs::File) -> Result<(u64, u128)> {
    let metadata = file.metadata()?;
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok((metadata.len(), modified))
}

struct Completed {
    path: PathBuf,
    previous: Option<PreviousFile>,
    origin: Option<PathBuf>,
}

pub(super) fn commit(files: Vec<PreparedFile>) -> Result<Vec<Replaced>> {
    let mut completed: Vec<Completed> = Vec::new();
    for file in files {
        let PreparedFile {
            path,
            staged,
            previous,
        } = file;
        let mut origin = None;
        let result: Result<()> = (|| {
            if let Some(previous) = &previous {
                if file_identity(&path)? != previous.identity {
                    bail!("{} changed during installation. Try again.", path.display());
                }
            }
            match staged {
                Staged::Temp(staged) => {
                    if previous.is_some() {
                        staged.persist(&path)?;
                    } else {
                        staged.persist_noclobber(&path)?;
                    }
                }
                Staged::Moved(mut moved) => {
                    let placed = if previous.is_some() {
                        std::fs::rename(&moved.file, &path)
                    } else {
                        rename_noreplace(&moved.file, &path)
                    };
                    if let Err(error) = placed {
                        moved
                            .restore()
                            .map_err(|restore| anyhow::anyhow!("{error}. {restore:#}"))?;
                        return Err(error.into());
                    }
                    moved.settled = true;
                    let _ = std::fs::remove_dir(&moved.dir);
                    origin = Some(moved.origin.clone());
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => completed.push(Completed {
                path,
                previous,
                origin,
            }),
            Err(error) => {
                let mut problems =
                    vec![format!("Could not install {}: {:#}", path.display(), error)];
                for done in completed.into_iter().rev() {
                    problems.extend(roll_back(done));
                }
                bail!("{}", problems.join(". "));
            }
        }
    }
    Ok(completed
        .into_iter()
        .filter_map(|done| {
            done.previous.map(|previous| Replaced {
                path: done.path,
                backup: previous.directory,
            })
        })
        .collect())
}

fn roll_back(done: Completed) -> Vec<String> {
    let Completed {
        path,
        previous,
        origin,
    } = done;
    let mut problems = Vec::new();
    if let Some(origin) = &origin {
        // A moved original goes back where it was opened from, never deleted.
        if let Err(error) = rename_noreplace(&path, origin) {
            problems.push(format!(
                "Could not return {} to {}: {error}. It is kept at {}",
                path.display(),
                origin.display(),
                path.display()
            ));
            if let Some(backup) = previous {
                problems.push(format!(
                    "The replaced file is saved in {}",
                    backup.directory.keep().display()
                ));
            }
            return problems;
        }
    }
    let restore = match previous.as_ref() {
        Some(backup) => std::fs::rename(backup.directory.path().join("previous"), &path),
        None if origin.is_some() => Ok(()),
        None => std::fs::remove_file(&path),
    };
    if let Err(error) = restore {
        problems.push(format!("Could not restore {}: {error}", path.display()));
        if let Some(backup) = previous {
            problems.push(format!(
                "Original saved in {}",
                backup.directory.keep().display()
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_commit_restores_replaced_files_and_removes_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.desktop");
        let new = dir.path().join("icon.png");
        let blocked = dir.path().join("app.appimage");
        std::fs::write(&old, b"old launcher").unwrap();
        let files = vec![
            PreparedFile::bytes(&old, b"new launcher", true).unwrap(),
            PreparedFile::bytes(&new, b"new icon", false).unwrap(),
            PreparedFile::bytes(&blocked, b"new app", false).unwrap(),
        ];
        std::fs::write(&blocked, b"other app").unwrap();
        assert!(commit(files).is_err());
        assert_eq!(std::fs::read(&old).unwrap(), b"old launcher");
        assert!(!new.exists());
        assert_eq!(std::fs::read(&blocked).unwrap(), b"other app");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_file_changed_after_staging_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.desktop");
        std::fs::write(&path, b"old").unwrap();
        let staged = PreparedFile::bytes(&path, b"new", true).unwrap();
        std::fs::write(&path, b"rewritten by the app").unwrap();
        assert!(commit(vec![staged]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"rewritten by the app");
    }

    fn opened(dir: &Path) -> (PathBuf, PathBuf, (u64, u64)) {
        let downloads = dir.join("Downloads");
        let apps = dir.join("AppImages");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::create_dir_all(&apps).unwrap();
        let origin = downloads.join("Demo.AppImage");
        std::fs::write(&origin, b"app").unwrap();
        let m = std::fs::metadata(&origin).unwrap();
        (origin, apps, (m.dev(), m.ino()))
    }

    #[test]
    fn a_moved_original_returns_home_when_the_commit_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, apps, identity) = opened(dir.path());
        let moved = MovedSource::take(&origin, &apps, identity)
            .unwrap()
            .unwrap();
        assert!(!origin.exists());
        let launcher = apps.join("demo.desktop");
        let destination = apps.join("demo.appimage");
        let files = vec![
            PreparedFile::moved(moved, &destination, false).unwrap(),
            PreparedFile::bytes(&launcher, b"launcher", false).unwrap(),
        ];
        std::fs::write(&launcher, b"someone else's launcher").unwrap();
        assert!(commit(files).is_err());
        assert_eq!(std::fs::read(&origin).unwrap(), b"app");
        assert!(!destination.exists());
        assert_eq!(
            std::fs::read_dir(&apps).unwrap().count(),
            1,
            "staging removed"
        );
    }

    #[test]
    fn an_abandoned_move_is_restored_and_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, apps, identity) = opened(dir.path());
        let moved = MovedSource::take(&origin, &apps, identity)
            .unwrap()
            .unwrap();
        drop(moved);
        assert_eq!(std::fs::read(&origin).unwrap(), b"app");
        assert_eq!(std::fs::read_dir(&apps).unwrap().count(), 0);

        let changed = MovedSource::take(&origin, &apps, (identity.0, identity.1 + 1));
        assert!(changed.is_err());
        assert!(origin.exists());
    }

    #[test]
    fn a_committed_move_reports_the_replaced_backup() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, apps, identity) = opened(dir.path());
        let destination = apps.join("demo.appimage");
        std::fs::write(&destination, b"old app").unwrap();
        let moved = MovedSource::take(&origin, &apps, identity)
            .unwrap()
            .unwrap();
        let replaced =
            commit(vec![PreparedFile::moved(moved, &destination, true).unwrap()]).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"app");
        assert!(!origin.exists());
        assert_eq!(replaced.len(), 1);
        assert_eq!(
            std::fs::read(replaced[0].backup_file()).unwrap(),
            b"old app"
        );
    }
}
