//! Reviewed installation layouts. Each names an exact root, the executable a
//! launcher may start, and the bundled files that prove the folder is that
//! app. Anything else stays discovery-only.

use std::io::Read as _;

use super::*;

/// Zed's install script unpacks each channel into `~/.local/zed<suffix>.app`
/// and copies `share/applications/<app id>.desktop` from the bundle:
/// <https://zed.dev/install.sh>, <https://zed.dev/docs/uninstall>.
const ZED_CHANNELS: &[(&str, &str)] = &[
    ("", "dev.zed.Zed"),
    ("-preview", "dev.zed.Zed-Preview"),
    ("-nightly", "dev.zed.Zed-Nightly"),
    ("-dev", "dev.zed.Zed-Dev"),
];

/// Google Antigravity's Linux archive extracted into `~/.local/share`, with
/// its Electron binary beside an optional wrapper script.
const ANTIGRAVITY_ROOT: &str = ".local/share/Antigravity";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    AppDir,
    Zed {
        suffix: &'static str,
        app_id: &'static str,
    },
    Antigravity,
}

pub(super) struct Layout {
    pub root: PathBuf,
    kind: Kind,
}

pub(super) struct Bundled {
    pub metadata: Vec<(PathBuf, Identity)>,
    pub version: Option<String>,
}

pub(super) fn locate(home: &Path, executable: &Path) -> Result<Layout> {
    let parent = executable.parent();
    if executable.file_name().is_some_and(|name| name == "AppRun")
        && parent.and_then(Path::parent) == Some(home.join(".local/opt").as_path())
        && parent
            .and_then(Path::file_name)
            .is_some_and(|name| !name.to_string_lossy().starts_with('.'))
    {
        return Ok(Layout {
            root: parent.context("AppDir has no root")?.to_path_buf(),
            kind: Kind::AppDir,
        });
    }
    for &(suffix, app_id) in ZED_CHANNELS {
        let root = home.join(format!(".local/zed{suffix}.app"));
        if executable == root.join("bin/zed") || executable == root.join("bin/cli") {
            return Ok(Layout {
                root,
                kind: Kind::Zed { suffix, app_id },
            });
        }
    }
    let root = home.join(ANTIGRAVITY_ROOT);
    if executable == root.join("antigravity") || executable == root.join("antigravity-bin") {
        return Ok(Layout {
            root,
            kind: Kind::Antigravity,
        });
    }
    bail!("Only reviewed app installations are supported")
}

impl Layout {
    pub(super) fn check(&self, name: &str) -> Result<Bundled> {
        let root = &self.root;
        match self.kind {
            Kind::AppDir => {
                ordinary_dir(&root.join("usr"))?;
                let mut metadata = Vec::new();
                for entry in std::fs::read_dir(root)? {
                    let path = entry?.path();
                    if path.extension().is_some_and(|ext| ext == "desktop")
                        && names_app(&path, name)?
                    {
                        metadata.push((path.clone(), Identity::read(&path)?));
                    }
                }
                if metadata.is_empty() {
                    bail!("The installation has no matching bundled application metadata");
                }
                Ok(Bundled {
                    metadata,
                    version: None,
                })
            }
            Kind::Zed { suffix, app_id } => {
                ordinary_dir(&root.join("bin"))?;
                ordinary_dir(&root.join("libexec"))?;
                let editor = root.join("libexec/zed-editor");
                let mut metadata = vec![(editor.clone(), executable_file(&editor)?)];
                let manifest = [
                    format!("share/applications/{app_id}.desktop"),
                    format!("share/applications/zed{suffix}.desktop"),
                ]
                .into_iter()
                .map(|relative| root.join(relative))
                .find(|path| path.symlink_metadata().is_ok())
                .context("Zed's bundled launcher is missing")?;
                if !names_app(&manifest, name)? {
                    bail!("Zed's bundled launcher names a different app");
                }
                metadata.push((manifest.clone(), Identity::read(&manifest)?));
                Ok(Bundled {
                    metadata,
                    version: None,
                })
            }
            Kind::Antigravity => {
                ordinary_dir(&root.join("resources"))?;
                let archive = root.join("resources/app.asar");
                let identity = Identity::read(&archive)?;
                let package = crate::domain::app_bundle::asar_package(&archive)
                    .context("Antigravity's bundled package metadata is unreadable")?;
                if !package
                    .product_name
                    .as_deref()
                    .is_some_and(|product| product.eq_ignore_ascii_case(name))
                    || !package
                        .name
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case("antigravity"))
                {
                    bail!("Antigravity's bundled metadata names a different app");
                }
                let binary = ["antigravity-bin", "antigravity"]
                    .into_iter()
                    .map(|file| root.join(file))
                    .find(|path| is_elf(path))
                    .context("Antigravity's application binary is missing")?;
                let mut metadata = vec![(archive, identity)];
                metadata.push((binary.clone(), executable_file(&binary)?));
                Ok(Bundled {
                    metadata,
                    version: crate::domain::app_bundle::clean_version(package.version),
                })
            }
        }
    }
}

fn names_app(path: &Path, name: &str) -> Result<bool> {
    Identity::read(path)?;
    let manifest = DesktopFile::read(path)?;
    Ok(manifest.entry("Type") == Some("Application")
        && manifest
            .entry("Name")
            .is_some_and(|value| value.eq_ignore_ascii_case(name)))
}

fn ordinary_dir(path: &Path) -> Result<()> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) || path.canonicalize()? != path {
        bail!("{} is missing or linked", path.display());
    }
    Ok(())
}

fn executable_file(path: &Path) -> Result<Identity> {
    let identity = Identity::read(path)?;
    if !path.is_file() || path.symlink_metadata()?.mode() & 0o111 == 0 {
        bail!("{} is not an executable file", path.display());
    }
    Ok(identity)
}

fn is_elf(path: &Path) -> bool {
    let mut magic = [0_u8; 4];
    path.symlink_metadata().is_ok_and(|m| m.is_file())
        && std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut magic))
            .is_ok()
        && &magic == b"\x7fELF"
}
