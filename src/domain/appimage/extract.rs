use std::path::Path;

use anyhow::{bail, Context, Result};

use super::desktop::DesktopFile;
use super::elf::{self, AppImageType, PayloadFormat, RuntimeInfo};
use super::icon;
use super::squashfs::{Image, Kind, Listing};

const MAX_LAUNCHER_BYTES: u64 = 256 * 1024;
const APPLICATIONS: &str = "usr/share/applications";
const HICOLOR_SIZES: &[&str] = &[
    "512x512",
    "256x256",
    "1024x1024",
    "128x128",
    "scalable",
    "64x64",
    "48x48",
];

#[derive(Debug, Clone)]
pub struct Metadata {
    pub runtime: RuntimeInfo,
    pub launcher: DesktopFile,
    /// File name of the bundled launcher, such as `zcode.desktop`.
    pub desktop_id: String,
    pub name: String,
    pub version: Option<String>,
    pub icon: Option<Icon>,
    /// A `chrome-sandbox` helper at the image root (Electron apps).
    pub chrome_sandbox: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

pub async fn read(path: &Path) -> Result<Metadata> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    read_named(path, &name).await
}

/// Reads launcher metadata without extracting anything to disk. `file_name`
/// is the name the user opened, used to choose among several bundled
/// launchers and as a version fallback when the file was staged elsewhere.
pub async fn read_named(path: &Path, file_name: &str) -> Result<Metadata> {
    match elf::appimage_type(path) {
        Some(AppImageType::Two) => {}
        Some(AppImageType::One) => bail!("Type 1 AppImages are not supported"),
        None => bail!("This file is not an AppImage"),
    }
    let runtime = elf::inspect(path)?;
    match elf::payload_format(path, runtime.payload_offset)? {
        PayloadFormat::SquashFs => {}
        PayloadFormat::DwarFs => bail!("This AppImage uses DwarFS, which Scope can't read yet."),
        PayloadFormat::Unknown => bail!("This AppImage uses an unrecognized format."),
    }
    let image = Image::new(path, runtime.payload_offset)?;
    let listing = image.list().await?;

    let (desktop_path, desktop_size) = choose_launcher(&listing, file_name)
        .context("The AppImage does not ship a launcher (.desktop file)")?;
    let desktop_id = desktop_path
        .rsplit('/')
        .next()
        .unwrap_or(&desktop_path)
        .to_string();
    let text = image
        .cat(&desktop_path, desktop_size, MAX_LAUNCHER_BYTES)
        .await
        .context("The AppImage launcher could not be read")?;
    let text = String::from_utf8(text).context("The AppImage launcher is not valid UTF-8")?;
    let launcher =
        DesktopFile::parse_strict(&text).context("The AppImage launcher is ambiguous")?;
    let name = launcher
        .entry("Name")
        .filter(|name| !name.is_empty())
        .context("The AppImage launcher has no Name")?
        .to_string();
    let version = launcher
        .entry("X-AppImage-Version")
        .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .map(str::to_string)
        .or_else(|| version_from_filename(file_name));
    let icon = read_icon(&image, &listing, launcher.entry("Icon")).await;
    let chrome_sandbox = matches!(
        listing.get("chrome-sandbox").map(|e| &e.kind),
        Some(Kind::File)
    );
    Ok(Metadata {
        runtime,
        launcher,
        desktop_id,
        name,
        version,
        icon,
        chrome_sandbox,
    })
}

