use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::domain::safety::is_valid_dnf_name;
use crate::domain::system::{capture_output_env, ProcessOutput, TRUNCATED};

pub const DNF: &str = "dnf5";
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const BATCH: usize = 256;
const ROW_FORMAT: &str =
    "%{NAME}\t%{EPOCHNUM}\t%{VERSION}\t%{RELEASE}\t%{ARCH}\t%{SIZE}\t%{SUMMARY}\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub version: String,
    pub display_version: String,
    pub size_bytes: u64,
    pub summary: String,
}

pub fn is_available() -> bool {
    crate::domain::system::which("rpm")
        && crate::domain::system::which(DNF)
        && !Path::new("/run/ostree-booted").exists()
}

pub fn version(epoch: &str, version: &str, release: &str) -> String {
    match epoch {
        "" | "0" => format!("{version}-{release}"),
        epoch => format!("{epoch}:{version}-{release}"),
    }
}

pub async fn installed(names: &[String]) -> Result<Vec<Installed>> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let names: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| is_valid_dnf_name(name))
        .collect();
    for batch in names.chunks(BATCH) {
        let mut args = vec!["-q", "--qf", ROW_FORMAT, "--"];
        args.extend(batch);
        let output = run("rpm", &args).await?;
        if !output.success && output.exit_code != Some(1) {
            bail!("Could not read installed packages: {}", output.stderr.trim());
        }
        for row in parse_installed(&output.stdout) {
            if seen.insert(row.name.clone()) {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

pub fn parse_installed(output: &str) -> Vec<Installed> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let [name, epoch, ver, release, _arch, size, summary] = fields.as_slice() else {
                return None;
            };
            if !is_valid_dnf_name(name) || ver.is_empty() || release.is_empty() {
                return None;
            }
            Some(Installed {
                name: (*name).into(),
                version: version(epoch, ver, release),
                display_version: (*ver).into(),
                size_bytes: size.parse().unwrap_or(0),
                summary: (*summary).into(),
            })
        })
        .collect()
}

pub async fn user_installed() -> Result<Vec<String>> {
    let output = run(
        DNF,
        &["-C", "-q", "repoquery", "--userinstalled", "--qf", "%{name}\n"],
    )
    .await?;
    if !output.success {
        bail!(
            "Could not read installed packages: {}",
            first_line(&output.stderr)
        );
    }
    Ok(names(&output.stdout))
}

pub async fn upgrades(names: &[&str]) -> Result<HashMap<String, String>> {
    let mut args = vec![
        "-C",
        "-q",
        "repoquery",
        "--upgrades",
        "--qf",
        "%{name}\t%{evr}\n",
    ];
    if !names.is_empty() {
        args.push("--");
        args.extend(names);
    }
    let output = run(DNF, &args).await?;
    if !output.success {
        bail!("{}", update_error(&output.stderr));
    }
    Ok(parse_upgrades(&output.stdout))
}

pub fn parse_upgrades(output: &str) -> HashMap<String, String> {
    let mut upgrades = HashMap::new();
    for line in output.lines() {
        let Some((name, version)) = line.trim().split_once('\t') else {
            continue;
        };
        if is_valid_dnf_name(name) && !version.is_empty() {
            upgrades
                .entry(name.to_string())
                .or_insert_with(|| version.to_string());
        }
    }
    upgrades
}

fn update_error(stderr: &str) -> String {
    if stderr.contains("Cache-only enabled but no cache") {
        "package information isn't downloaded yet".into()
    } else {
        first_line(stderr)
    }
}

pub async fn owners(paths: &[PathBuf]) -> Result<HashSet<String>> {
    let mut owners = HashSet::new();
    for batch in paths.chunks(BATCH) {
        let mut args = vec!["-qf", "--qf", "%{NAME}\n", "--"];
        let paths: Vec<_> = batch.iter().map(|path| path.to_string_lossy()).collect();
        args.extend(paths.iter().map(|path| path.as_ref()));
        let output = run("rpm", &args).await?;
        if !output.success && output.exit_code.is_none() {
            bail!("Could not read file owners");
        }
        owners.extend(names(&output.stdout));
    }
    Ok(owners)
}

