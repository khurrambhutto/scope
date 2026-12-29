//! Emptying Trash. Only the entries the scan reviewed are deleted, so a file
//! trashed afterwards stays recoverable.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Result};

use super::folder::{ensure_no_mounts, FileId, OpenFolder};
use super::rules::{Base, Bases};
use super::snapshot::Snapshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashSet {
    pub path: PathBuf,
    roots: [FileId; 3],
    entries: Vec<(Snapshot, Option<Snapshot>)>,
}

impl TrashSet {
    pub(super) fn count(&self) -> usize {
        self.entries.len()
    }
}

fn roots(path: &Path, bases: &Bases) -> Result<[OpenFolder; 3]> {
    anyhow::ensure!(
        bases
            .root(Base::Data)
            .is_some_and(|data| data.join("Trash") == path),
        "Trash location changed"
    );
    ensure_no_mounts(path)?;
    let trash = OpenFolder::open_unlisted(path, &bases.home)?;
    let files = trash.child(Path::new("files"))?;
    let info = trash.child(Path::new("info"))?;
    Ok([trash, files, info])
}

pub(super) fn review(bases: &Bases, cancel: &AtomicBool) -> Result<Option<(TrashSet, u64)>> {
    let Some(path) = bases.root(Base::Data).map(|data| data.join("Trash")) else {
        return Ok(None);
    };
    if !path.join("files").try_exists()? {
        return Ok(None);
    }
    let [trash, files, info] = roots(&path, bases)?;
    let start = std::time::Instant::now();
    let mut entries = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    for name in files.children(&[])? {
        let data = Snapshot::read(&files, std::slice::from_ref(&name), cancel)?;
        count += data.len();
        anyhow::ensure!(
            count <= 500_000 && start.elapsed().as_secs() < 8,
            "Trash exceeds review limits"
        );
        let mut record = name;
        record.push(".trashinfo");
        let record = match info.join(&record).symlink_metadata() {
            Ok(m) if m.is_file() => Some(Snapshot::read(&info, &[record], cancel)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => bail!("Invalid Trash record"),
        };
        bytes += data.bytes();
        entries.push((data, record));
    }
    Ok(Some((
        TrashSet {
            path,
            roots: [trash.id, files.id, info.id],
            entries,
        },
        bytes,
    )))
}

pub(super) fn empty(reviewed: &TrashSet, bases: &Bases) -> Result<()> {
    let [trash, files, info] = roots(&reviewed.path, bases)?;
    anyhow::ensure!(
        reviewed.roots == [trash.id, files.id, info.id],
        "Trash changed since the scan"
    );
    let mut failed = Vec::new();
    for (data, record) in &reviewed.entries {
        let result = (|| -> Result<()> {
            if let Some(record) = record {
                record.validate(&info)?;
            }
            data.remove(&files, &trash, &reviewed.path)?;
            if let Some(record) = record {
                record.remove(&info, &trash, &reviewed.path)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            failed.push(error.to_string());
        }
    }
    if let Some(first) = failed.first() {
        bail!("{} Trash entries need review: {first}", failed.len());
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
        std::os::unix::fs::symlink("missing", trash.join("files/broken")).unwrap();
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
        assert_eq!(names(""), [".scope-clean-1-1", "files", "info"]);
        assert!(home.path().join("restored").exists());
    }
}
