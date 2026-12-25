//! Private verified copies of opened .deb files. A preview copies and hashes
//! the archive once; the copy stays registered under its plan ID until apply
//! takes it, a newer preview of the same file replaces it, or the plan TTL
//! expires. Dropping the copy removes its private directory.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

const MAX_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const BUFFER_BYTES: usize = 1024 * 1024;
const FREE_SPACE_HEADROOM: u64 = 64 * 1024 * 1024;
const NOT_REGULAR: &str = "Open a regular .deb file, not a symlink or directory.";
const MISSING: &str =
    "The verified copy of this package is no longer available. Open the .deb again.";

pub(super) struct Archive {
    _directory: tempfile::TempDir,
    path: PathBuf,
    sha256: String,
    size: u64,
}

impl Archive {
    /// Copies and hashes `source` into a new private directory.
    pub fn copy(source: &Path) -> Result<Self> {
        if !source.is_absolute() {
            bail!("{NOT_REGULAR}");
        }
        let input = open_regular(source)?;
        let size = input.metadata()?.len();
        if size > MAX_ARCHIVE_BYTES {
            bail!("The Debian archive exceeds the 8 GiB inspection limit.");
        }
        Self::copy_into(input, &staging_root(size)?)
    }

    /// Runs [`Archive::copy`] off the async executor.
    pub async fn snapshot(source: PathBuf) -> Result<Arc<Self>> {
        tokio::task::spawn_blocking(move || Self::copy(&source).map(Arc::new)).await?
    }

    fn copy_into(input: std::fs::File, root: &Path) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("scope-deb-")
            .tempdir_in(root)?;
        let path = directory.path().join("package.deb");
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let (sha256, size) = hash(input, |chunk| output.write_all(chunk))?;
        drop(output);
        // APT reads local archives through its unprivileged `_apt` download
        // sandbox, which needs to traverse the directory and read the file.
        // Nobody gains write access.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o711))?;
        Ok(Self {
            _directory: directory,
            path,
            sha256,
            size,
        })
    }

    pub fn argument(&self) -> Result<&str> {
        self.path
            .to_str()
            .context("The temporary package path is not UTF-8")
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-hashes the private copy without copying it.
    fn digest(&self) -> Result<String> {
        let (sha256, size) = hash(open_regular(&self.path)?, |_| Ok(()))?;
        if size != self.size {
            bail!("The verified copy of the .deb changed since preview. Open the .deb again.");
        }
        Ok(sha256)
    }

    /// Confirms the private copy still has the previewed digest.
    pub async fn verify(self: &Arc<Self>, expected: &str) -> Result<()> {
        let archive = Arc::clone(self);
        let actual = tokio::task::spawn_blocking(move || archive.digest()).await??;
        if actual != expected || self.sha256 != expected {
            bail!("The verified copy of the .deb changed since preview. Open the .deb again.");
        }
        Ok(())
    }
}

fn hash(
    input: std::fs::File,
    mut sink: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut input = input.take(MAX_ARCHIVE_BYTES + 1);
    let mut bytes = 0_u64;
    let mut buffer = vec![0_u8; BUFFER_BYTES];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > MAX_ARCHIVE_BYTES {
            bail!("The Debian archive exceeds the inspection limit.");
        }
        hash.update(&buffer[..count]);
        sink(&buffer[..count])?;
    }
    Ok((format!("{:x}", hash.finalize()), bytes))
}

/// Opens without following a final symlink or blocking on a FIFO, then
/// requires the opened file itself to be regular.
fn open_regular(path: &Path) -> Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP) => bail!("{NOT_REGULAR}"),
        Err(error) => return Err(std::io::Error::from(error).into()),
    };
    let file = std::fs::File::from(fd);
    if !file.metadata()?.file_type().is_file() {
        bail!("{NOT_REGULAR}");
    }
    Ok(file)
}

