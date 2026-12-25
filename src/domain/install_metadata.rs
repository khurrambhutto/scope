use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallMetadata {
    pub description: Option<String>,
    pub homepage: Option<String>,
    #[serde(skip)]
    pub icon: Option<Arc<PreviewIcon>>,
}

#[derive(Debug)]
pub struct PreviewIcon {
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl PartialEq for PreviewIcon {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Eq for PreviewIcon {}

impl PreviewIcon {
    pub fn url(&self) -> String {
        crate::domain::icons::icon_url(&self.path)
    }
}

/// Joins Debian-style wrapped description lines into paragraphs. The first
/// line (the synopsis) stands alone, ` .` separates paragraphs, and verbatim
/// (double-indented) or list lines keep their own line.
fn reflow(text: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut previous_kept_break = false;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line == "(none)" {
            continue;
        }
        if index == 0 {
            if !line.is_empty() {
                paragraphs.push(line.to_string());
            }
            continue;
        }
        if line.is_empty() || line == "." {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            previous_kept_break = false;
            continue;
        }
        let keeps_break = raw.starts_with("  ")
            || line.starts_with(['-', '*', '\u{2022}'])
            || line.starts_with(|c: char| c.is_ascii_digit()) && line.contains(". ");
        if current.is_empty() {
            current.push_str(line);
        } else {
            current.push(if keeps_break || previous_kept_break {
                '\n'
            } else {
                ' '
            });
            current.push_str(line);
        }
        previous_kept_break = keeps_break;
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs.join("\n\n")
}

impl InstallMetadata {
    pub fn new(description: Option<&str>, homepage: Option<&str>) -> Self {
        let description = description
            .map(|text| {
                reflow(text)
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .take(4096)
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty());
        let homepage = homepage.and_then(|value| {
            let url = url::Url::parse(value.trim()).ok()?;
            (matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none())
            .then(|| url.to_string())
        });
        Self {
            description,
            homepage,
            icon: None,
        }
    }

    pub fn with_icon(mut self, bytes: &[u8], extension: &str) -> Self {
        if !matches!(extension, "png" | "svg") || bytes.len() > 4 * 1024 * 1024 {
            return self;
        }
        if let Ok(directory) = tempfile::Builder::new()
            .prefix("scope-install-icon-")
            .tempdir()
        {
            let path = directory.path().join(format!("icon.{extension}"));
            if std::fs::write(&path, bytes).is_ok() {
                self.icon = Some(Arc::new(PreviewIcon {
                    path,
                    _directory: directory,
                }));
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_debian_lines_become_paragraphs() {
        let metadata = InstallMetadata::new(
            Some(
                "Native Linux application launcher\n Search and open apps. The first run sets up the\n Alt+Space shortcut.\n .\n Features:\n  - fast\n  - small",
            ),
            None,
        );
        assert_eq!(
            metadata.description.as_deref(),
            Some(
                "Native Linux application launcher\n\nSearch and open apps. The first run sets up the Alt+Space shortcut.\n\nFeatures:\n- fast\n- small"
            )
        );
    }

    #[test]
    fn package_descriptions_keep_paragraphs_without_debian_indentation() {
        let metadata =
            InstallMetadata::new(Some("Disk usage viewer\n .\n Find large files."), None);
        assert_eq!(
            metadata.description.as_deref(),
            Some("Disk usage viewer\n\nFind large files.")
        );
    }

    #[test]
    fn homepage_links_allow_only_web_urls_without_credentials() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:secret@example.com",
            "steam://install/123",
            "not a url",
        ] {
            assert!(
                InstallMetadata::new(None, Some(url)).homepage.is_none(),
                "{url}"
            );
        }
        assert_eq!(
            InstallMetadata::new(None, Some("https://example.com/app"))
                .homepage
                .as_deref(),
            Some("https://example.com/app")
        );
    }

    #[test]
    fn preview_icons_stay_available_until_the_last_plan_copy_is_dropped() {
        let metadata = InstallMetadata::default().with_icon(b"\x89PNG\r\n\x1a\n", "png");
        let path = metadata.icon.as_ref().unwrap().path.clone();
        let copy = metadata.clone();
        drop(metadata);
        assert!(path.is_file());
        drop(copy);
        assert!(!path.exists());
    }
}
