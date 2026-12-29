//! Cleanup through a tool's own command, for storage Scope must not delete
//! as files. The commands are fixed here; nothing from the UI reaches them.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};

use super::flatpak;
use crate::domain::operations::{AuthMethod, OperationResult};
use crate::domain::system;

const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const JOURNAL: &str = "/var/log/journal";
const JOURNAL_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const APT_ARCHIVES: &str = "/var/cache/apt/archives";

/// Tool commands a rule may name.
const TOOL_COMMANDS: &[&[&str]] = &[&["uv", "cache", "prune"], &["pnpm", "store", "prune"]];

pub(super) fn is_known_tool_command(command: &[String]) -> bool {
    TOOL_COMMANDS.iter().any(|known| *known == command)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Native {
    /// A known tool command from the bundled rules.
    Tool(Vec<String>, std::path::PathBuf, super::folder::FileId),
    /// Archived system logs older than two weeks.
    Journal([u8; 32]),
    /// Package files APT already installed.
    AptDownloads([u8; 32]),
    /// Runtimes no app of the user's Flatpak installation uses.
    FlatpakRuntimes(flatpak::Refs),
}

impl Native {
    pub(super) fn review(&self) -> Result<Self> {
        match self {
            Self::Journal(_) => Ok(Self::Journal(fingerprint(Path::new(JOURNAL), true)?)),
            Self::AptDownloads(_) => Ok(Self::AptDownloads(fingerprint(
                Path::new(APT_ARCHIVES),
                false,
            )?)),
            _ => Ok(self.clone()),
        }
    }

    pub fn requires_auth(&self) -> bool {
        matches!(self, Self::Journal(_) | Self::AptDownloads(_))
    }
}

// Bind the visible archive inventory to the plan. A size comparison alone
// misses different files occupying the same number of blocks.
fn fingerprint(root: &Path, journal: bool) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut paths = vec![root.to_owned()];
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if journal && entry.file_type()?.is_dir() {
            for log in std::fs::read_dir(entry.path())? {
                let log = log?;
                if log.file_name().to_string_lossy().contains('@') {
                    paths.push(log.path());
                }
                anyhow::ensure!(paths.len() < 100_000, "Archive limit exceeded");
            }
        } else if !journal {
            paths.push(entry.path());
        }
        anyhow::ensure!(paths.len() < 100_000, "Archive limit exceeded");
    }
    paths.sort();
    for path in paths {
        let m = path.symlink_metadata()?;
        anyhow::ensure!(!m.is_symlink(), "Linked archive path");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
        for value in [
            m.dev(),
            m.ino(),
            m.len(),
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ] {
            hash.update(value.to_le_bytes());
        }
    }
    Ok(hash.finalize().into())
}

pub(super) fn tool(command: &[String]) -> Option<Native> {
    if !is_known_tool_command(command) {
        return None;
    }
    let path = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&command[0]))
        .chain(system::resolve(&command[0]))
        .find(|p| p.is_file())?
        .canonicalize()
        .ok()?;
    let file = path.file_name()?.to_str()?;
    if file != command[0] && !(command[0] == "pnpm" && matches!(file, "pnpm.cjs" | "pnpm.js")) {
        return None;
    }
    let meta = path.metadata().ok()?;
    if meta.mode() & 0o111 == 0
        || ![0, rustix::process::geteuid().as_raw()].contains(&meta.uid())
        || meta.mode() & 0o002 != 0
    {
        return None;
    }
    Some(Native::Tool(
        command.to_vec(),
        path,
        super::folder::FileId::of(&meta),
    ))
}

/// Bytes of archived journal files that ended more than two weeks ago.
pub(super) fn journal_bytes() -> u64 {
    old_journal_bytes(Path::new(JOURNAL), SystemTime::now())
}

fn old_journal_bytes(root: &Path, now: SystemTime) -> u64 {
    files(root)
        .flat_map(|machine| files(&machine).collect::<Vec<_>>())
        .filter(|path| {
            // `system.journal` is live; archived files carry an `@` name.
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains('@'))
        })
        .filter_map(|path| path.symlink_metadata().ok())
        .filter(|found| {
            found.is_file()
                && found
                    .modified()
                    .ok()
                    .and_then(|at| now.duration_since(at).ok())
                    .is_some_and(|age| age > JOURNAL_AGE)
        })
        .map(|found| allocated(&found))
        .sum()
}

pub(super) fn apt_bytes() -> u64 {
    files(Path::new(APT_ARCHIVES))
        .filter(|path| path.extension().is_some_and(|extension| extension == "deb"))
        .filter_map(|path| path.symlink_metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .map(|found| allocated(&found))
        .sum()
}

fn files(folder: &Path) -> impl Iterator<Item = std::path::PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
}

fn allocated(metadata: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(metadata) * 512
}