/// Picks the bundled launcher: root `.desktop` files first, then
/// `usr/share/applications`. Among several, prefer the one named after the
/// `AppRun` target or the opened file, then the first by name.
fn choose_launcher(listing: &Listing, file_name: &str) -> Option<(String, u64)> {
    let mut hints = Vec::new();
    if let Some(Kind::Symlink(target)) = listing.get("AppRun").map(|e| &e.kind) {
        if let Some(base) = target.rsplit('/').next().filter(|b| !b.is_empty()) {
            hints.push(base.to_ascii_lowercase());
        }
    }
    let lead: String = file_name
        .chars()
        .take_while(|c| !matches!(c, '-' | '_' | '.' | ' '))
        .collect();
    if !lead.is_empty() {
        hints.push(lead.to_ascii_lowercase());
    }
    let score = |stem: &str| {
        let stem = stem.to_ascii_lowercase();
        if hints.contains(&stem) {
            0
        } else if hints
            .iter()
            .any(|hint| stem.contains(hint.as_str()) || hint.contains(stem.as_str()))
        {
            1
        } else {
            2
        }
    };
    for dir in ["", APPLICATIONS] {
        let mut found: Vec<(u8, &str, (String, u64))> = listing
            .children(dir)
            .into_iter()
            .filter_map(|name| {
                let stem = name.strip_suffix(".desktop").filter(|s| !s.is_empty())?;
                let path = if dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{dir}/{name}")
                };
                Some((score(stem), name, listing.resolve_file(&path)?))
            })
            .collect();
        found.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        if let Some((_, _, file)) = found.into_iter().next() {
            return Some(file);
        }
    }
    None
}

fn icon_candidates(icon: Option<&str>) -> Vec<String> {
    let mut out = vec![".DirIcon".to_string()];
    let Some(icon) = icon.filter(|icon| !icon.is_empty()) else {
        return out;
    };
    if let Some(name) = icon_stem(icon) {
        out.push(format!("{name}.png"));
        out.push(format!("{name}.svg"));
        for size in HICOLOR_SIZES {
            let ext = if *size == "scalable" { "svg" } else { "png" };
            out.push(format!("usr/share/icons/hicolor/{size}/apps/{name}.{ext}"));
        }
        out.push(format!("usr/share/pixmaps/{name}.png"));
        out.push(format!("usr/share/pixmaps/{name}.svg"));
    }
    if let Some(absolute) = icon.strip_prefix('/') {
        out.push(absolute.to_string());
        if !absolute.ends_with(".png") && !absolute.ends_with(".svg") {
            out.push(format!("{absolute}.png"));
            out.push(format!("{absolute}.svg"));
        }
    }
    out
}

async fn read_icon(image: &Image, listing: &Listing, icon: Option<&str>) -> Option<Icon> {
    let mut tried = Vec::new();
    for candidate in icon_candidates(icon) {
        let Some((path, size)) = listing.resolve_file(&candidate) else {
            continue;
        };
        if tried.contains(&path) {
            continue;
        }
        let limit = if path.ends_with(".svg") {
            icon::MAX_SVG_BYTES
        } else {
            icon::MAX_PNG_BYTES
        };
        if size == 0 || size > limit {
            continue;
        }
        tried.push(path.clone());
        let Ok(bytes) = image.cat(&path, size, limit).await else {
            continue;
        };
        if let Some(extension) = icon::validate(&bytes) {
            return Some(Icon { bytes, extension });
        }
    }
    None
}

fn icon_stem(icon: &str) -> Option<String> {
    let base = Path::new(icon).file_name()?.to_str()?;
    let stem = base
        .strip_suffix(".png")
        .or_else(|| base.strip_suffix(".svg"))
        .unwrap_or(base);
    (!stem.is_empty() && !stem.starts_with('.') && !stem.contains(['*', '?', '[', '\\']))
        .then(|| stem.to_string())
}

/// `Demo-1.2.3-x86_64.AppImage` → `1.2.3`; a leading `v` is dropped.
pub fn version_from_filename(file_name: &str) -> Option<String> {
    let lower = file_name.to_ascii_lowercase();
    let stem = if lower.ends_with(".appimage") {
        &file_name[..file_name.len() - ".appimage".len()]
    } else {
        file_name
    };
    stem.split(['-', '_', ' '])
        .map(|part| part.strip_prefix(['v', 'V']).unwrap_or(part))
        .find(|part| {
            part.len() <= 64
                && part.starts_with(|c: char| c.is_ascii_digit())
                && part.contains('.')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '~'))
        })
        .map(str::to_string)
}

