//! Permanent removal of a reviewed cache folder's contents. Every step works
//! through a handle to the reviewed folder, never follows links, and stays on
//! its filesystem.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{bail, Context, Result};

use super::rules::Bases;
use super::snapshot::Snapshot;

pub(super) const STAGING_PREFIX: &str = ".scope-clean-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub(super) snapshot: Snapshot,
    bases: Bases,
    pub(super) id: FileId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct FileId {
    pub(super) device: u64,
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
        anyhow::ensure!(
            !relative.as_os_str().is_empty()
                && relative
                    .components()
                    .all(|p| matches!(p, std::path::Component::Normal(_))),
            "Invalid cleanup path"
        );
        let flags = rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC;
        let dir = File::from(rustix::fs::openat2(
            rustix::fs::CWD,
            path,
            flags,
            rustix::fs::Mode::empty(),
            rustix::fs::ResolveFlags::NO_SYMLINKS,
        )?);
        let metadata = dir.metadata()?;
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            bail!("{} belongs to another user", path.display());
        }
        Ok(Self {
            id: FileId::of(&metadata),
            dir,
        })
    }

    pub fn child(&self, path: &Path) -> Result<Self> {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
        let dir = File::from(openat2(
            &self.dir,
            path,
            OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?);
        let metadata = dir.metadata()?;
        anyhow::ensure!(
            metadata.uid() == rustix::process::geteuid().as_raw(),
            "Foreign directory"
        );
        Ok(Self {
            dir,
            id: FileId::of(&metadata),
        })
    }

    pub fn rename(&self, name: &OsStr, to: &Self) -> Result<()> {
        let rename = || {
            rustix::fs::renameat_with(
                &self.dir,
                name,
                &to.dir,
                name,
                rustix::fs::RenameFlags::NOREPLACE,
            )
        };
        if let Err(error) = rename() {
            if error != rustix::io::Errno::ACCESS {
                return Err(error.into());
            }
            // Changing a directory's parent also requires write access to it.
            use std::os::unix::fs::PermissionsExt;
            let child = self.child(Path::new(name))?;
            let permissions = child.dir.metadata()?.permissions();
            child
                .dir
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
            let result = rename();
            child.dir.set_permissions(permissions)?;
            result?;
        }
        Ok(())
    }

    pub fn unlink(&self, name: &OsStr, flags: rustix::fs::AtFlags) -> Result<()> {
        match rustix::fs::unlinkat(&self.dir, name, flags) {
            Err(rustix::io::Errno::ACCESS) => {
                use std::os::unix::fs::PermissionsExt;
                let permissions = self.dir.metadata()?.permissions();
                self.dir
                    .set_permissions(std::fs::Permissions::from_mode(0o700))?;
                let result = rustix::fs::unlinkat(&self.dir, name, flags);
                self.dir.set_permissions(permissions)?;
                result?;
            }
            other => other?,
        }
        Ok(())
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd())).join(name)
    }

    /// Direct children on this filesystem that belong to the user.
    pub fn children(&self, keep: &[String]) -> Result<Vec<OsString>> {
        let owner = rustix::process::geteuid().as_raw();
        let mut names = Vec::new();
        for (index, entry) in std::fs::read_dir(self.join(""))?.enumerate() {
            anyhow::ensure!(index < 500_000, "Too many entries");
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
            anyhow::ensure!(
                metadata.dev() == self.id.device && metadata.uid() == owner,
                "Foreign owner or filesystem"
            );
            names.push(name);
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

/// Reopen and recheck the reviewed folder before any operation.
impl Folder {
    pub fn checked(&self, bases: &Bases) -> Result<OpenFolder> {
        anyhow::ensure!(
            bases == &self.bases,
            "Home or XDG paths changed since the scan"
        );
        let open = OpenFolder::open(&self.path, bases)?;
        anyhow::ensure!(
            open.id == self.id,
            "{} changed since the scan",
            self.path.display()
        );
        ensure_no_mounts(&self.path)?;
        self.snapshot.validate(&open)?;
        Ok(open)
    }
}

pub(super) fn clear(folder: &Folder, bases: &Bases) -> Result<()> {
    let open = folder.checked(bases)?;
    folder.snapshot.remove(&open, &open, &folder.path)
}

/// Bytes deleting `paths` would free. A hard-linked file counts only when all
/// of its links are inside, since any other link keeps the data on disk.
pub(super) fn measure<'a>(paths: impl IntoIterator<Item = &'a Path>, cancel: &AtomicBool) -> u64 {
    let mut bytes = 0;
    let started = std::time::Instant::now();
    let mut remaining = 500_000;
    let mut linked: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    for path in paths {
        for entry in walkdir::WalkDir::new(path)
            .follow_links(false)
            .follow_root_links(false)
            .same_file_system(true)
            .into_iter()
            .filter_map(Result::ok)
        {
            if cancel.load(Ordering::Relaxed) || remaining == 0 || started.elapsed().as_secs() >= 8
            {
                return 0;
            }
            remaining -= 1;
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
    let names = open.children(keep)?;
    selected(path, bases, &open, &names, cancel)
}

pub(super) fn selected(
    path: PathBuf,
    bases: &Bases,
    open: &OpenFolder,
    names: &[OsString],
    cancel: &AtomicBool,
) -> Result<(Folder, u64)> {
    ensure_no_mounts(&path)?;
    let snapshot = Snapshot::read(open, names, cancel)?;
    let bytes = snapshot.bytes();
    Ok((
        Folder {
            path,
            bases: bases.clone(),
            snapshot,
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
    fn only_reviewed_names_are_removed_and_nested_changes_stop_removal() {
        let (_home, bases, cache) = setup();
        std::fs::create_dir(cache.join("nested")).unwrap();
        let (folder, _) = reviewed(&cache, &[], &bases);
        std::fs::write(cache.join("nested/new"), b"retain").unwrap();
        assert!(clear(&folder, &bases).is_err());
        let (folder, _) = reviewed(&cache, &[], &bases);
        std::fs::write(cache.join("new"), b"retain").unwrap();
        clear(&folder, &bases).unwrap();
        assert_eq!(std::fs::read(cache.join("new")).unwrap(), b"retain");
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
