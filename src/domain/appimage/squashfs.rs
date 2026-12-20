//! Read-only access to an AppImage's SquashFS payload. Nothing is extracted to
//! disk: one bounded `unsquashfs -lln` listing describes every entry, symlinks
//! are resolved here over that listing without leaving the image, and only the
//! chosen regular files are read with a size-bounded `unsquashfs -cat`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncRead, AsyncReadExt as _};

const MAX_LISTING_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 1_000_000;
const MAX_ERROR_BYTES: usize = 16 * 1024;
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const CAT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LINK_HOPS: usize = 16;
const MAX_COMPONENTS: usize = 256;
const ROOT: &str = "squashfs-root";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink(String),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub size: u64,
}

/// Every entry of the image keyed by its path relative to the image root
/// (`""` is the root itself, `"usr/share"` a nested directory).
#[derive(Debug, Default, Clone)]
pub struct Listing {
    entries: HashMap<String, Entry>,
}

impl Listing {
    pub fn parse(text: &str) -> Result<Self> {
        let mut entries = HashMap::new();
        for line in text.split('\n').filter(|line| !line.is_empty()) {
            let Some((path, entry)) = parse_line(line)? else {
                continue;
            };
            if entries.len() >= MAX_ENTRIES {
                bail!("The AppImage contains too many files to inspect");
            }
            if entries.insert(path, entry).is_some() {
                bail!("The AppImage file listing is ambiguous");
            }
        }
        if !matches!(entries.get("").map(|e| &e.kind), Some(Kind::Dir)) {
            bail!("The AppImage has no readable root directory");
        }
        Ok(Self { entries })
    }

    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.entries.get(path)
    }

    /// Names of the direct children of `dir`, sorted.
    pub fn children(&self, dir: &str) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .entries
            .keys()
            .filter_map(|path| {
                let rest = if dir.is_empty() {
                    path.as_str()
                } else {
                    path.strip_prefix(dir)?.strip_prefix('/')?
                };
                (!rest.is_empty() && !rest.contains('/')).then_some(rest)
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// Resolves `path` to a regular file, following symlinks in every
    /// component. Absolute targets and `..` above the image root are refused,
    /// so the result always names a real file inside the image.
    pub fn resolve_file(&self, path: &str) -> Option<(String, u64)> {
        let mut pending: Vec<String> = path.split('/').rev().map(str::to_string).collect();
        let mut resolved: Vec<String> = Vec::new();
        let mut hops = 0;
        let mut last = None;
        while let Some(component) = pending.pop() {
            if pending.len() + resolved.len() > MAX_COMPONENTS {
                return None;
            }
            match component.as_str() {
                "" | "." => continue,
                ".." => {
                    resolved.pop()?;
                    last = None;
                    continue;
                }
                _ => {}
            }
            let mut candidate = resolved.join("/");
            if !candidate.is_empty() {
                candidate.push('/');
            }
            candidate.push_str(&component);
            let entry = self.entries.get(&candidate)?;
            match &entry.kind {
                Kind::Symlink(target) => {
                    hops += 1;
                    if hops > MAX_LINK_HOPS || target.starts_with('/') || target.is_empty() {
                        return None;
                    }
                    pending.extend(target.split('/').rev().map(str::to_string));
                    last = None;
                }
                Kind::Dir => {
                    resolved.push(component);
                    last = None;
                }
                Kind::File => {
                    if pending.iter().any(|c| !c.is_empty() && c != ".") {
                        return None;
                    }
                    resolved.push(component);
                    last = Some(entry.size);
                }
                Kind::Other => return None,
            }
        }
        Some((resolved.join("/"), last?))
    }
}

/// Parses one `unsquashfs -lln` line: `perms uid/gid size date time path`.
/// Device nodes (whose size column holds `major, minor`) are skipped.
fn parse_line(line: &str) -> Result<Option<(String, Entry)>> {
    let malformed = || anyhow::anyhow!("The AppImage file listing could not be read");
    if line.starts_with(['c', 'b']) {
        return Ok(None);
    }
    let mut rest = line;
    let mut fields = [""; 5];
    for field in &mut fields {
        rest = rest.trim_start_matches(' ');
        let end = rest.find(' ').ok_or_else(malformed)?;
        *field = &rest[..end];
        rest = &rest[end..];
    }
    let path = rest.strip_prefix(' ').ok_or_else(malformed)?;
    let [perms, _owner, size, _date, _time] = fields;
    let size: u64 = size.parse().map_err(|_| malformed())?;
    let relative = |name: &str| -> Result<String> {
        let rest = name.strip_prefix(ROOT).ok_or_else(malformed)?;
        if rest.is_empty() {
            return Ok(String::new());
        }
        let rest = rest.strip_prefix('/').ok_or_else(malformed)?;
        if rest.is_empty()
            || rest
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return Err(malformed());
        }
        Ok(rest.to_string())
    };
    let (path, kind) = match perms.as_bytes().first() {
        Some(b'-') => (relative(path)?, Kind::File),
        Some(b'd') => (relative(path)?, Kind::Dir),
        Some(b'l') => {
            // The size column is the target's byte length, which tells apart
            // names and targets that themselves contain " -> ".
            let size = usize::try_from(size).map_err(|_| malformed())?;
            let split = path.len().checked_sub(size).ok_or_else(malformed)?;
            if !path.is_char_boundary(split) {
                return Err(malformed());
            }
            let (name, target) = path.split_at(split);
            let name = name.strip_suffix(" -> ").ok_or_else(malformed)?;
            (relative(name)?, Kind::Symlink(target.to_string()))
        }
        Some(_) => (relative(path)?, Kind::Other),
        None => return Err(malformed()),
    };
    Ok(Some((path, Entry { kind, size })))
}

