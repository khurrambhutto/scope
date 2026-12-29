//! Narrow selectors for mixed stores. A rule locates the parent, never grants
//! permission to empty it. Only recognized, individually reviewed names leave.
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::folder::{self, Folder, OpenFolder};
use super::rules::Bases;
use anyhow::Result;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Selection {
    Gecko,
    Chromium,
    Npx,
    Incomplete,
}

impl Selection {
    pub fn review(
        self,
        path: PathBuf,
        bases: &Bases,
        cancel: &AtomicBool,
    ) -> Result<(Folder, u64)> {
        let open = OpenFolder::open(&path, bases)?;
        folder::ensure_no_mounts(&path)?;
        let mut names = open.children(&[])?;
        names.retain(|name| {
            let Some(text) = name.to_str() else {
                return false;
            };
            let child = open.join(name);
            match self {
                Self::Gecko => gecko(&open, text),
                Self::Npx => npx(&open, text),
                Self::Incomplete => partial(&child, text) && download_lock(&path, text).is_ok(),
                Self::Chromium => chromium(&path, &child, text),
            }
        });
        folder::selected(path, bases, &open, &names, cancel)
    }
}

// Gecko cache2 entries are flat, hash-named files. A subfolder (including
// a protected profile store) disqualifies its entire parent.
fn gecko(root: &OpenFolder, name: &str) -> bool {
    match name {
        "index" | "index.log" | "index.tmp" => root
            .join(name)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file()),
        "entries" | "doomed" => {
            let Ok(dir) = root.child(Path::new(name)) else {
                return false;
            };
            let Ok(files) = std::fs::read_dir(dir.join("")) else {
                return false;
            };
            files.enumerate().all(|(index, entry)| {
                index < 500_000
                    && entry.is_ok_and(|entry| {
                        entry.file_type().is_ok_and(|kind| kind.is_file())
                            && entry.file_name().to_str().is_some_and(|s| {
                                s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                    })
            })
        }
        _ => false,
    }
}

fn hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

// Hugging Face serializes writers on .locks/<repo>/<etag>.lock. Never
// create a lock during inspection, and hold the shared lock through removal.
pub(super) fn download_lock(blobs: &Path, name: &str) -> Result<std::fs::File> {
    use anyhow::{ensure, Context};
    use rustix::fs::{flock, openat2, FlockOperation, Mode, OFlags, ResolveFlags, CWD};
    let repo = blobs.parent().context("Missing repository")?;
    let hub = repo.parent().context("Missing hub")?;
    let hash = name.split('.').next().context("Missing download hash")?;
    ensure!(
        hex(hash) && matches!(hash.len(), 40 | 64),
        "Invalid download hash"
    );
    let lock = hub
        .join(".locks")
        .join(repo.file_name().context("Missing repository name")?)
        .join(format!("{hash}.lock"));
    let file = std::fs::File::from(openat2(
        CWD,
        lock,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.uid() == rustix::process::geteuid().as_raw(),
        "Invalid download lock"
    );
    flock(&file, FlockOperation::NonBlockingLockShared).context("Download in progress")?;
    Ok(file)
}

fn partial(path: &Path, name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".incomplete") else {
        return false;
    };
    let hash = if let Some((hash, suffix)) = stem.split_once('.') {
        if suffix.len() != 8 || !hex(suffix) {
            return false;
        }
        hash
    } else {
        stem
    };
    matches!(hash.len(), 40 | 64)
        && hex(hash)
        && path.symlink_metadata().is_ok_and(|m| {
            m.is_file()
                && m.nlink() == 1
                && m.modified()
                    .and_then(|t| t.elapsed().map_err(std::io::Error::other))
                    .is_ok_and(|age| age >= Duration::from_secs(7 * 86400))
        })
}

fn npx(root: &OpenFolder, key: &str) -> bool {
    if key.len() != 16 || !hex(key) {
        return false;
    }
    let Ok(dir) = root.child(Path::new(key)) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir.join("")) else {
        return false;
    };
    let mut count = 0;
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        match entry.file_name().to_str() {
            Some("node_modules") if kind.is_dir() => {}
            Some("package.json" | "package-lock.json") if kind.is_file() => {}
            _ => return false,
        }
        count += 1;
    }
    if count != 3 {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(dir.join("package.json"))
    else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 65536)
    {
        return false;
    }
    let Ok(json) = serde_json::from_reader::<_, serde_json::Value>(file.take(65537)) else {
        return false;
    };
    json.pointer("/_npx/packages")
        .and_then(|v| v.as_array())
        .is_some_and(|v| !v.is_empty())
        && json.get("dependencies").is_some_and(|v| v.is_object())
}