/// Prefers the temporary directory, falling back to Scope's cache directory
/// when the temporary file system lacks room for the copy.
fn staging_root(size: u64) -> Result<PathBuf> {
    let needed = size.saturating_add(FREE_SPACE_HEADROOM);
    let temp = std::env::temp_dir();
    if free_bytes(&temp).is_none_or(|free| free >= needed) {
        return Ok(temp);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .context("There isn't enough free space to inspect this package.")?;
    let cache =
        crate::domain::system::xdg_base_dir(&home, "XDG_CACHE_HOME", ".cache").join("scope");
    cache_directory(&cache)?;
    if free_bytes(&cache).is_some_and(|free| free < needed) {
        bail!("There isn't enough free space to inspect this package.");
    }
    Ok(cache)
}

fn cache_directory(path: &Path) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    if !std::fs::symlink_metadata(path)?.file_type().is_dir() {
        bail!("Scope's cache directory is not a directory.");
    }
    Ok(())
}

fn free_bytes(path: &Path) -> Option<u64> {
    let stats = rustix::fs::statvfs(path).ok()?;
    Some(stats.f_bavail.saturating_mul(stats.f_frsize))
}

struct Entry {
    plan_id: String,
    source: PathBuf,
    archive: Arc<Archive>,
    created: Instant,
}

static REGISTRY: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn registry() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn expired(entry: &Entry, now: Instant) -> bool {
    now.duration_since(entry.created) >= super::PLAN_TTL
}

/// Keeps `archive` for `plan_id`, replacing older copies of the same source.
pub(super) fn register(plan_id: &str, source: &Path, archive: Arc<Archive>) {
    let removed = {
        let mut entries = registry();
        let now = Instant::now();
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *entries)
            .into_iter()
            .partition(|entry| expired(entry, now) || entry.source == source);
        *entries = kept;
        entries.push(Entry {
            plan_id: plan_id.into(),
            source: source.into(),
            archive,
            created: now,
        });
        removed
    };
    drop(removed);
}

/// Returns the registered copy without removing it.
pub(super) fn registered(plan_id: &str, sha256: &str) -> Result<Arc<Archive>> {
    find(plan_id, sha256, false)
}

/// Removes and returns the registered copy; apply owns it from here on.
pub(super) fn take(plan_id: &str, sha256: &str) -> Result<Arc<Archive>> {
    find(plan_id, sha256, true)
}

fn find(plan_id: &str, sha256: &str, remove: bool) -> Result<Arc<Archive>> {
    let mut removed = Vec::new();
    let found = {
        let mut entries = registry();
        let now = Instant::now();
        let mut index = 0;
        while index < entries.len() {
            if expired(&entries[index], now) {
                removed.push(entries.swap_remove(index));
            } else {
                index += 1;
            }
        }
        let position = entries.iter().position(|entry| entry.plan_id == plan_id);
        match position {
            Some(index) if remove => Some(entries.swap_remove(index).archive),
            Some(index) => Some(Arc::clone(&entries[index].archive)),
            None => None,
        }
    };
    drop(removed);
    match found {
        Some(archive) if archive.sha256 == sha256 => Ok(archive),
        _ => bail!("{MISSING}"),
    }
}

