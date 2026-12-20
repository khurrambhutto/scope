//! Command links in `~/.local/bin` that point into a verified installation,
//! such as the `zed` link Zed's install script creates.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LinkIdentity {
    device: u64,
    inode: u64,
    owner: u32,
    target: PathBuf,
}

impl LinkIdentity {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let m = path
            .symlink_metadata()
            .with_context(|| format!("Cannot inspect {}", path.display()))?;
        if !m.is_symlink() {
            bail!("{} is no longer a link", path.display());
        }
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            owner: m.uid(),
            target: std::fs::read_link(path)?,
        })
    }
}

/// Lists owned links directly in `~/.local/bin` whose absolute, literal target
/// lies inside `root`. Relative or `..` targets and linked folders are left alone.
pub(super) fn collect(
    roots: &Roots,
    root: &Path,
    owner: u32,
) -> Result<Vec<(PathBuf, LinkIdentity)>> {
    let bin = roots.home.join(".local/bin");
    match bin.symlink_metadata() {
        Ok(m) if m.is_dir() && bin.canonicalize()? == bin => {}
        Ok(_) => return Ok(Vec::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("Cannot inspect ~/.local/bin"),
    }
    let mut links = Vec::new();
    for (count, entry) in std::fs::read_dir(&bin)?.enumerate() {
        if count >= ENTRY_LIMIT {
            bail!("~/.local/bin has too many entries to inspect");
        }
        let path = entry?.path();
        let Ok(identity) = LinkIdentity::read(&path) else {
            continue;
        };
        let literal = identity.target.is_absolute()
            && identity.target.components().all(|c| {
                matches!(
                    c,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            });
        if literal && identity.owner == owner && identity.target.starts_with(root) {
            links.push((path, identity));
        }
    }
    links.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(links)
}
