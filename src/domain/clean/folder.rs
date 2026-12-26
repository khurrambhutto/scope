//! Permanent removal of a reviewed cache folder's contents. Every step works
//! through a handle to the reviewed folder, never follows links, and stays on
//! its filesystem.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{bail, Context, Result};

use super::rules::Bases;

pub(super) const STAGING_PREFIX: &str = ".scope-clean-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub(super) keep: Vec<String>,
    pub(super) id: FileId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileId {
    device: u64,
    inode: u64,
}

impl FileId {
    pub fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

/// An open, verified folder. `join` reaches children through the handle, so
/// replacing the folder's name cannot redirect a later step.
pub(super) struct OpenFolder {
    dir: File,
    pub id: FileId,
}

impl OpenFolder {
    pub fn open(path: &Path, bases: &Bases) -> Result<Self> {
        if !bases.allows(path) {
            bail!("{} is protected", path.display());
        }
        Self::open_unlisted(path, &bases.home)
    }

    /// Opens a folder below `home` reached only through real folders.
    pub fn open_unlisted(path: &Path, home: &Path) -> Result<Self> {
        let relative = path
            .strip_prefix(home)
            .context("Only folders inside HOME can be cleaned")?;
        let mut step = home.to_path_buf();
        for part in relative.components() {
            step.push(part);
            if !step.symlink_metadata()?.is_dir() {
                bail!("{} is linked or not a folder", step.display());
            }
        }
        let flags = rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW;
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)?;
        let metadata = dir.metadata()?;
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            bail!("{} belongs to another user", path.display());
        }
        Ok(Self {
            id: FileId::of(&metadata),
            dir,
        })
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd())).join(name)
    }

    /// Direct children on this filesystem that belong to the user.
    pub fn children(&self, keep: &[String]) -> Result<Vec<OsString>> {
        let owner = rustix::process::geteuid().as_raw();
        let mut names = Vec::new();
        for entry in std::fs::read_dir(self.join(""))? {
            let entry = entry?;
            let name = entry.file_name();
            if keep.iter().any(|kept| name == OsStr::new(kept)) {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata.dev() == self.id.device && metadata.uid() == owner {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// Creates a private folder here to move children into before deleting
    /// them, so an interrupted clean never leaves a half-deleted cache entry.
    pub fn staging(&self) -> Result<OsString> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let name = OsString::from(format!(
                "{STAGING_PREFIX}{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match rustix::fs::mkdirat(&self.dir, &name, rustix::fs::Mode::RWXU) {
                Ok(()) => return Ok(name),
                Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
        }
        bail!("Could not prepare the folder for cleaning")
    }
}

pub(super) fn move_into(
    from: &OpenFolder,
    name: &OsStr,
    to: &OpenFolder,
    staging: &OsStr,
) -> std::io::Result<()> {
    let rename = || {
        rustix::fs::renameat_with(
            &from.dir,
            name,
            &to.dir,
            Path::new(staging).join(name),
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)
    };
    match rename() {
        // Moving a folder updates its parent entry, so it must be writable.
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            make_writable(&from.join(name));
            rename()
        }
        other => other,
    }
}

/// Fails closed when the mount table cannot be read.
pub(super) fn ensure_no_mounts(path: &Path) -> Result<()> {
    let mounts = crate::domain::disk_usage::mounts::read_mounts();
    if mounts.is_empty() {
        bail!("Mounted folders could not be checked");
    }
    if mounts
        .iter()
        .any(|mount| mount.mount_point.starts_with(path))
    {
        bail!("{} contains a mounted folder", path.display());
    }
    Ok(())
}

/// Deletes the contents of the reviewed folder; the folder itself stays.
pub(super) fn clear(folder: &Folder, bases: &Bases) -> Result<()> {
    let open = OpenFolder::open(&folder.path, bases)?;
    if open.id != folder.id {
        bail!("{} changed since the scan", folder.path.display());
    }
    ensure_no_mounts(&folder.path)?;
    let children = open.children(&folder.keep)?;
    if children.is_empty() {
        return Ok(());
    }
    let staging = open.staging()?;
    let mut failure = None;
    for name in children {
        match move_into(&open, &name, &open, &staging) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failure = Some(error),
        }
    }
    delete_tree(&open.join(&staging))?;
    match failure {
        Some(error) => Err(error).context("Some files could not be removed"),
        None => Ok(()),
    }
}

/// Removes a tree without following links. Some tools keep read-only folders
/// (Go modules), which are made writable once before a second attempt.
pub(super) fn delete_tree(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            make_folders_writable(path);
            std::fs::remove_dir_all(path).context("Some files could not be removed")
        }
        other => other.context("Some files could not be removed"),
    }
}

fn make_folders_writable(path: &Path) {
    // Folders are yielded before their contents are read, so each becomes
    // searchable in time for the walk to descend.
    for entry in walkdir::WalkDir::new(path)
        .follow_links(false)
        .follow_root_links(false)
        .same_file_system(true)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_dir())
    {
        make_writable(entry.path());
    }
}

/// Makes one real folder writable for its owner; links and files are ignored.
fn make_writable(folder: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let flags = rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW;
    if let Ok(dir) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(folder)
    {
        let _ = dir.set_permissions(std::fs::Permissions::from_mode(0o700));
    }
}

