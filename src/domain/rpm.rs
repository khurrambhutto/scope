use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::domain::safety::is_valid_dnf_name;
use crate::domain::system::{capture_output_env, ProcessOutput};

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

pub fn fedora() -> bool {
    std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .is_ok_and(|release| {
            release
                .lines()
                .any(|line| matches!(line, "ID=fedora" | "ID=\"fedora\"" | "ID='fedora'"))
        })
}

pub fn is_available() -> bool {
    fedora()
        && Path::new("/usr/bin/rpm").is_file()
        && Path::new("/usr/bin/dnf5").is_file()
        && !Path::new("/run/ostree-booted").exists()
}

pub fn version(epoch: &str, version: &str, release: &str) -> String {
    match epoch {
        "" | "0" => format!("{version}-{release}"),
        epoch => format!("{epoch}:{version}-{release}"),
    }
}

pub fn valid_evr(evr: &str) -> bool {
    let value = match evr.split_once(':') {
        Some((epoch, value)) if epoch.parse::<u32>().is_ok() => value,
        Some(_) => return false,
        None => evr,
    };
    value.split_once('-').is_some_and(|(v, r)| {
        [v, r].iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._+~^".contains(&c))
        })
    })
}

pub async fn installed(names: &[String]) -> Result<Vec<Installed>> {
    let mut rows = Vec::new();
    for batch in names.chunks(BATCH) {
        let mut args = vec!["-q", "--qf", ROW_FORMAT, "--"];
        args.extend(batch.iter().map(String::as_str));
        let output = run("rpm", &args).await?;
        if !output.success || !output.stderr.trim().is_empty() {
            bail!(
                "Could not read installed packages: {}",
                output.stderr.trim()
            );
        }
        let mut remaining: HashSet<_> = batch.iter().map(String::as_str).collect();
        let mut ambiguous = HashSet::new();
        let parsed = parse_installed(&output.stdout)?;
        for row in &parsed {
            if !remaining.remove(row.name.as_str()) {
                if !batch.contains(&row.name) {
                    bail!("Unexpected RPM identity");
                }
                ambiguous.insert(row.name.clone());
            }
        }
        if !remaining.is_empty() {
            bail!("Incomplete RPM inventory");
        }
        // A name alone cannot safely distinguish multilib or installonly versions.
        rows.extend(
            parsed
                .into_iter()
                .filter(|row| !ambiguous.contains(&row.name)),
        );
    }
    Ok(rows)
}

fn parse_installed(output: &str) -> Result<Vec<Installed>> {
    output
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.splitn(7, '\t').collect();
            let [name, epoch, ver, release, arch, size, summary] = fields.as_slice() else {
                bail!("Malformed RPM package row");
            };
            let version = version(epoch, ver, release);
            if !is_valid_dnf_name(name)
                || arch.is_empty()
                || epoch.parse::<u32>().is_err()
                || !valid_evr(&version)
            {
                bail!("Invalid RPM package identity");
            }
            Ok(Installed {
                name: (*name).into(),
                version,
                display_version: (*ver).into(),
                size_bytes: size.parse()?,
                summary: (*summary).into(),
            })
        })
        .collect()
}

pub async fn installed_version(name: &str) -> Result<String> {
    if !is_valid_dnf_name(name) || !is_available() {
        bail!("Invalid or unavailable Fedora package");
    }
    let output = run("rpm", &["-q", "--qf", ROW_FORMAT, "--", name]).await?;
    if !output.success || !output.stderr.trim().is_empty() {
        bail!("Could not verify installed RPM {name}");
    }
    exact_version(name, &output.stdout)
}

fn exact_version(name: &str, output: &str) -> Result<String> {
    let rows = parse_installed(output)?;
    match rows.as_slice() {
        [row] if row.name == name => Ok(row.version.clone()),
        _ => bail!("Missing or ambiguous RPM installation for {name}"),
    }
}

pub async fn user_installed() -> Result<Vec<String>> {
    let output = run(
        DNF,
        &[
            "-C",
            "-q",
            "repoquery",
            "--userinstalled",
            "--qf",
            "%{name}\n",
        ],
    )
    .await?;
    if !output.success || !output.stderr.trim().is_empty() {
        bail!(
            "Could not read installed packages: {}",
            first_line(&output.stderr)
        );
    }
    names(&output.stdout)
}

