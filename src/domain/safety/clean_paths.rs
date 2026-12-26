//! Deny-list for folders whose contents the Clean view may delete permanently.

use std::path::{Component, Path, PathBuf};

use super::Protection;

/// Folders in HOME that never lose anything, whatever a rule names.
const PRIVATE: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube/config",
    ".password-store",
    ".pki",
    ".local/share/keyrings",
    ".local/share/applications",
    ".config/systemd",
    ".config/autostart",
];

/// Shared parents: one of their subfolders may be cleaned, never the folder itself.
const SHARED: &[&str] = &[
    ".local",
    ".local/bin",
    ".local/lib",
    ".local/share/Trash",
    ".mozilla",
    ".thunderbird",
    ".var",
    ".var/app",
    "snap",
    ".cargo",
    ".rustup",
    ".claude",
    ".codex",
    ".cursor",
    ".gemini",
    "Desktop",
    "Documents",
    "Downloads",
    "Music",
    "Pictures",
    "Videos",
];

/// Browser and Electron stores that hold user state inside a profile.
const STATE_STORES: &[&str] = &[
    "Cookies",
    "Extension Rules",
    "Extension Scripts",
    "Extension State",
    "Extensions",
    "IndexedDB",
    "Local Extension Settings",
    "Local Storage",
    "Login Data",
    "Managed Extension Settings",
    "Service Worker",
    "Session Storage",
    "Sessions",
    "Sync Data",
    "Sync Extension Settings",
    "WebStorage",
];

/// `bases` are the XDG base folders in effect.
pub fn check_clean_folder(path: &Path, home: &Path, bases: &[&PathBuf]) -> Protection {
    let Ok(relative) = path.strip_prefix(home) else {
        return Protection::denied("Only folders inside HOME can be cleaned");
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Protection::denied("Only a named folder inside HOME can be cleaned");
    }
    if bases.iter().any(|base| base.starts_with(path)) {
        return Protection::denied("Shared base folders cannot be cleaned");
    }
    if PRIVATE
        .iter()
        .any(|name| relative.starts_with(name) || Path::new(name).starts_with(relative))
        || SHARED
            .iter()
            .any(|name| Path::new(name).starts_with(relative))
    {
        return Protection::denied("This folder holds personal data");
    }
    if relative
        .components()
        .any(|part| STATE_STORES.iter().any(|name| part.as_os_str() == *name))
    {
        return Protection::denied("This folder holds app data, not a cache");
    }
    Protection::allowed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protected(path: &str) -> bool {
        let home = Path::new("/home/tester");
        let cache = home.join(".cache");
        let config = home.join(".config");
        check_clean_folder(Path::new(path), home, &[&cache, &config]).protected
    }

    #[test]
    fn caches_are_allowed() {
        for path in [
            "/home/tester/.cache/pip",
            "/home/tester/.cargo/registry/cache",
            "/home/tester/.config/google-chrome/Default/Code Cache",
            "/home/tester/.var/app/org.example.App/cache",
        ] {
            assert!(!protected(path), "{path}");
        }
    }

    #[test]
    fn homes_bases_personal_folders_and_profile_stores_are_refused() {
        for path in [
            "/",
            "/etc",
            "/home",
            "/home/tester",
            "/home/other/.cache/pip",
            "/home/tester/.cache",
            "/home/tester/.config",
            "/home/tester/.local",
            "/home/tester/.local/share",
            "/home/tester/.cache/../Documents",
            "/home/tester/Documents",
            "/home/tester/.ssh",
            "/home/tester/.ssh/cache",
            "/home/tester/.cargo",
            "/home/tester/.var/app",
            "/home/tester/.config/google-chrome/Default/IndexedDB",
            "/home/tester/.config/google-chrome/Default/Service Worker/Database",
        ] {
            assert!(protected(path), "{path}");
        }
    }
}
