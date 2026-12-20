//! Read-only discovery of systemd units an APT package ships or that run one of
//! its files, so the uninstall preview can mention background services that
//! `dpkg -L` alone hides (AnyDesk's install script writes
//! `/etc/systemd/system/anydesk.service`). Nothing here calls `systemctl`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const UNIT_TYPES: &[&str] = &["service", "socket", "timer", "path"];
/// Directories whose units count as shipped when dpkg lists them.
const SHIPPED_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/lib/systemd/system",
    "/usr/lib/systemd/system",
    "/etc/systemd/user",
    "/lib/systemd/user",
    "/usr/lib/systemd/user",
];
/// Directories searched for units another source wrote that run a package file.
const SCANNED_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/lib/systemd/system",
    "/usr/lib/systemd/system",
];
const MAX_UNIT_BYTES: u64 = 64 * 1024;
const MAX_ENTRIES: usize = 10_000;
const BUDGET: Duration = Duration::from_secs(2);
const SHOWN: usize = 4;

/// Disclosure lines for `files` (the package's dpkg file list). `scripts` holds
/// its prerm/postrm text; a unit those scripts name is expected to be removed.
pub(super) fn disclosures(root: &Path, files: &str, scripts: &str) -> Vec<String> {
    let owned: BTreeSet<&str> = files.lines().filter(|line| line.starts_with('/')).collect();
    let mut removed = BTreeSet::new();
    for path in &owned {
        let path = Path::new(path);
        if path
            .parent()
            .is_some_and(|dir| SHIPPED_DIRS.iter().any(|shipped| dir == Path::new(shipped)))
        {
            if let Some(name) = unit_name(path) {
                removed.insert(name);
            }
        }
    }
    let mut remaining = BTreeSet::new();
    for (name, program) in runner_units(root, &removed) {
        if !owns(&owned, &program) {
            continue;
        }
        if mentions(scripts, &name) {
            removed.insert(name);
        } else {
            remaining.insert(name);
        }
    }
    let mut lines = Vec::new();
    if !removed.is_empty() {
        lines.push(format!("Stops and removes the {}.", describe(&removed)));
    }
    if !remaining.is_empty() {
        let verb = if remaining.len() == 1 { "runs" } else { "run" };
        lines.push(format!(
            "The {} also {verb} this app and may remain after uninstalling.",
            describe(&remaining)
        ));
    }
    lines
}

fn unit_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let (_, kind) = name.rsplit_once('.')?;
    (UNIT_TYPES.contains(&kind) && !name.starts_with('.')).then(|| name.to_owned())
}

fn mentions(scripts: &str, unit: &str) -> bool {
    scripts.match_indices(unit).any(|(start, _)| {
        let after = scripts.as_bytes().get(start + unit.len()).copied();
        let before = start.checked_sub(1).map(|index| scripts.as_bytes()[index]);
        let part = |byte: u8| byte.is_ascii_alphanumeric() || b"._@-".contains(&byte);
        before.is_none_or(|byte| !part(byte)) && after.is_none_or(|byte| !part(byte))
    })
}

/// "anydesk background service", "a and b background services", where
/// `.service` is implied and other unit types keep their suffix.
fn describe(units: &BTreeSet<String>) -> String {
    let names: Vec<&str> = units
        .iter()
        .map(|unit| unit.strip_suffix(".service").unwrap_or(unit))
        .collect();
    let shown = &names[..names.len().min(SHOWN)];
    let list = match (shown, names.len() - shown.len()) {
        ([only], 0) => (*only).to_owned(),
        (items, 0) => format!(
            "{} and {}",
            items[..items.len() - 1].join(", "),
            items[items.len() - 1]
        ),
        (items, more) => format!("{} and {more} more", items.join(", ")),
    };
    let noun = if names.len() == 1 {
        "service"
    } else {
        "services"
    };
    format!("{list} background {noun}")
}

/// Units in the scanned directories (and `*.wants`/`*.requires` links in
/// them) with the program each one's `ExecStart` runs. Bounded by entry count
/// and time; a partial scan only shortens the disclosure.
fn runner_units(root: &Path, skip: &BTreeSet<String>) -> Vec<(String, String)> {
    let started = Instant::now();
    let mut seen_dirs = BTreeSet::new();
    let mut seen = skip.clone();
    let mut found = Vec::new();
    let mut entries = 0usize;
    let mut pending: Vec<PathBuf> = SCANNED_DIRS
        .iter()
        .map(|dir| root.join(dir.trim_start_matches('/')))
        .collect();
    let mut nested = 0;
    while let Some(dir) = pending.pop() {
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if !seen_dirs.insert(canonical) {
            continue;
        }
        let Ok(listing) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in listing.flatten() {
            entries += 1;
            if entries > MAX_ENTRIES || started.elapsed() > BUDGET {
                return found;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if (name.ends_with(".wants") || name.ends_with(".requires"))
                && nested < 256
                && path.is_dir()
            {
                nested += 1;
                pending.push(path);
                continue;
            }
            let Some(unit) = unit_name(&path) else {
                continue;
            };
            if seen.contains(&unit) {
                continue;
            }
            let Some(text) = super::read_bounded(&path, MAX_UNIT_BYTES) else {
                continue;
            };
            seen.insert(unit.clone());
            if let Some(program) = exec_start(&text) {
                found.push((unit, program));
            }
        }
    }
    found
}

/// The program of the first `ExecStart=`, without systemd's `-@:+!` prefixes.
fn exec_start(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        if key.trim() != "ExecStart" {
            return None;
        }
        let command = value.trim().trim_start_matches(['-', '@', ':', '+', '!']);
        let program = command.split_whitespace().next()?.trim_matches(['"', '\'']);
        (!program.is_empty()).then(|| program.to_owned())
    })
}