pub async fn upgrades() -> Result<HashMap<String, String>> {
    let args = [
        "--setopt=*.skip_if_unavailable=False",
        "-q",
        "repoquery",
        "--upgrades",
        "--latest-limit=1",
        "--qf",
        "%{name}\t%{evr}\n",
    ];
    // A cold user's repository metadata may take much longer than an RPM query.
    // Inventory is already visible while this independent check runs.
    let output = capture_output_env(
        "/usr/bin/dnf5",
        &args,
        &[("LC_ALL", "C")],
        Duration::from_secs(120),
    )
    .await?;
    if !output.success || !output.stderr.trim().is_empty() {
        bail!("{}", update_error(&output.stderr));
    }
    parse_upgrades(&output.stdout)
}

fn parse_upgrades(output: &str) -> Result<HashMap<String, String>> {
    let mut upgrades = HashMap::new();
    for line in output.lines() {
        let Some((name, version)) = line.trim().split_once('\t') else {
            bail!("Malformed DNF update row");
        };
        if !is_valid_dnf_name(name) || !valid_evr(version) {
            bail!("Invalid DNF update identity");
        }
        if let Some(old) = upgrades.insert(name.to_owned(), version.to_owned()) {
            if old != version {
                bail!("Ambiguous DNF update for {name}");
            }
        }
    }
    Ok(upgrades)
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
        if !output.stderr.trim().is_empty()
            || (!output.success
                && (output.exit_code.is_none()
                    || !output.stdout.contains("is not owned by any package")))
        {
            bail!("Could not read file owners");
        }
        owners.extend(names(&output.stdout)?);
    }
    Ok(owners)
}

pub async fn owner_of(path: &Path) -> Result<Vec<String>> {
    let path = path.to_string_lossy();
    let output = run("rpm", &["-qf", "--qf", "%{NAME}\n", "--", &path]).await?;
    if output.success && output.stderr.trim().is_empty() && !output.stdout.trim().is_empty() {
        names(&output.stdout)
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
    Ok((
        without_placeholder(files.stdout),
        without_placeholder(configs.stdout),
    ))
}

fn without_placeholder(output: String) -> String {
    if output.trim() == "(contains no files)" {
        String::new()
    } else {
        output
    }
}

fn names(output: &str) -> Result<Vec<String>> {
    let mut names: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|line| {
            !(line.starts_with("file /") && line.ends_with(" is not owned by any package"))
        })
        .map(|name| {
            if is_valid_dnf_name(name) {
                Ok(name.to_string())
            } else {
                bail!("Malformed RPM owner")
            }
        })
        .collect::<Result<_>>()?;
    names.sort();
    names.dedup();
    Ok(names)
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown error")
        .to_string()
}

async fn run(program: &str, args: &[&str]) -> Result<ProcessOutput> {
    capture_output_env(
        &format!("/usr/bin/{program}"),
        args,
        &[("LC_ALL", "C")],
        QUERY_TIMEOUT,
    )
    .await
    .with_context(|| format!("Could not run {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_requires_a_single_exact_name_and_valid_version() {
        let line = "vim-minimal\t2\t9.2.1202\t1.fc45\tx86_64\t1888626\tA minimal version of the VIM editor\n";
        assert_eq!(
            exact_version("vim-minimal", line).unwrap(),
            "2:9.2.1202-1.fc45"
        );
        assert!(exact_version("vim", line).is_err());
        for bad in [line.repeat(2), format!("{line}broken"), String::new()] {
            assert!(exact_version("vim-minimal", &bad).is_err());
        }
    }

    #[test]
    fn versions_include_the_epoch_only_when_it_is_set() {
        assert_eq!(version("0", "3.5.3", "1.fc45"), "3.5.3-1.fc45");
        assert_eq!(version("2", "1.0", "1.fc45"), "2:1.0-1.fc45");
    }

    #[test]
    fn installed_rows_keep_full_versions() {
        let rows = parse_installed(
            "htop\t0\t3.5.3\t1.fc45\tx86_64\t533252\tInteractive process viewer\n\
             glibc\t0\t2.44\t2.fc45\ti686\t100\tThe GNU libc libraries\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "htop");
        assert_eq!(rows[0].version, "3.5.3-1.fc45");
        assert_eq!(rows[0].display_version, "3.5.3");
        assert_eq!(rows[0].size_bytes, 533_252);
        assert_eq!(rows[0].summary, "Interactive process viewer");
    }

    #[test]
    fn upgrades_map_names_to_the_new_version() {
        assert!(parse_upgrades("curl\t8.21.0-9.fc45\nbad line\n").is_err());
        let upgrades = parse_upgrades("curl\t8.21.0-9.fc45\n").unwrap();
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
            names("bash\nfile /usr/bin/x is not owned by any package\nbash\ncoreutils\n").unwrap(),
            vec!["bash".to_string(), "coreutils".to_string()]
        );
    }
}
