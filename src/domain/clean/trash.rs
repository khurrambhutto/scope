//! Emptying Trash. Only the entries the scan reviewed are deleted, so a file
//! trashed afterwards stays recoverable.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};

use super::folder::{
    delete_tree, ensure_no_mounts, measure, move_into, FileId, OpenFolder, STAGING_PREFIX,
};
use super::rules::{Base, Bases};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashSet {
    pub path: PathBuf,
    entries: Vec<(OsString, FileId)>,
}

pub(super) fn review(bases: &Bases, cancel: &AtomicBool) -> Result<Option<(TrashSet, u64)>> {
    let Some(path) = bases.root(Base::Data).map(|data| data.join("Trash")) else {
        return Ok(None);
    };
    if !path.join("files").exists() {
        return Ok(None);
    }
    let files = OpenFolder::open_unlisted(&path.join("files"), &bases.home)?;
    ensure_no_mounts(&path)?;
    let mut entries = Vec::new();
    for name in files.children(&[])? {
        let metadata = files.join(&name).symlink_metadata()?;
        entries.push((name, FileId::of(&metadata)));
    }
    let paths: Vec<PathBuf> = entries.iter().map(|(name, _)| files.join(name)).collect();
    let bytes = measure(paths.iter().map(PathBuf::as_path), cancel);
    Ok(Some((TrashSet { path, entries }, bytes)))
}

pub(super) fn empty(reviewed: &TrashSet, bases: &Bases) -> Result<()> {
    let trash = OpenFolder::open_unlisted(&reviewed.path, &bases.home)?;
    let files = OpenFolder::open_unlisted(&reviewed.path.join("files"), &bases.home)?;
    let info = OpenFolder::open_unlisted(&reviewed.path.join("info"), &bases.home)?;
    ensure_no_mounts(&reviewed.path)?;
    // Left by a clean that was interrupted.
    for name in trash.children(&[])? {
        if name.to_string_lossy().starts_with(STAGING_PREFIX) {
            delete_tree(&trash.join(&name))?;
        }
    }
    let staging = trash.staging()?;
    let mut failed = 0;
    for (name, id) in &reviewed.entries {
        match files.join(name).symlink_metadata() {
            Ok(metadata) if FileId::of(&metadata) == *id => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            _ => {
                failed += 1;
                continue;
            }
        }
        if move_into(&files, name, &trash, &staging).is_err() {
            failed += 1;
            continue;
        }
        let mut record = name.clone();
        record.push(".trashinfo");
        let _ = std::fs::remove_file(info.join(Path::new(&record)));
    }
    delete_tree(&trash.join(&staging)).context("Trash was not fully emptied")?;
    if failed > 0 {
        bail!("{failed} items in Trash changed and were kept");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reviewed_entries_and_their_records_are_deleted() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let cancel = AtomicBool::new(false);
        assert!(review(&bases, &cancel).unwrap().is_none());
        let trash = bases.data.join("Trash");
        let add = |name: &str| {
            std::fs::write(trash.join("files").join(name), vec![1; 5000]).unwrap();
            std::fs::write(trash.join("info").join(format!("{name}.trashinfo")), b"i").unwrap();
        };
        for dir in ["files/folder/inner", "info", ".scope-clean-1-1/old"] {
            std::fs::create_dir_all(trash.join(dir)).unwrap();
        }
        add("reviewed");
        add("replaced");
        let (set, bytes) = review(&bases, &cancel).unwrap().unwrap();
        assert!(bytes >= 10_000);
        add("later");
        std::fs::rename(trash.join("files/replaced"), home.path().join("restored")).unwrap();
        add("replaced");

        assert!(empty(&set, &bases).is_err());

        let names = |dir: &str| {
            let mut names: Vec<_> = std::fs::read_dir(trash.join(dir))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names("files"), ["later", "replaced"]);
        assert_eq!(names("info"), ["later.trashinfo", "replaced.trashinfo"]);
        assert_eq!(names(""), ["files", "info"]);
        assert!(home.path().join("restored").exists());
    }
}
