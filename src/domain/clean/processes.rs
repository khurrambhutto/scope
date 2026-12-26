//! Which programs run right now, so a cache in use is left alone.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use anyhow::{bail, Result};

/// The kernel cuts process names to this length.
const COMM_LENGTH: usize = 15;

#[derive(Debug, Default)]
pub(super) struct Running {
    names: HashSet<String>,
    flatpaks: HashSet<String>,
    snaps: HashSet<String>,
}

impl Running {
    pub fn now() -> Result<Self> {
        Self::read(Path::new("/proc"), rustix::process::geteuid().as_raw())
    }

    fn read(proc: &Path, owner: u32) -> Result<Self> {
        let mut running = Self::default();
        let mut seen = false;
        for entry in std::fs::read_dir(proc)?.filter_map(Result::ok) {
            if !entry
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|byte| byte.is_ascii_digit())
            {
                continue;
            }
            // A process that ends mid-read no longer uses anything.
            if !entry.metadata().is_ok_and(|found| found.uid() == owner) {
                continue;
            }
            seen = true;
            running.add(&entry.path());
        }
        if !seen {
            bail!("Running apps could not be checked");
        }
        Ok(running)
    }

    fn add(&mut self, process: &Path) {
        if let Ok(comm) = std::fs::read_to_string(process.join("comm")) {
            self.names.insert(comm.trim_end().to_string());
        }
        if let Ok(exe) = std::fs::read_link(process.join("exe")) {
            self.add_name(exe.to_string_lossy().trim_end_matches(" (deleted)"));
        }
        // Scripts run as their interpreter; the second argument names them,
        // or the third after `python -m`. Some set a title such as
        // `npm install x`, whose first word is the program.
        if let Ok(arguments) = std::fs::read(process.join("cmdline")) {
            let mut arguments = arguments
                .split(|byte| *byte == 0)
                .map(String::from_utf8_lossy);
            if let Some(program) = arguments.next() {
                self.add_name(&program);
                self.add_name(program.split(' ').next().unwrap_or_default());
            }
            let script = arguments.next();
            let script = if script.as_deref() == Some("-m") {
                arguments.next()
            } else {
                script
            };
            if let Some(script) = script {
                self.add_name(&script);
            }
        }
        if let Ok(groups) = std::fs::read_to_string(process.join("cgroup")) {
            for unit in groups.split(['/', '\n']) {
                let unit = unit.replace("\\x2d", "-");
                if let Some(id) = unit
                    .strip_prefix("app-flatpak-")
                    .and_then(|rest| rest.rsplit_once('-'))
                {
                    self.flatpaks.insert(id.0.to_string());
                } else if let Some(name) = unit
                    .strip_prefix("snap.")
                    .and_then(|rest| rest.split('.').next())
                {
                    self.snaps.insert(name.to_string());
                }
            }
        }
        if let Ok(environment) = std::fs::read(process.join("environ")) {
            for value in environment.split(|byte| *byte == 0) {
                if let Some(id) = value.strip_prefix(b"FLATPAK_ID=") {
                    self.flatpaks
                        .insert(String::from_utf8_lossy(id).into_owned());
                }
            }
        }
    }

    fn add_name(&mut self, path: &str) {
        if let Some(name) = path.rsplit('/').next().filter(|name| !name.is_empty()) {
            self.names.insert(name.to_string());
        }
    }

    /// The first of `programs` that runs.
    pub fn program<'a>(&self, programs: &'a [String]) -> Option<&'a str> {
        programs.iter().map(String::as_str).find(|name| {
            self.names.contains(*name)
                || name
                    .get(..COMM_LENGTH)
                    .is_some_and(|short| self.names.contains(short))
        })
    }

    pub fn flatpak(&self, id: &str) -> bool {
        self.flatpaks.contains(id)
    }

    pub fn snap(&self, name: &str) -> bool {
        self.snaps.contains(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(proc: &Path, pid: &str, comm: &str, cmdline: &[u8], cgroup: &str) {
        let dir = proc.join(pid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        std::fs::write(dir.join("cmdline"), cmdline).unwrap();
        std::fs::write(dir.join("cgroup"), cgroup).unwrap();
    }

    #[test]
    fn programs_scripts_long_names_and_sandboxes_are_recognised() {
        let proc = tempfile::tempdir().unwrap();
        let owner = proc.path().metadata().unwrap().uid();
        assert!(Running::read(proc.path(), owner).is_err());
        process(
            proc.path(),
            "10",
            "node",
            b"node\0/usr/bin/yarn\0add\0",
            "0::/a\n",
        );
        process(proc.path(), "11", "a-very-long-pro", b"", "0::/a\n");
        process(
            proc.path(),
            "12",
            "bwrap",
            b"",
            "0::/user.slice/app-flatpak-org.example.My\\x2dApp-1234.scope\n",
        );
        process(
            proc.path(),
            "13",
            "x",
            b"",
            "0::/user.slice/snap.firefox.firefox-1.scope\n",
        );
        process(
            proc.path(),
            "14",
            "python3",
            b"python3\0-m\0pip\0install\0",
            "0::/a\n",
        );
        process(proc.path(), "15", "npx tool", b"npx tool\0", "0::/a\n");
        let running = Running::read(proc.path(), owner).unwrap();
        let named = |name: &str| running.program(&[name.to_string()]).is_some();
        assert!(named("node") && named("yarn") && named("a-very-long-program"));
        assert!(named("pip") && named("npx") && !named("install"));
        assert!(!named("npm") && !named("add"));
        assert!(running.flatpak("org.example.My-App") && !running.flatpak("org.example"));
        assert!(running.snap("firefox") && !running.snap("fire"));
    }
}
