use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;

use super::targets::Discovery;
use crate::domain::{package::InstalledPackage, rpm};

pub(super) async fn discover(pkg: &InstalledPackage) -> Result<Discovery> {
    let (files, configs) = rpm::files(&pkg.package_id).await?;
    tokio::task::spawn_blocking(move || group(&files, &configs)).await?
}

fn group(files: &str, configs: &str) -> Result<Discovery> {
    let configs: HashSet<PathBuf> = configs
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('/'))
        .map(PathBuf::from)
        .collect();
    super::apt::group_paths(
        files,
        configs,
        "DNF does not identify app-created user files",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::package_details::DetailEffect;

    #[test]
    fn package_files_and_configuration_are_grouped_for_removal() {
        let result = group(
            "/etc/htoprc\n/usr/share/example/htop\n/usr/share/doc/htop/README\n",
            "/etc/htoprc\n",
        )
        .unwrap();
        let labels: Vec<_> = result
            .details
            .items
            .iter()
            .map(|item| (item.label.as_str(), item.effect))
            .collect();
        assert!(labels.contains(&("Configuration", DetailEffect::Removed)));
        assert!(labels.contains(&("Application", DetailEffect::Removed)));
        assert!(labels.contains(&("Documentation", DetailEffect::Removed)));
    }

    #[test]
    fn packages_without_files_are_reported_as_unavailable() {
        assert!(group("", "").is_err());
    }
}