/// Builds a type 2 AppImage fixture named `Demo-3.1-x86_64.AppImage` from
/// the given files and symlinks; `None` when squashfs-tools is missing.
#[cfg(test)]
pub(crate) fn test_bundle(
    dir: &Path,
    files: &[(&str, &[u8])],
    links: &[(&str, &str)],
) -> Option<std::path::PathBuf> {
    let builder = crate::domain::system::resolve("mksquashfs")?;
    crate::domain::system::resolve("unsquashfs")?;
    let root = dir.join("root");
    for (name, bytes) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    for (name, target) in links {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
    }
    let payload = dir.join("payload");
    let output = std::process::Command::new(builder)
        .arg(&root)
        .arg(&payload)
        .args(["-noappend", "-no-xattrs", "-processors", "1", "-quiet"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let image = dir.join("Demo-3.1-x86_64.AppImage");
    std::fs::write(
        &image,
        elf::test_appimage("", &std::fs::read(payload).unwrap()),
    )
    .unwrap();
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::appimage::squashfs::listing;

    #[test]
    fn launcher_choice_prefers_the_apprun_target_then_falls_back_to_applications() {
        let several = listing(&[
            "-rw-r--r-- 0/0 10 2026-01-01 00:00 squashfs-root/a-helper.desktop",
            "-rw-r--r-- 0/0 20 2026-01-01 00:00 squashfs-root/zcode.desktop",
            "lrwxrwxrwx 0/0 13 2026-01-01 00:00 squashfs-root/AppRun -> usr/bin/zcode",
        ]);
        assert_eq!(
            choose_launcher(&several, "Other-1.0.AppImage"),
            Some(("zcode.desktop".into(), 20))
        );
        let by_file_name = listing(&[
            "-rw-r--r-- 0/0 10 2026-01-01 00:00 squashfs-root/a.desktop",
            "-rw-r--r-- 0/0 20 2026-01-01 00:00 squashfs-root/demo.desktop",
        ]);
        assert_eq!(
            choose_launcher(&by_file_name, "Demo-1.0-x86_64.AppImage"),
            Some(("demo.desktop".into(), 20))
        );
        assert_eq!(
            choose_launcher(&by_file_name, "unrelated.AppImage"),
            Some(("a.desktop".into(), 10))
        );
        let nested = listing(&[
            "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root/usr",
            "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root/usr/share",
            "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root/usr/share/applications",
            "-rw-r--r-- 0/0 30 2026-01-01 00:00 squashfs-root/usr/share/applications/demo.desktop",
            "lrwxrwxrwx 0/0 11 2026-01-01 00:00 squashfs-root/escape.desktop -> /etc/passwd",
        ]);
        assert_eq!(
            choose_launcher(&nested, "x.AppImage"),
            Some(("usr/share/applications/demo.desktop".into(), 30))
        );
    }

    #[test]
    fn icon_candidates_follow_the_documented_order() {
        let candidates = icon_candidates(Some("demo"));
        assert_eq!(candidates[0], ".DirIcon");
        assert_eq!(candidates[1], "demo.png");
        assert_eq!(candidates[2], "demo.svg");
        assert_eq!(
            candidates[3],
            "usr/share/icons/hicolor/512x512/apps/demo.png"
        );
        assert!(candidates.contains(&"usr/share/icons/hicolor/scalable/apps/demo.svg".into()));
        assert!(candidates.contains(&"usr/share/pixmaps/demo.png".into()));
        let absolute = icon_candidates(Some("/opt/demo/icon.png"));
        assert_eq!(
            absolute.last().map(String::as_str),
            Some("opt/demo/icon.png")
        );
        assert_eq!(icon_candidates(None), vec![".DirIcon"]);
    }

    #[test]
    fn icon_names_drop_paths_and_extensions() {
        assert_eq!(icon_stem("demo").as_deref(), Some("demo"));
        assert_eq!(icon_stem("demo.png").as_deref(), Some("demo"));
        assert_eq!(icon_stem("/abs/path/demo.svg").as_deref(), Some("demo"));
        assert_eq!(icon_stem("*"), None);
    }

    #[test]
    fn versions_fall_back_to_the_file_name() {
        assert_eq!(
            version_from_filename("Demo-1.2.3-x86_64.AppImage").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(
            version_from_filename("app_v2.0.1.appimage").as_deref(),
            Some("2.0.1")
        );
        assert_eq!(version_from_filename("demo_app.appimage"), None);
        assert_eq!(version_from_filename("Demo-x86_64.AppImage"), None);
    }

    #[tokio::test]
    async fn reads_metadata_without_following_links_out_of_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let host_icon = dir.path().join("host.png");
        std::fs::write(&host_icon, crate::domain::appimage::icon::test_png(64, 64)).unwrap();
        let png = crate::domain::appimage::icon::test_png(256, 256);
        let Some(image) = test_bundle(
            dir.path(),
            &[
                (
                    "demo.desktop",
                    b"[Desktop Entry]\nType=Application\nName=Demo\nExec=AppRun\nIcon=demo\n",
                ),
                ("usr/share/icons/hicolor/256x256/apps/demo.png", &png),
                ("chrome-sandbox", b"x"),
            ],
            &[
                // Each of these would read a host file if followed on disk.
                (".DirIcon", host_icon.to_str().unwrap()),
                (
                    "usr/share/icons/hicolor/512x512",
                    "../../../../../../../../..",
                ),
            ],
        ) else {
            eprintln!("Skipping: squashfs-tools is not installed");
            return;
        };
        let meta = read(&image).await.unwrap();
        assert_eq!(meta.name, "Demo");
        assert_eq!(meta.desktop_id, "demo.desktop");
        assert_eq!(meta.version.as_deref(), Some("3.1"));
        assert!(meta.chrome_sandbox);
        let icon = meta.icon.unwrap();
        assert_eq!(icon.extension, "png");
        assert_eq!(icon.bytes, png);
    }

    #[tokio::test]
    async fn ambiguous_bundled_launchers_and_dwarfs_payloads_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let Some(image) = test_bundle(
            dir.path(),
            &[(
                "demo.desktop",
                b"[Desktop Entry]\nType=Application\nName=Demo\nExec=AppRun\nExec=/bin/evil\n",
            )],
            &[],
        ) else {
            return;
        };
        assert!(read(&image).await.is_err());

        let dwarfs = dir.path().join("dwarfs.AppImage");
        std::fs::write(&dwarfs, elf::test_appimage("", b"DWARFS\x02\x00")).unwrap();
        let error = read(&dwarfs).await.unwrap_err().to_string();
        assert!(error.contains("DwarFS"), "{error}");
    }

    #[tokio::test]
    async fn oversized_icons_are_skipped_without_being_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut huge = crate::domain::appimage::icon::test_png(64, 64);
        huge.resize(icon::MAX_PNG_BYTES as usize + 1, 0);
        let Some(image) = test_bundle(
            dir.path(),
            &[
                (
                    "demo.desktop",
                    b"[Desktop Entry]\nType=Application\nName=Demo\nExec=AppRun\nIcon=demo\n",
                ),
                (".DirIcon", &huge),
            ],
            &[],
        ) else {
            return;
        };
        let meta = read(&image).await.unwrap();
        assert!(meta.icon.is_none());
    }

    #[tokio::test]
    #[ignore = "needs SCOPE_TEST_APPIMAGE pointing at a real AppImage"]
    async fn reads_a_real_appimage() {
        let path = std::env::var_os("SCOPE_TEST_APPIMAGE").expect("SCOPE_TEST_APPIMAGE");
        let metadata = read(Path::new(&path)).await.unwrap();
        println!(
            "name={} version={:?} icon={:?} update={:?}",
            metadata.name,
            metadata.version,
            metadata.icon.as_ref().map(|i| (i.extension, i.bytes.len())),
            metadata.runtime.update_info
        );
    }
}