fn chromium(root: &Path, child: &Path, name: &str) -> bool {
    let Ok(meta) = child.symlink_metadata() else {
        return false;
    };
    match root.file_name().and_then(OsStr::to_str) {
        Some("Cache") => meta.is_dir() && matches!(name, "Cache_Data" | "No_Vary_Search"),
        Some("Code Cache") => meta.is_dir() && matches!(name, "js" | "wasm" | "electron-preload"),
        Some("GPUCache" | "DawnGraphiteCache" | "DawnWebGPUCache") => {
            meta.is_file()
                && (matches!(name, "index" | "data_0" | "data_1" | "data_2" | "data_3")
                    || name
                        .strip_prefix("f_")
                        .is_some_and(|s| s.len() == 6 && hex(s)))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn active_downloads_cannot_be_cleaned() {
        let home = tempfile::tempdir().unwrap();
        let lock = home.path().join(".locks/models--example");
        fs::create_dir_all(&lock).unwrap();
        let hash = "b".repeat(64);
        let blobs = home.path().join("models--example/blobs");
        assert!(download_lock(&blobs, &hash).is_err());
        let file = fs::File::create(lock.join(format!("{hash}.lock"))).unwrap();
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(download_lock(&blobs, &hash).is_err());
        drop(file);
        assert!(download_lock(&blobs, &hash).is_ok());
    }

    #[test]
    fn only_stale_single_link_partial_downloads_qualify() {
        let temp = tempfile::tempdir().unwrap();
        let name = format!("{}.abcdef12.incomplete", "a".repeat(64));
        let path = temp.path().join(&name);
        let f = fs::File::create(&path).unwrap();
        assert!(!partial(&path, &name));
        f.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        assert!(partial(&path, &name));
        assert!(!partial(&path, "model.incomplete"));
        assert!(!partial(&path, &"a".repeat(64)));
        fs::hard_link(&path, temp.path().join("shared")).unwrap();
        assert!(!partial(&path, &name));
    }
    #[test]
    fn npx_requires_receipt_and_rejects_extra_content() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".npm/_npx");
        let key = "0123456789abcdef";
        let dir = root.join(key);
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        let open = OpenFolder::open(&root, &Bases::under(temp.path())).unwrap();
        fs::write(dir.join("package-lock.json"), "{}").unwrap();
        fs::write(dir.join("package.json"), "{}").unwrap();
        assert!(!npx(&open, key));
        fs::write(
            dir.join("package.json"),
            r#"{"_npx":{"packages":["test"]},"dependencies":{"test":"1"}}"#,
        )
        .unwrap();
        assert!(npx(&open, key));
        fs::write(dir.join("notes"), "keep").unwrap();
        assert!(!npx(&open, key));
    }
    #[test]
    fn electron_retains_all_unrecognized_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let bases = Bases::under(temp.path());
        let cache = bases.config.join("Claude/Cache");
        for dir in ["Cache_Data", "IndexedDB", "Service Worker", "Saved work"] {
            fs::create_dir_all(cache.join(dir)).unwrap();
        }
        let (reviewed, _) = Selection::Chromium
            .review(cache.clone(), &bases, &AtomicBool::new(false))
            .unwrap();
        folder::clear(&reviewed, &bases).unwrap();
        assert!(!cache.join("Cache_Data").exists());
        for dir in ["IndexedDB", "Service Worker", "Saved work"] {
            assert!(cache.join(dir).is_dir());
        }
    }
}
