//! Deciding whether an opened AppImage replaces an installed one. A matching
//! name alone is not enough: the installed copy must share the embedded update
//! information, or carry the same name plus the same window class or bundled
//! launcher file. Otherwise the new AppImage installs side by side.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{bail, Result};

use super::desktop::DesktopFile;
use super::extract::Metadata;
use super::managed::{self, Integration};
use super::{AppImageInstallation, Roots};

pub(super) struct Replacement {
    pub installation: AppImageInstallation,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    UpdateInformation,
    WindowClass,
    DesktopId,
}

/// Finds the installed copy this AppImage replaces. When several qualify, the
/// strongest match wins, then the first path.
pub(super) async fn find(
    roots: &Roots,
    integrations: &HashMap<PathBuf, Integration>,
    meta: &Metadata,
) -> Option<Replacement> {
    let mut paths: Vec<&PathBuf> = integrations.keys().collect();
    paths.sort();
    let mut best: Option<(Match, Replacement)> = None;
    for path in paths {
        let integration = &integrations[path];
        let Ok(existing) = managed::installation(roots, path, integration) else {
            continue;
        };
        let Some(strength) = identity_match(&existing, integration, meta).await else {
            continue;
        };
        if best.as_ref().is_none_or(|(current, _)| strength < *current) {
            best = Some((
                strength,
                Replacement {
                    installation: existing,
                    version: integration.version.clone(),
                },
            ));
        }
    }
    best.map(|(_, found)| found)
}

async fn identity_match(
    existing: &AppImageInstallation,
    integration: &Integration,
    meta: &Metadata,
) -> Option<Match> {
    if meta.runtime.update_info.is_some() && existing.update_info == meta.runtime.update_info {
        return Some(Match::UpdateInformation);
    }
    if !integration
        .name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case(&meta.name))
    {
        return None;
    }
    let installed_class = DesktopFile::read_strict(&existing.launcher)
        .ok()
        .and_then(|file| file.entry("StartupWMClass").map(str::to_string));
    if let (Some(installed), Some(new)) = (
        installed_class.filter(|c| !c.is_empty()),
        meta.launcher.entry("StartupWMClass"),
    ) {
        if installed == new {
            return Some(Match::WindowClass);
        }
    }
    let installed = super::extract::read(&existing.path).await.ok()?;
    (installed.desktop_id == meta.desktop_id).then_some(Match::DesktopId)
}

fn numeric(version: &str) -> Option<Vec<u64>> {
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    version
        .split('.')
        .map(|part| {
            (!part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        })
        .collect()
}

fn compare(a: &[u64], b: &[u64]) -> Ordering {
    let len = a.len().max(b.len());
    (0..len)
        .map(|i| {
            a.get(i)
                .copied()
                .unwrap_or(0)
                .cmp(&b.get(i).copied().unwrap_or(0))
        })
        .find(|order| order.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// Blocks clear downgrades (both versions dotted numbers) and describes the
/// change for the plan notes.
pub(super) fn version_note(
    installed: Option<&str>,
    new: Option<&str>,
    path: &std::path::Path,
) -> Result<String> {
    let path = path.display();
    let (Some(installed), Some(new)) = (installed, new) else {
        return Ok(format!(
            "Replaces the installed copy at {path}, keeping its launcher settings."
        ));
    };
    match (numeric(installed), numeric(new)) {
        (Some(a), Some(b)) if compare(&b, &a) == Ordering::Less => bail!(
            "This AppImage is version {new}, older than the installed {installed}. Scope does not replace a newer version with an older one."
        ),
        (Some(_), Some(_)) => Ok(format!(
            "Replaces version {installed} at {path} with {new}, keeping its launcher settings."
        )),
        _ if installed == new => Ok(format!(
            "Replaces version {installed} at {path}, keeping its launcher settings."
        )),
        _ => Ok(format!(
            "Replaces version {installed} at {path} with {new}, keeping its launcher settings. Scope could not tell which version is newer."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn clear_downgrades_are_blocked_and_other_changes_are_noted() {
        let path = Path::new("/home/u/AppImages/demo.appimage");
        assert!(version_note(Some("1.10.0"), Some("1.9"), path).is_err());
        assert!(version_note(Some("v2.0"), Some("1.99.99"), path).is_err());
        let up = version_note(Some("1.9"), Some("1.10"), path).unwrap();
        assert!(up.contains("1.9") && up.contains("1.10"), "{up}");
        assert!(version_note(Some("1.0"), Some("1.0.0"), path).is_ok());
        let unknown = version_note(Some("2.0-beta"), Some("1.0"), path).unwrap();
        assert!(unknown.contains("could not tell"), "{unknown}");
        assert!(version_note(None, Some("1.0"), path).is_ok());
    }

    #[test]
    fn numeric_versions_ignore_a_leading_v_and_reject_suffixes() {
        assert_eq!(numeric("v1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(numeric("1.2-rc1"), None);
        assert_eq!(numeric(""), None);
        assert_eq!(compare(&[1, 2], &[1, 2, 0]), Ordering::Equal);
    }
}
