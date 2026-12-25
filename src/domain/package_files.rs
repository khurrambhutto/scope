use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::apt::base_name;

/// One index per scan. Keep the original text so large packages don't allocate a
/// PathBuf for every entry. An absent file is cached for this scan only.
#[derive(Default)]
pub struct PackageFiles {
    lists: Mutex<HashMap<String, Arc<str>>>,
}

impl PackageFiles {
    pub fn list(&self, package: &str) -> Arc<str> {
        self.list_in(package, Path::new("/var/lib/dpkg/info"))
    }

    fn list_in(&self, package: &str, info: &Path) -> Arc<str> {
        let mut lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(files) = lists.get(package) {
            return files.clone();
        }
        let files: Arc<str> = std::iter::once(package)
            .chain(package.contains(':').then(|| base_name(package)))
            .find_map(|name| fs::read_to_string(info.join(format!("{name}.list"))).ok())
            .unwrap_or_default()
            .into();
        lists.insert(package.to_owned(), files.clone());
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_is_limited_to_a_single_scan_and_architecture() {
        let dir = tempfile::tempdir().unwrap();
        let info = dir.path();
        let cache = PackageFiles::default();
        fs::write(info.join("demo.list"), "native").unwrap();
        fs::write(info.join("demo:i386.list"), "foreign").unwrap();
        let first = cache.list_in("demo:amd64", info);
        assert_eq!(&*first, "native");
        assert_eq!(&*cache.list_in("demo:i386", info), "foreign");
        assert_eq!(&*cache.list_in("missing", info), "");
        fs::write(info.join("demo.list"), "changed").unwrap();
        fs::write(info.join("missing.list"), "new").unwrap();
        assert!(Arc::ptr_eq(&first, &cache.list_in("demo:amd64", info)));
        assert_eq!(&*cache.list_in("missing", info), "");
        let next = PackageFiles::default();
        assert_eq!(&*next.list_in("demo:amd64", info), "changed");
        assert_eq!(&*next.list_in("missing", info), "new");
    }
}