/// Whether dpkg lists `program`, allowing for merged-/usr spellings and the
/// fixed directories systemd searches for a bare program name.
fn owns(owned: &BTreeSet<&str>, program: &str) -> bool {
    let candidates: Vec<String> = if program.starts_with('/') {
        vec![program.to_owned()]
    } else if program.contains('/') {
        return false;
    } else {
        ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin"]
            .iter()
            .map(|dir| format!("{dir}/{program}"))
            .collect()
    };
    candidates.iter().any(|path| {
        let alternate = path.strip_prefix("/usr").map(str::to_owned).or_else(|| {
            ["/bin/", "/sbin/", "/lib/"]
                .iter()
                .any(|prefix| path.starts_with(prefix))
                .then(|| format!("/usr{path}"))
        });
        owned.contains(path.as_str()) || alternate.is_some_and(|alt| owned.contains(alt.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const ANYDESK_FILES: &str =
        "/usr\n/usr/bin\n/usr/bin/anydesk\n/usr/share/anydesk/files/systemd/anydesk.service\n";
    const ANYDESK_UNIT: &str = "[Unit]\nDescription=AnyDesk\n\n[Service]\nType=simple\nExecStart=/usr/bin/anydesk --service\n";

    #[test]
    fn script_written_unit_running_a_package_file_is_disclosed() {
        let root = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "/etc/systemd/system/anydesk.service",
            ANYDESK_UNIT,
        );
        std::os::unix::fs::symlink(root.path().join("etc/systemd/system/anydesk.service"), {
            let wants = root
                .path()
                .join("etc/systemd/system/multi-user.target.wants");
            std::fs::create_dir_all(&wants).unwrap();
            wants.join("anydesk.service")
        })
        .unwrap();
        write(
            root.path(),
            "/usr/lib/systemd/system/other.service",
            "[Service]\nExecStart=/usr/bin/other\n",
        );
        let scripts = "deb-systemd-invoke stop anydesk || true\nrm /etc/systemd/system/anydesk.service || true\n";
        assert_eq!(
            disclosures(root.path(), ANYDESK_FILES, scripts),
            ["Stops and removes the anydesk background service."]
        );
        assert_eq!(
            disclosures(root.path(), ANYDESK_FILES, ""),
            ["The anydesk background service also runs this app and may remain after uninstalling."]
        );
    }

    #[test]
    fn shipped_units_are_listed_without_reading_unit_directories() {
        let root = tempfile::tempdir().unwrap();
        let files = "/lib/systemd/system/tailscaled.service\n/lib/systemd/system/tailscale-online.target\n/lib/systemd/system/tailscale-wait-online.service\n/usr/sbin/tailscaled\n/usr/share/doc/x.service\n";
        assert_eq!(
            disclosures(root.path(), files, ""),
            ["Stops and removes the tailscale-wait-online and tailscaled background services."]
        );
        assert!(disclosures(root.path(), "/usr/bin/tool\n", "").is_empty());
    }

    #[test]
    fn exec_start_prefixes_merged_usr_and_bare_names_resolve_to_owned_files() {
        assert_eq!(
            exec_start("ExecStartPre=/bin/true\nExecStart = -@/usr/bin/x --flag\n").as_deref(),
            Some("/usr/bin/x")
        );
        assert_eq!(exec_start("[Unit]\nDescription=x\n"), None);
        let owned: BTreeSet<&str> = ["/usr/bin/x", "/sbin/y"].into();
        assert!(owns(&owned, "/usr/bin/x"));
        assert!(owns(&owned, "/bin/x"));
        assert!(owns(&owned, "/usr/sbin/y"));
        assert!(owns(&owned, "x"));
        assert!(!owns(&owned, "/usr/bin/xx"));
        assert!(!owns(&owned, "bin/x"));
    }

    #[test]
    fn masked_units_and_unrelated_scripts_are_ignored() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("etc/systemd/system");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("/dev/null", dir.join("anydesk.service")).unwrap();
        assert!(disclosures(root.path(), ANYDESK_FILES, "").is_empty());
        assert!(!mentions("rm anydesk.service.bak", "anydesk.service"));
        assert!(mentions(
            "rm '/etc/systemd/system/anydesk.service'",
            "anydesk.service"
        ));
    }

    #[test]
    fn many_units_are_summarized() {
        let units: BTreeSet<String> =
            ["a.service", "b.socket", "c.service", "d.timer", "e.service"]
                .iter()
                .map(|unit| unit.to_string())
                .collect();
        assert_eq!(
            describe(&units),
            "a, b.socket, c, d.timer and 1 more background services"
        );
    }
}
