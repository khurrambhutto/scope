//! An immutable list of names and identities. Never recursively delete an
//! untrusted tree or let a fresh directory listing authorize more files.
use super::folder::{FileId, OpenFolder, STAGING_PREFIX};
use anyhow::{ensure, Context, Result};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    path: PathBuf,
    id: FileId,
    mode: u32,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    links: u64,
    blocks: u64,
}

impl Entry {
    fn read(root: &OpenFolder, path: &Path) -> Result<Self> {
        let m = root.join(path).symlink_metadata()?;
        ensure!(
            m.dev() == root.id.device && m.uid() == rustix::process::geteuid().as_raw(),
            "Foreign owner or filesystem"
        );
        ensure!(
            m.is_file() || m.is_dir() || m.is_symlink(),
            "Special file in cache"
        );
        Ok(Self {
            path: path.into(),
            id: FileId::of(&m),
            mode: m.mode(),
            size: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
            links: m.nlink(),
            blocks: m.blocks(),
        })
    }
    fn directory(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Snapshot(Arc<[Entry]>);

impl Snapshot {
    pub fn read(root: &OpenFolder, names: &[OsString], cancel: &AtomicBool) -> Result<Self> {
        let start = Instant::now();
        let mut entries = Vec::new();
        for name in names {
            ensure!(
                !name.to_string_lossy().starts_with(STAGING_PREFIX),
                "Previous cleanup needs review"
            );
            ensure!(
                Path::new(name).components().count() == 1
                    && Path::new(name).file_name() == Some(name.as_os_str()),
                "Invalid child name"
            );
            let path = root.join(name);
            // Entry::read checks st_dev before traversal continues. WalkDir's
            // same_file_system option would stat the target of a broken root link.
            for entry in walkdir::WalkDir::new(&path)
                .follow_links(false)
                .follow_root_links(false)
            {
                ensure!(
                    entries.len() < 500_000
                        && start.elapsed() < Duration::from_secs(8)
                        && !cancel.load(Ordering::Relaxed),
                    "Inspection interrupted or exceeded its limit"
                );
                let entry = entry?;
                let relative = entry.path().strip_prefix(root.join(""))?;
                ensure!(entry.depth() < 128, "Review depth limit exceeded");
                entries.push(Entry::read(root, relative)?);
            }
        }
        entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Self(entries.into()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn bytes(&self) -> u64 {
        let mut links = HashMap::new();
        let mut bytes = 0;
        for entry in self.0.iter() {
            if entry.directory() || entry.links == 1 {
                bytes += entry.blocks * 512;
            } else {
                let n = links.entry(entry.id).or_insert(0u64);
                *n += 1;
                if *n == entry.links {
                    bytes += entry.blocks * 512;
                }
            }
        }
        bytes
    }

    pub fn names(&self) -> Vec<OsString> {
        self.0
            .iter()
            .filter(|e| e.path.components().count() == 1)
            .map(|e| e.path.clone().into_os_string())
            .collect()
    }

    pub fn validate(&self, root: &OpenFolder) -> Result<()> {
        let current = Self::read(root, &self.names(), &AtomicBool::new(false))?;
        ensure!(self == &current, "Contents changed since the scan");
        Ok(())
    }

    // Each top-level rename changes ctime, but never the file's identity or mtime.
    pub fn remove(
        &self,
        source: &OpenFolder,
        staging_parent: &OpenFolder,
        location: &Path,
    ) -> Result<()> {
        self.validate(source)?;
        let name = staging_parent.staging()?;
        let stage = staging_parent.child(Path::new(&name))?;
        let mut moved = Vec::new();
        let result = (|| -> Result<()> {
            for name in self.names() {
                source.rename(&name, &stage)?;
                moved.push(name);
            }
            let staged = Self::read(&stage, &moved, &AtomicBool::new(false))?;
            ensure!(
                self.0.len() == staged.0.len(),
                "Contents changed during cleanup"
            );
            for (old, new) in self.0.iter().zip(staged.0.iter()) {
                let mut expected = old.clone();
                if old.path.components().count() == 1 {
                    expected.changed = new.changed;
                }
                ensure!(&expected == new, "Item changed during cleanup");
            }
            for entry in staged.0.iter().rev() {
                let parent = stage.child(entry.path.parent().context("No parent")?)?;
                let file = entry.path.file_name().context("No file name")?;
                let meta = parent.join(file).symlink_metadata()?;
                ensure!(
                    FileId::of(&meta) == entry.id
                        && meta.uid() == rustix::process::geteuid().as_raw(),
                    "Item replaced"
                );
                if !entry.directory() {
                    ensure!(
                        meta.len() == entry.size
                            && (meta.mtime(), meta.mtime_nsec()) == entry.modified,
                        "File changed"
                    );
                }
                let flags = if entry.directory() {
                    rustix::fs::AtFlags::REMOVEDIR
                } else {
                    rustix::fs::AtFlags::empty()
                };
                parent.unlink(file, flags)?;
            }
            Ok(())
        })();
        if result.is_err() {
            for file in moved {
                let _ = stage.rename(&file, source);
            }
        }
        staging_parent
            .unlink(&name, rustix::fs::AtFlags::REMOVEDIR)
            .with_context(|| {
                format!("Check remaining files at {}", location.join(name).display())
            })?;
        result
    }
}
