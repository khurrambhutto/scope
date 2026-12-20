use anyhow::{bail, Result};
use std::path::PathBuf;
use std::time::Duration;

use super::{
    targets::{Discovery, Target},
    DetailEffect,
};
use crate::domain::{
    package::{InstallScope, InstalledPackage},
    system::capture_stdout,
};

fn info_args(pkg: &InstalledPackage) -> Result<[&str; 4]> {
    let scope = match pkg.install_scope {
        Some(InstallScope::User) => "--user",
        Some(InstallScope::System) => "--system",
        None => bail!("Flatpak installation scope is missing. Rescan to inspect this app."),
    };
    let id = pkg.package_id.as_str();
    if id.is_empty()
        || !id.as_bytes()[0].is_ascii_alphabetic()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        bail!("Invalid Flatpak app id");
    }
    Ok(["info", scope, "--show-location", id])
}

pub(super) async fn discover(pkg: &InstalledPackage) -> Result<Discovery> {
    let output = capture_stdout("flatpak", &info_args(pkg)?, Duration::from_secs(5))
        .await
        .map_err(|_| anyhow::anyhow!("Flatpak deployment location could not be read"))?;
    let location = PathBuf::from(output.trim());
    if !location.is_absolute() || output.lines().count() != 1 {
        bail!("Flatpak returned an invalid deployment location");
    }
    let mut discovery = Discovery::default();
    discovery.add(
        "Application",
        location.display().to_string(),
        DetailEffect::Removed,
        Target::Directory(location),
    );
    if let Some(home) = std::env::var_os("HOME") {
        add_data(
            &mut discovery,
            PathBuf::from(home).join(".var/app").join(&pkg.package_id),
        );
    } else {
        discovery.unknown("User data", "Home directory unavailable");
    }
    Ok(discovery)
}

/// `flatpak uninstall` keeps `~/.var/app/<id>`; the uninstall preview offers it
/// as a separate choice, so it stays under Review until the modal authorizes it.
fn add_data(discovery: &mut Discovery, root: PathBuf) {
    if matches!(root.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return;
    }
    discovery.add(
        "User data",
        root.display().to_string(),
        DetailEffect::Review,
        Target::Directory(root),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package::PackageSource;

    #[test]
    fn lookup_uses_recorded_scope_and_rejects_missing_scope() {
        for (scope, flag) in [
            (InstallScope::User, "--user"),
            (InstallScope::System, "--system"),
        ] {
            let pkg =
                InstalledPackage::new_scoped(PackageSource::Flatpak, "org.example.App", scope);
            assert_eq!(
                info_args(&pkg).unwrap(),
                ["info", flag, "--show-location", "org.example.App"]
            );
        }
        assert!(info_args(&InstalledPackage::new(
            PackageSource::Flatpak,
            "org.example.App"
        ))
        .is_err());
    }

    #[test]
    fn existing_user_data_is_one_review_row_and_missing_data_is_omitted() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".var/app/org.example.App");
        let mut discovery = Discovery::default();
        add_data(&mut discovery, root.clone());
        assert!(discovery.details.items.is_empty());
        std::fs::create_dir_all(root.join("config")).unwrap();
        add_data(&mut discovery, root);
        assert_eq!(discovery.details.items.len(), 1);
        assert_eq!(discovery.details.items[0].effect, DetailEffect::Review);
    }
}