/// Paths passed to `unsquashfs -cat` are glob patterns; refuse anything that
/// could match more than the one resolved file.
fn literal_pattern(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.contains(['*', '?', '[', ']', '\\', '\n'])
}

pub struct Image {
    unsquashfs: PathBuf,
    file: PathBuf,
    offset: u64,
}

impl Image {
    pub fn new(file: &Path, offset: u64) -> Result<Self> {
        let unsquashfs = crate::domain::system::resolve("unsquashfs")
            .context("Reading AppImages needs unsquashfs (the squashfs-tools package)")?;
        Ok(Self {
            unsquashfs,
            file: file.to_path_buf(),
            offset,
        })
    }

    fn base_args(&self) -> Vec<OsString> {
        vec![
            "-o".into(),
            self.offset.to_string().into(),
            "-p".into(),
            "1".into(),
            "-da".into(),
            "4".into(),
            "-fr".into(),
            "4".into(),
        ]
    }

    pub async fn list(&self) -> Result<Listing> {
        let mut args = self.base_args();
        args.push("-lln".into());
        args.push(self.file.clone().into());
        let output = run_bounded(&self.unsquashfs, &args, MAX_LISTING_BYTES, LIST_TIMEOUT)
            .await
            .context("Could not list the AppImage contents")?;
        let text = String::from_utf8(output)
            .map_err(|_| anyhow::anyhow!("The AppImage contains file names Scope cannot read"))?;
        Listing::parse(&text)
    }

    /// Reads one regular file whose listed size is `size`, refusing anything
    /// larger than `limit` before starting and any output that differs from
    /// the listed size.
    pub async fn cat(&self, path: &str, size: u64, limit: u64) -> Result<Vec<u8>> {
        if !literal_pattern(path) {
            bail!("The AppImage file name cannot be read safely");
        }
        if size > limit {
            bail!("The AppImage file is too large to read");
        }
        let mut args = self.base_args();
        args.push("-cat".into());
        args.push(self.file.clone().into());
        args.push(path.into());
        let bytes = run_bounded(&self.unsquashfs, &args, size as usize, CAT_TIMEOUT).await?;
        if bytes.len() as u64 != size {
            bail!("The AppImage file did not match its listing");
        }
        Ok(bytes)
    }
}

