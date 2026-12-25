//! Cleanup of staging entries left behind by an interrupted install or update.
//! Runs at install preview, never at startup. Only entries with Scope's own
//! prefixes, owned by the user, not symlinks and older than a day qualify.
//! Anything that may hold user data (backups, moved originals) goes to Trash.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::Roots;

const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Disposal {
    Remove,
    Trash,
}

fn classify(
    name: &str,
    metadata: &std::fs::Metadata,
    owner: u32,
    now: SystemTime,
) -> Option<Disposal> {
    let kind = metadata.file_type();
    if kind.is_symlink() || metadata.uid() != owner || !(kind.is_file() || kind.is_dir()) {
        return None;
    }
    let age = now.duration_since(metadata.modified().ok()?).ok()?;
    if age < STALE_AFTER {
        return None;
    }
    if name.starts_with(".scope-backup-") {
        return Some(Disposal::Trash);
    }
    if name.starts_with(".scope-install-") {
        // Directories hold an opened AppImage moved in for installation.
        return Some(if kind.is_dir() {
            Disposal::Trash
        } else {
            Disposal::Remove
        });
    }
    name.starts_with(".scope-update-")
        .then_some(Disposal::Remove)
}

pub(super) async fn sweep(roots: &Roots) {
    let Ok(home) = std::fs::metadata(&roots.home) else {
        return;
    };
    let mut dirs = Vec::new();
    if roots.appimages_dir_is_direct() {
        dirs.push(roots.appimages.clone());
        if roots.icons_dir_is_direct() {
            dirs.push(roots.icons());
        }
    }
    if std::fs::symlink_metadata(&roots.applications).is_ok_and(|m| m.is_dir()) {
        dirs.push(roots.applications.clone());
    }
    let now = SystemTime::now();
    for dir in dirs {
        for (path, disposal) in stale_entries(&dir, home.uid(), now) {
            match disposal {
                Disposal::Trash => {
                    let _ = crate::domain::system::trash::trash(&path).await;
                }
                Disposal::Remove => remove(&path),
            }
        }
    }
}

fn stale_entries(dir: &Path, owner: u32, now: SystemTime) -> Vec<(std::path::PathBuf, Disposal)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            Some((path, classify(&name, &metadata, owner, now)?))
        })
        .collect()
}

fn remove(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(metadata) if metadata.is_file() => {
            let _ = std::fs::remove_file(path);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_old_owned_scope_entries_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let owner = std::fs::metadata(dir.path()).unwrap().uid();
        let make_file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        make_file(".scope-install-abc");
        make_file("demo.appimage");
        std::fs::create_dir(dir.path().join(".scope-backup-1")).unwrap();
        std::fs::create_dir(dir.path().join(".scope-install-dir")).unwrap();
        std::fs::create_dir(dir.path().join(".scope-update-2")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.path().join(".scope-update-link")).unwrap();

        assert!(stale_entries(dir.path(), owner, SystemTime::now()).is_empty());
        let later = SystemTime::now() + STALE_AFTER + Duration::from_secs(60);
        let mut found = stale_entries(dir.path(), owner, later);
        found.sort();
        let names: Vec<_> = found
            .iter()
            .map(|(path, disposal)| {
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    *disposal,
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                (".scope-backup-1".to_string(), Disposal::Trash),
                (".scope-install-abc".to_string(), Disposal::Remove),
                (".scope-install-dir".to_string(), Disposal::Trash),
                (".scope-update-2".to_string(), Disposal::Remove),
            ]
        );
        assert!(stale_entries(dir.path(), owner + 1, later).is_empty());
    }
}