#[cfg(test)]
pub(super) fn age_for_test(plan_id: &str) {
    let mut entries = registry();
    for entry in entries.iter_mut().filter(|entry| entry.plan_id == plan_id) {
        entry.created = Instant::now() - super::PLAN_TTL - std::time::Duration::from_secs(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn source(directory: &Path, bytes: &str) -> PathBuf {
        let path = directory.join("a package.deb");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn snapshot_keeps_original_and_detects_changed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = source(directory.path(), "first");
        let first = Archive::copy(&path).unwrap();
        std::fs::write(&path, "second").unwrap();
        let second = Archive::copy(&path).unwrap();
        assert_ne!(first.sha256, second.sha256);
        assert_eq!(std::fs::read_to_string(first.path()).unwrap(), "first");
        assert_eq!(first.size(), 5);
        assert!(path.exists());
    }

    #[test]
    fn private_copy_is_readable_by_the_apt_sandbox_but_not_writable() {
        let directory = tempfile::tempdir().unwrap();
        let archive = Archive::copy(&source(directory.path(), "bytes")).unwrap();
        let file = std::fs::metadata(archive.path()).unwrap();
        let parent = std::fs::metadata(archive.path().parent().unwrap()).unwrap();
        assert_eq!(file.mode() & 0o777, 0o444);
        assert_eq!(parent.mode() & 0o777, 0o711);
        let staged = archive.path().parent().unwrap().to_path_buf();
        drop(archive);
        assert!(!staged.exists(), "Dropping the copy removes its directory");
    }

    #[test]
    fn rejects_symlinks_directories_and_fifos() {
        let directory = tempfile::tempdir().unwrap();
        let target = source(directory.path(), "archive");
        let link = directory.path().join("link.deb");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let fifo = directory.path().join("fifo.deb");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        for path in [link, directory.path().to_path_buf(), fifo] {
            let error = Archive::copy(&path).err().unwrap();
            assert_eq!(error.to_string(), NOT_REGULAR, "{}", path.display());
        }
        assert!(Archive::copy(Path::new("relative.deb")).is_err());
    }

    #[tokio::test]
    async fn verify_rehashes_the_private_copy() {
        let directory = tempfile::tempdir().unwrap();
        let archive = Archive::snapshot(source(directory.path(), "bytes"))
            .await
            .unwrap();
        let digest = archive.sha256().to_owned();
        archive.verify(&digest).await.unwrap();
        assert!(archive.verify("other").await.is_err());
        std::fs::set_permissions(archive.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(archive.path(), "BYTES").unwrap();
        let error = archive.verify(&digest).await.unwrap_err();
        assert!(
            error.to_string().contains("changed since preview"),
            "{error}"
        );
    }

    #[test]
    fn registry_hands_out_a_copy_once_and_binds_it_to_the_digest() {
        let directory = tempfile::tempdir().unwrap();
        let path = source(directory.path(), "bytes");
        let archive = Arc::new(Archive::copy(&path).unwrap());
        let digest = archive.sha256().to_owned();
        register("deb-registry-once", &path, archive);
        assert!(registered("deb-registry-once", "wrong").is_err());
        assert!(registered("deb-registry-once", &digest).is_ok());
        assert!(take("deb-registry-once", &digest).is_ok());
        let error = take("deb-registry-once", &digest).err().unwrap();
        assert!(error.to_string().contains("Open the .deb again."));
    }

    #[test]
    fn a_newer_preview_of_the_same_file_replaces_the_older_copy() {
        let directory = tempfile::tempdir().unwrap();
        let path = source(directory.path(), "bytes");
        let first = Arc::new(Archive::copy(&path).unwrap());
        let digest = first.sha256().to_owned();
        let staged = first.path().parent().unwrap().to_path_buf();
        register("deb-registry-old", &path, first);
        register(
            "deb-registry-new",
            &path,
            Arc::new(Archive::copy(&path).unwrap()),
        );
        assert!(registered("deb-registry-old", &digest).is_err());
        assert!(!staged.exists(), "The replaced copy is removed");
        assert!(take("deb-registry-new", &digest).is_ok());
    }

    #[test]
    fn expired_copies_are_removed() {
        let directory = tempfile::tempdir().unwrap();
        let path = source(directory.path(), "bytes");
        let archive = Arc::new(Archive::copy(&path).unwrap());
        let digest = archive.sha256().to_owned();
        let staged = archive.path().parent().unwrap().to_path_buf();
        register("deb-registry-expired", &path, archive);
        age_for_test("deb-registry-expired");
        assert!(take("deb-registry-expired", &digest).is_err());
        assert!(!staged.exists());
    }
}