async fn run_bounded(
    program: &Path,
    args: &[OsString],
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut command = tokio::process::Command::new(program);
    command
        .process_group(0)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().context("Could not start unsquashfs")?;
    let stdout = child.stdout.take().context("Missing unsquashfs output")?;
    let stderr = child.stderr.take().context("Missing unsquashfs errors")?;
    let read = tokio::time::timeout(timeout, async {
        tokio::try_join!(
            bounded_output(stdout, limit),
            bounded_output(stderr, MAX_ERROR_BYTES),
            async { child.wait().await.map_err(anyhow::Error::from) },
        )
    })
    .await;
    let (output, errors, status) = match read {
        Ok(Ok(result)) => result,
        other => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            match other {
                Ok(Err(error)) => return Err(error),
                _ => bail!("Reading the AppImage timed out"),
            }
        }
    };
    if !status.success() {
        let message = String::from_utf8_lossy(&errors);
        let message = message
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("unsquashfs failed");
        bail!(
            "unsquashfs could not read the AppImage: {}",
            message.trim().chars().take(256).collect::<String>()
        );
    }
    Ok(output)
}

pub(super) async fn bounded_output(
    reader: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        bail!("AppImage output is larger than expected");
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) fn listing(lines: &[&str]) -> Listing {
    let mut text = String::from("drwxr-xr-x 0/0 100 2026-01-01 00:00 squashfs-root\n");
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    Listing::parse(&text).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "\
drwxrwxr-x 1000/1000               140 2026-12-20 13:50 squashfs-root
lrwxrwxrwx 1000/1000                 8 2026-12-20 13:50 squashfs-root/.DirIcon -> demo.png
lrwxrwxrwx 1000/1000                11 2026-12-20 13:50 squashfs-root/abs -> /etc/passwd
-rw-rw-r-- 1000/1000                23 2026-12-20 13:50 squashfs-root/demo.desktop
lrwxrwxrwx 1000/1000                45 2026-12-20 13:50 squashfs-root/demo.png -> usr/share/icons/hicolor/256x256/apps/demo.png
drwxrwxr-x 1000/1000                24 2026-12-20 13:50 squashfs-root/dir with space
-rw-rw-r-- 1000/1000                 1 2026-12-20 13:50 squashfs-root/dir with space/f
prw-rw-r-- 1000/1000                 0 2026-12-20 13:50 squashfs-root/fifo
crw-r--r-- 0/0                  1,   3 2026-12-20 13:50 squashfs-root/null
drwxrwxr-x 1000/1000                28 2026-12-20 13:50 squashfs-root/usr
drwxrwxr-x 1000/1000                28 2026-12-20 13:50 squashfs-root/usr/share
lrwxrwxrwx 1000/1000                 2 2026-12-20 13:50 squashfs-root/usr/up -> ..
drwxrwxr-x 1000/1000                30 2026-12-20 13:50 squashfs-root/usr/share/icons
drwxrwxr-x 1000/1000                30 2026-12-20 13:50 squashfs-root/usr/share/icons/hicolor
drwxrwxr-x 1000/1000                27 2026-12-20 13:50 squashfs-root/usr/share/icons/hicolor/256x256
drwxrwxr-x 1000/1000                31 2026-12-20 13:50 squashfs-root/usr/share/icons/hicolor/256x256/apps
-rw-rw-r-- 1000/1000                 3 2026-12-20 13:50 squashfs-root/usr/share/icons/hicolor/256x256/apps/demo.png
lrwxrwxrwx 1000/1000                 6 2026-12-20 13:50 squashfs-root/we -> ird -> a -> b
lrwxrwxrwx 1000/1000                 4 2026-12-20 13:50 squashfs-root/loop -> loop
lrwxrwxrwx 1000/1000                 3 2026-12-20 13:50 squashfs-root/icons -> usr
";

    #[test]
    fn parses_types_sizes_and_symlink_targets() {
        let listing = Listing::parse(LISTING).unwrap();
        assert_eq!(
            listing.get("demo.desktop"),
            Some(&Entry {
                kind: Kind::File,
                size: 23
            })
        );
        assert_eq!(
            listing.get("we -> ird").map(|e| &e.kind),
            Some(&Kind::Symlink("a -> b".into()))
        );
        assert_eq!(listing.get("dir with space/f").map(|e| e.size), Some(1));
        assert_eq!(listing.get("fifo").map(|e| &e.kind), Some(&Kind::Other));
        assert!(listing.get("null").is_none());
        assert_eq!(
            listing.children(""),
            vec![
                ".DirIcon",
                "abs",
                "demo.desktop",
                "demo.png",
                "dir with space",
                "fifo",
                "icons",
                "loop",
                "usr",
                "we -> ird"
            ]
        );
    }

    #[test]
    fn symlinks_resolve_only_inside_the_image() {
        let listing = Listing::parse(LISTING).unwrap();
        let icon = "usr/share/icons/hicolor/256x256/apps/demo.png";
        assert_eq!(listing.resolve_file(".DirIcon"), Some((icon.into(), 3)));
        assert_eq!(listing.resolve_file("demo.png"), Some((icon.into(), 3)));
        // Intermediate symlinked directories are followed in the listing, never on disk.
        assert_eq!(
            listing.resolve_file("icons/share/icons/hicolor/256x256/apps/demo.png"),
            Some((icon.into(), 3))
        );
        assert_eq!(
            listing.resolve_file("usr/up/demo.desktop"),
            Some(("demo.desktop".into(), 23))
        );
        assert_eq!(listing.resolve_file("abs"), None, "absolute targets");
        assert_eq!(listing.resolve_file("../etc/passwd"), None);
        assert_eq!(listing.resolve_file("usr/up/../x"), None);
        assert_eq!(listing.resolve_file("loop"), None, "bounded hops");
        assert_eq!(listing.resolve_file("usr"), None, "directories");
        assert_eq!(listing.resolve_file("fifo"), None);
        assert_eq!(listing.resolve_file("demo.desktop/x"), None);
        assert_eq!(listing.resolve_file("missing.png"), None);
    }

    #[test]
    fn malformed_or_ambiguous_listings_fail_closed() {
        assert!(Listing::parse("garbage\n").is_err());
        assert!(Listing::parse("-rw-r--r-- 0/0 1 2026-01-01 00:00 squashfs-root/a\n").is_err());
        let duplicated = "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root\n\
-rw-r--r-- 0/0 1 2026-01-01 00:00 squashfs-root/a\n\
-rw-r--r-- 0/0 9 2026-01-01 00:00 squashfs-root/a\n";
        assert!(Listing::parse(duplicated).is_err());
        let escaping = "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root\n\
-rw-r--r-- 0/0 1 2026-01-01 00:00 squashfs-root/../a\n";
        assert!(Listing::parse(escaping).is_err());
        let short_target = "drwxr-xr-x 0/0 1 2026-01-01 00:00 squashfs-root\n\
lrwxrwxrwx 0/0 99 2026-01-01 00:00 squashfs-root/a -> b\n";
        assert!(Listing::parse(short_target).is_err());
    }

    #[test]
    fn only_literal_paths_are_read() {
        assert!(literal_pattern("usr/share/icons/a.png"));
        assert!(literal_pattern("dir with space/f"));
        for path in ["", "/etc/passwd", "*.png", "a?", "[ab]", "a\\b"] {
            assert!(!literal_pattern(path), "{path}");
        }
    }

    #[tokio::test]
    async fn oversized_output_is_rejected() {
        assert!(bounded_output(&b"12345"[..], 4).await.is_err());
        assert_eq!(bounded_output(&b"1234"[..], 4).await.unwrap(), b"1234");
    }
}
