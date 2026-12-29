//! Storage Scope shows but never cleans: unknown cache folders, Docker data
//! and older Snap revisions.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::folder::measure;
use super::rules::{self, is_real_folder, Base, Bases};
use crate::domain::system;

const MIN_BYTES: u64 = 100 * 1024 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub label: String,
    pub path: Option<PathBuf>,
    pub bytes: u64,
}

/// Direct `~/.cache` folders that no rule names or reaches into.
pub(super) fn unknown_caches(bases: &Bases) -> Vec<PathBuf> {
    let Some(cache) = bases.root(Base::Cache) else {
        return Vec::new();
    };
    let known: Vec<&str> = rules::all()
        .iter()
        .flat_map(|rule| &rule.places)
        .filter(|place| place.base == Base::Cache)
        .filter_map(|place| place.path.split('/').next())
        .collect();
    let mut found: Vec<PathBuf> = std::fs::read_dir(cache)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !known.iter().any(|known| match known.split_once('*') {
                Some((prefix, suffix)) => name.starts_with(prefix) && name.ends_with(suffix),
                None => name == *known,
            })
        })
        .map(|entry| entry.path())
        .filter(|path| is_real_folder(path))
        .collect();
    found.sort();
    found
}

pub(super) fn measure_unknown(path: PathBuf, cancel: &AtomicBool) -> Option<Report> {
    let bytes = measure([path.as_path()], cancel);
    (bytes >= MIN_BYTES).then(|| Report {
        label: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: Some(path),
        bytes,
    })
}

/// Asks Docker and Snap about their own storage. Read-only.
pub async fn tools() -> Vec<Report> {
    let (docker, snap) = tokio::join!(docker(), snap());
    [docker, snap].into_iter().flatten().collect()
}

async fn docker() -> Option<Report> {
    if !["/var/run/docker.sock", "/run/docker.sock"]
        .iter()
        .any(|socket| std::path::Path::new(socket).exists())
    {
        return None;
    }
    let program = system::resolve("docker")?;
    let output = system::capture_stdout(
        program.to_str()?,
        &["system", "df", "--format", "{{.Reclaimable}}"],
        QUERY_TIMEOUT,
    )
    .await
    .ok()?;
    let bytes = output.lines().filter_map(docker_bytes).sum();
    (bytes >= MIN_BYTES).then(|| Report {
        label: "Docker".into(),
        path: None,
        bytes,
    })
}

/// Parses Docker's decimal sizes, such as `18.44GB (60%)`.
fn docker_bytes(line: &str) -> Option<u64> {
    let size = line.split_whitespace().next()?;
    let digits = size.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let scale = match &size[digits..] {
        "B" => 1.,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((size[..digits].parse::<f64>().ok()? * scale) as u64)
}

async fn snap() -> Option<Report> {
    let program = system::resolve("snap")?;
    let output = system::capture_stdout(program.to_str()?, &["list", "--all"], QUERY_TIMEOUT)
        .await
        .ok()?;
    let bytes = disabled_revisions(&output)
        .filter_map(|file| {
            std::path::Path::new("/var/lib/snapd/snaps")
                .join(file)
                .symlink_metadata()
                .ok()
        })
        .map(|found| found.len())
        .sum();
    (bytes >= MIN_BYTES).then(|| Report {
        label: "Older Snap versions".into(),
        path: None,
        bytes,
    })
}

fn disabled_revisions(output: &str) -> impl Iterator<Item = String> + '_ {
    output.lines().skip(1).filter_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let notes = columns.last()?;
        let (name, revision) = (columns.first()?, columns.get(2)?);
        (notes.split(',').any(|note| note == "disabled") && !name.contains('/'))
            .then(|| format!("{name}_{revision}.snap"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sizes_are_decimal() {
        assert_eq!(docker_bytes("18.44GB (60%)"), Some(18_440_000_000));
        assert_eq!(docker_bytes("357.3MB"), Some(357_300_000));
        assert_eq!(docker_bytes("0B"), Some(0));
        assert_eq!(docker_bytes("nonsense"), None);
    }

    #[test]
    fn only_disabled_snap_revisions_are_listed() {
        let output = "Name  Version  Rev  Tracking  Publisher  Notes\n\
            firefox  1.0  10  latest  mozilla  disabled\n\
            firefox  1.1  11  latest  mozilla  -\n\
            code  2  7  latest  vscode  disabled,classic\n";
        assert_eq!(
            disabled_revisions(output).collect::<Vec<_>>(),
            ["firefox_10.snap", "code_7.snap"]
        );
    }
}
