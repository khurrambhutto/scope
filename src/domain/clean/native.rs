//! Cleanup through a tool's own command, for storage Scope must not delete
//! as files. The commands are fixed here; nothing from the UI reaches them.

use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};

use super::rules::{Base, Bases};
use crate::domain::operations::{AuthMethod, OperationResult};
use crate::domain::system;

const TIMEOUT: Duration = Duration::from_secs(15 * 60);
const JOURNAL: &str = "/var/log/journal";
const JOURNAL_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const APT_ARCHIVES: &str = "/var/cache/apt/archives";

/// Tool commands a rule may name.
const TOOL_COMMANDS: &[&[&str]] = &[&["uv", "cache", "prune"]];

pub(super) fn is_known_tool_command(command: &[String]) -> bool {
    TOOL_COMMANDS.iter().any(|known| *known == command)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Native {
    /// A known tool command from the bundled rules.
    Tool(Vec<String>),
    /// Archived system logs older than two weeks.
    Journal,
    /// Package files APT already installed.
    AptDownloads,
    /// Runtimes no app of the user's Flatpak installation uses.
    FlatpakRuntimes,
}

impl Native {
    pub fn requires_auth(&self) -> bool {
        matches!(self, Self::Journal | Self::AptDownloads)
    }
}

pub(super) fn tool_available(command: &[String]) -> bool {
    is_known_tool_command(command) && system::which(&command[0])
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

pub(super) fn has_user_flatpak_runtimes(bases: &Bases) -> bool {
    system::which("flatpak")
        && bases
            .root(Base::Data)
            .is_some_and(|data| files(&data.join("flatpak/runtime")).next().is_some())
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

pub(super) async fn run(native: &Native) -> Result<()> {
    let result = match native {
        Native::Tool(command) => {
            if !is_known_tool_command(command) {
                bail!("This cleanup command is not known");
            }
            let Some(program) = system::resolve(&command[0]) else {
                bail!("{} is no longer installed", command[0]);
            };
            let args: Vec<&str> = command[1..].iter().map(String::as_str).collect();
            let mut prepared = tokio::process::Command::new(&program);
            prepared.args(&args);
            system::run_prepared(
                prepared,
                &program.display().to_string(),
                &args,
                TIMEOUT,
                &|_| {},
            )
            .await
        }
        Native::Journal => {
            elevated("journalctl", &["--vacuum-time=2weeks"], AuthMethod::Pkexec).await
        }
        Native::AptDownloads => elevated("apt-get", &["clean"], AuthMethod::Pkexec).await,
        Native::FlatpakRuntimes => {
            elevated(
                "flatpak",
                &["uninstall", "--user", "--unused", "-y", "--noninteractive"],
                AuthMethod::None,
            )
            .await
        }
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
    fn only_listed_tool_commands_are_known() {
        let command = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(is_known_tool_command(&command("uv cache prune")));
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