/// Bytes deleting `paths` would free. A hard-linked file counts only when all
/// of its links are inside, since any other link keeps the data on disk.
pub(super) fn measure<'a>(paths: impl IntoIterator<Item = &'a Path>, cancel: &AtomicBool) -> u64 {
    let mut bytes = 0;
    let mut linked: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    for path in paths {
        for entry in walkdir::WalkDir::new(path)
            .follow_links(false)
            .follow_root_links(false)
            .same_file_system(true)
            .into_iter()
            .filter_map(Result::ok)
        {
            if cancel.load(Ordering::Relaxed) {
                return bytes;
            }
            let Ok(metadata) = entry.path().symlink_metadata() else {
                continue;
            };
            let size = metadata.blocks() * 512;
            if metadata.is_dir() || metadata.nlink() <= 1 {
                bytes += size;
            } else {
                linked
                    .entry((metadata.dev(), metadata.ino()))
                    .or_insert((0, metadata.nlink(), size))
                    .0 += 1;
            }
        }
    }
    bytes
        + linked
            .into_values()
            .filter(|(seen, links, _)| seen >= links)
            .map(|(_, _, size)| size)
            .sum::<u64>()
}

/// Reviews one folder: its identity and what cleaning it would free.
pub(super) fn review(
    path: PathBuf,
    keep: &[String],
    bases: &Bases,
    cancel: &AtomicBool,
) -> Result<(Folder, u64)> {
    let open = OpenFolder::open(&path, bases)?;
    ensure_no_mounts(&path)?;
    let children: Vec<PathBuf> = open
        .children(keep)?
        .into_iter()
        .map(|name| open.join(name))
        .collect();
    let bytes = measure(children.iter().map(PathBuf::as_path), cancel);
    Ok((
        Folder {
            path,
            keep: keep.to_vec(),
            id: open.id,
        },
        bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    fn setup() -> (tempfile::TempDir, Bases, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let cache = bases.cache.join("tool");
        std::fs::create_dir_all(&cache).unwrap();
        (home, bases, cache)
    }

    fn reviewed(path: &Path, keep: &[String], bases: &Bases) -> (Folder, u64) {
        review(path.into(), keep, bases, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn contents_go_while_the_folder_kept_children_and_link_targets_stay() {
        let (home, bases, cache) = setup();
        let outside = home.path().join("photos");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("one.jpg"), b"photo").unwrap();
        std::fs::create_dir_all(cache.join("nested/deep")).unwrap();
        std::fs::write(cache.join("nested/deep/file"), vec![1; 9000]).unwrap();
        std::fs::write(cache.join("token"), b"keep").unwrap();
        symlink(&outside, cache.join("link")).unwrap();
        symlink(&outside, cache.join("nested/link")).unwrap();

        let (folder, bytes) = reviewed(&cache, &["token".into()], &bases);
        assert!(bytes >= 9000);
        clear(&folder, &bases).unwrap();

        let left: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["token"]);
        assert_eq!(std::fs::read(outside.join("one.jpg")).unwrap(), b"photo");
    }

    #[test]
    fn a_replaced_folder_is_retained() {
        let (_home, bases, cache) = setup();
        std::fs::write(cache.join("old"), b"x").unwrap();
        let (folder, _) = reviewed(&cache, &[], &bases);
        std::fs::rename(&cache, bases.cache.join("moved")).unwrap();
        std::fs::create_dir(&cache).unwrap();
        std::fs::write(cache.join("new"), b"x").unwrap();

        assert!(clear(&folder, &bases).is_err());
        assert!(cache.join("new").exists());
        assert!(bases.cache.join("moved/old").exists());
    }

    #[test]
    fn linked_and_protected_folders_are_refused() {
        let (home, bases, cache) = setup();
        let documents = home.path().join("Documents");
        std::fs::create_dir(&documents).unwrap();
        std::fs::write(documents.join("thesis"), b"x").unwrap();
        let link = bases.cache.join("linked");
        symlink(&documents, &link).unwrap();
        std::fs::create_dir(cache.join("sub")).unwrap();
        symlink(&bases.cache, home.path().join("alias")).unwrap();

        for path in [
            link,
            documents.clone(),
            bases.cache.clone(),
            home.path().join("alias/tool/sub"),
        ] {
            assert!(OpenFolder::open(&path, &bases).is_err(), "{path:?}");
        }
        assert!(documents.join("thesis").exists());
    }

    #[test]
    fn read_only_folders_are_removed() {
        let (_home, bases, cache) = setup();
        let module = cache.join("mod@v1/inner");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("file"), b"x").unwrap();
        for path in [module, cache.join("mod@v1")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        let (folder, _) = reviewed(&cache, &[], &bases);
        clear(&folder, &bases).unwrap();
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
    }

    #[test]
    fn hard_links_kept_elsewhere_are_not_counted_as_freed() {
        let (home, bases, cache) = setup();
        std::fs::write(cache.join("shared"), vec![1; 400_000]).unwrap();
        std::fs::hard_link(cache.join("shared"), home.path().join("installed")).unwrap();
        let (_, bytes) = reviewed(&cache, &[], &bases);
        assert!(bytes < 400_000);
        std::fs::remove_file(home.path().join("installed")).unwrap();
        std::fs::hard_link(cache.join("shared"), cache.join("again")).unwrap();
        let (_, bytes) = reviewed(&cache, &[], &bases);
        assert!((400_000..800_000).contains(&bytes));
    }
}