pub async fn owner_of(path: &Path) -> Result<Vec<String>> {
    let path = path.to_string_lossy();
    let output = run("rpm", &["-qf", "--qf", "%{NAME}\n", "--", &path]).await?;
    if output.success {
        Ok(names(&output.stdout))
    } else if output.stdout.contains("is not owned by any package")
        || output.stderr.contains("No such file or directory")
    {
        Ok(Vec::new())
    } else {
        bail!("Could not read the owner of {path}")
    }
}

pub async fn files(name: &str) -> Result<(String, String)> {
    if !is_valid_dnf_name(name) {
        bail!("This package name is not valid");
    }
    let file_args = ["-ql", "--", name];
    let config_args = ["-qc", "--", name];
    let (files, configs) = tokio::join!(run("rpm", &file_args), run("rpm", &config_args));
    let (files, configs) = (files?, configs?);
    if !files.success || !configs.success {
        bail!("Package files could not be read");
    }
    if files.stdout.contains(TRUNCATED) || configs.stdout.contains(TRUNCATED) {
        bail!("Package file list exceeds the inspection limit");
    }
    Ok((without_placeholder(files.stdout), without_placeholder(configs.stdout)))
}

fn without_placeholder(output: String) -> String {
    if output.trim() == "(contains no files)" {
        String::new()
    } else {
        output
    }
}

fn names(output: &str) -> Vec<String> {
    let mut names: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|name| is_valid_dnf_name(name))
        .map(String::from)
        .collect();
    names.sort();
    names.dedup();
    names
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .to_string()
}

async fn run(program: &str, args: &[&str]) -> Result<ProcessOutput> {
    capture_output_env(program, args, &[("LC_ALL", "C")], QUERY_TIMEOUT)
        .await
        .with_context(|| format!("Could not run {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_include_the_epoch_only_when_it_is_set() {
        assert_eq!(version("0", "3.5.3", "1.fc45"), "3.5.3-1.fc45");
        assert_eq!(version("2", "1.0", "1.fc45"), "2:1.0-1.fc45");
    }

    #[test]
    fn installed_rows_keep_the_first_architecture_and_skip_missing_packages() {
        let rows = parse_installed(
            "htop\t0\t3.5.3\t1.fc45\tx86_64\t533252\tInteractive process viewer\n\
             package nosuch is not installed\n\
             glibc\t0\t2.44\t2.fc45\ti686\t100\tThe GNU libc libraries\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "htop");
        assert_eq!(rows[0].version, "3.5.3-1.fc45");
        assert_eq!(rows[0].display_version, "3.5.3");
        assert_eq!(rows[0].size_bytes, 533_252);
        assert_eq!(rows[0].summary, "Interactive process viewer");
    }

    #[test]
    fn upgrades_map_names_to_the_new_version() {
        let upgrades = parse_upgrades("curl\t8.21.0-9.fc45\nbad line\ncurl\t9.0-1.fc45\n");
        assert_eq!(upgrades.len(), 1);
        assert_eq!(upgrades["curl"], "8.21.0-9.fc45");
    }

    #[test]
    fn a_missing_package_cache_is_explained_plainly() {
        assert_eq!(
            update_error("Updating and loading repositories:\nCache-only enabled but no cache for repository \"fedora\"\n"),
            "package information isn't downloaded yet"
        );
    }

    #[test]
    fn owner_lists_ignore_messages_about_unowned_files() {
        assert_eq!(
            names("bash\nfile /usr/bin/x is not owned by any package\nbash\ncoreutils\n"),
            vec!["bash".to_string(), "coreutils".to_string()]
        );
    }
}
