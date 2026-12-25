//! Read-only recognition of self-contained app folders and their bundled
//! version metadata. Nothing here runs an app or follows a symlink.

use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub(crate) mod asar;

pub use asar::package_json as asar_package;

const METADATA_LIMIT: u64 = 256 * 1024;
const MAX_LEVELS: usize = 4;
const VERSION_LIMIT: usize = 64;

/// Home folders that hold many apps or personal files; a wrapper inside one
/// never makes the whole folder an app.
const SHARED_HOME_DIRS: &[&str] = &[
    ".local",
    ".local/share",
    ".local/opt",
    ".local/bin",
    ".local/lib",
    ".local/state",
    ".config",
    ".cache",
    "bin",
    "opt",
    "Applications",
    "apps",
    "AppImages",
    "Downloads",
    "Desktop",
    "Documents",
];

#[derive(Debug, Default, Deserialize)]
pub struct PackageJson {
    pub name: Option<String>,
    #[serde(rename = "productName")]
    pub product_name: Option<String>,
    pub version: Option<String>,
}

/// Finds the dedicated app folder that contains `executable`, walking at most
/// a few levels up and never into a shared folder such as `~/.local/bin`.
pub fn folder(executable: &Path, home: &Path) -> Option<PathBuf> {
    let executable = executable.canonicalize().ok()?;
    let mut current = executable.parent()?;
    for _ in 0..MAX_LEVELS {
        if !dedicated(current, home) {
            return None;
        }
        if recognised(current, &executable) {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
    None
}

fn dedicated(dir: &Path, home: &Path) -> bool {
    if let Ok(relative) = dir.strip_prefix(home) {
        return !relative.as_os_str().is_empty()
            && !SHARED_HOME_DIRS
                .iter()
                .any(|shared| relative == Path::new(shared));
    }
    dir.starts_with("/opt") && dir != Path::new("/opt")
}

fn recognised(dir: &Path, executable: &Path) -> bool {
    is_file(&dir.join("resources/app.asar"))
        || is_dir(&dir.join("resources/app"))
        || is_file(&dir.join("product-info.json"))
        || (is_file(&dir.join("AppRun")) && is_dir(&dir.join("usr")))
        || (is_file(&dir.join("resources.pak")) && is_file(&dir.join("icudtl.dat")))
        || (is_dir(&dir.join("libexec"))
            && is_dir(&dir.join("share/applications"))
            && executable.starts_with(dir.join("bin")))
}

/// Reads the app version from bundled metadata: Electron `package.json`
/// (unpacked or inside `app.asar`) or JetBrains-style `product-info.json`.
pub fn version(folder: &Path) -> Option<String> {
    let resources = folder.join("resources");
    read_json::<PackageJson>(&resources.join("app/package.json"))
        .and_then(|package| clean_version(package.version))
        .or_else(|| {
            asar_package(&resources.join("app.asar")).and_then(|p| clean_version(p.version))
        })
        .or_else(|| {
            read_json::<PackageJson>(&folder.join("product-info.json"))
                .and_then(|p| clean_version(p.version))
        })
}

pub(crate) fn clean_version(version: Option<String>) -> Option<String> {
    let version = version?;
    let version = version.trim();
    (!version.is_empty()
        && version.len() <= VERSION_LIMIT
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-+~".contains(c)))
    .then(|| version.to_owned())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&read_bounded(path, METADATA_LIMIT)?).ok()
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = open_regular(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn open_regular(path: &Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn is_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn is_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

#[cfg(test)]
mod tests;