pub(super) async fn run(native: &Native, root: Option<&Path>) -> Result<()> {
    anyhow::ensure!(
        native.review()? == *native,
        "Archive inventory changed. Scan again."
    );
    let result = match native {
        Native::Tool(command, program, id) => {
            if !is_known_tool_command(command) {
                bail!("This cleanup command is not known");
            }
            anyhow::ensure!(
                *id == super::folder::FileId::of(&program.symlink_metadata()?),
                "Cleanup executable changed since the scan"
            );
            let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
            let mut prepared = tokio::process::Command::new(program);
            let root = root.ok_or_else(|| anyhow::anyhow!("Missing cache path"))?;
            prepared.args(&args).current_dir("/");
            let isolated;
            if command[0] == "pnpm" {
                // pnpm also prunes its metadata cache. Keep it out of the user's
                // unrelated stores and ignore project/global config overrides.
                isolated = tempfile::tempdir()?;
                let tmp = isolated.path();
                prepared
                    .env_clear()
                    .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                    .env("HOME", tmp)
                    .env("XDG_CACHE_HOME", tmp)
                    .env("XDG_CONFIG_HOME", tmp)
                    .env("XDG_DATA_HOME", tmp)
                    .env("CI", "1")
                    .arg("--store-dir")
                    .arg(root);
                let root_text = root
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("Invalid store path"))?;
                let tmp_text = tmp
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("Invalid temporary path"))?;
                let result = system::capture_output_context(
                    program
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("Invalid pnpm path"))?,
                    &["store", "path", "--store-dir", root_text],
                    &[
                        ("HOME", tmp_text),
                        ("XDG_CACHE_HOME", tmp_text),
                        ("XDG_CONFIG_HOME", tmp_text),
                        ("XDG_DATA_HOME", tmp_text),
                        ("CI", "1"),
                    ],
                    Some(Path::new("/")),
                    Duration::from_secs(10),
                )
                .await?;
                let store = Path::new(result.stdout.trim());
                anyhow::ensure!(
                    result.success
                        && store.parent() == Some(root)
                        && store
                            .file_name()
                            .and_then(|s| s.to_str())
                            .and_then(|s| s.strip_prefix('v'))
                            .and_then(|s| s.parse::<u32>().ok())
                            .is_some()
                        && store.symlink_metadata()?.is_dir(),
                    "pnpm did not confirm the reviewed store"
                );
            } else {
                prepared.arg("--cache-dir").arg(root).arg("--no-config");
            }
            system::run_prepared(
                prepared,
                &program.display().to_string(),
                &args,
                TIMEOUT,
                &|_| {},
            )
            .await
        }
        Native::Journal(_) => {
            elevated("journalctl", &["--vacuum-time=2weeks"], AuthMethod::Pkexec).await
        }
        Native::AptDownloads(_) => {
            elevated(
                "apt-get",
                &[
                    "-o",
                    "Dir::Cache::archives=/var/cache/apt/archives/",
                    "clean",
                ],
                AuthMethod::Pkexec,
            )
            .await
        }
        Native::FlatpakRuntimes(refs) => return flatpak::remove(refs).await,
    };
    if result.success {
        Ok(())
    } else if native.requires_auth() && result.exit_code == Some(126) {
        bail!("Authentication was cancelled")
    } else {
        bail!("{}", result.message)
    }
}

async fn elevated(program: &str, args: &[&str], auth: AuthMethod) -> OperationResult {
    system::run_elevated(program, args, auth, TIMEOUT, &|_| {}).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_archive_replacement_requires_another_scan() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("example.deb");
        std::fs::write(&file, b"abc").unwrap();
        let original = fingerprint(temp.path(), false).unwrap();
        std::fs::write(temp.path().join("new"), b"def").unwrap();
        std::fs::rename(temp.path().join("new"), file).unwrap();
        assert_ne!(original, fingerprint(temp.path(), false).unwrap());
    }

    #[test]
    fn only_listed_tool_commands_are_known() {
        let command = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(is_known_tool_command(&command("uv cache prune")));
        assert!(is_known_tool_command(&command("pnpm store prune")));
        assert!(!is_known_tool_command(&command("pnpm store prune --force")));
        for other in ["uv cache clean", "uv", "rm -rf /", "uv cache prune --force"] {
            assert!(!is_known_tool_command(&command(other)), "{other}");
        }
    }

    #[test]
    fn journal_estimate_counts_only_old_archived_files() {
        let root = tempfile::tempdir().unwrap();
        let machine = root.path().join("machine");
        std::fs::create_dir(&machine).unwrap();
        let now = SystemTime::now();
        for (name, days) in [
            ("system.journal", 30),
            ("system@1-2-3.journal", 30),
            ("user-1000@4.journal~", 1),
        ] {
            let file = std::fs::File::create(machine.join(name)).unwrap();
            std::io::Write::write_all(&mut &file, &[1; 8192]).unwrap();
            file.sync_all().unwrap();
            file.set_modified(now - Duration::from_secs(days * 24 * 60 * 60))
                .unwrap();
        }
        let bytes = old_journal_bytes(root.path(), now);
        assert!((8192..16_384).contains(&bytes), "{bytes}");
    }
}
