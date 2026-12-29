//! The Flatpak CLI cannot preview --unused. Use the optional system libflatpak
//! bindings for discovery, then request only the exact reviewed user refs.
use crate::domain::system;
use anyhow::{ensure, Result};
use std::time::Duration;

const QUERY: &str = r#"
import gi, json
gi.require_version('Flatpak', '1.0')
from gi.repository import Flatpak
user = Flatpak.Installation.new_user(None)
refs = user.list_unused_refs(None, None)
print(json.dumps(sorted((r.format_ref(), r.get_commit()) for r in refs)))
"#;

pub(super) type Refs = Vec<(String, String)>;

fn parse(output: &str) -> Result<Refs> {
    let refs: Refs = serde_json::from_str(output)?;
    ensure!(refs.len() <= 256, "Too many unused runtimes");
    for (name, commit) in &refs {
        ensure!(
            name.starts_with("runtime/")
                && name.split('/').count() == 4
                && name.len() < 512
                && name.split('/').all(|s| !s.is_empty()
                    && s != "."
                    && s != ".."
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
                && commit.len() == 64
                && commit.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid Flatpak ref"
        );
    }
    Ok(refs)
}

pub(super) async fn unused() -> Result<Refs> {
    let output = system::capture_stdout(
        "/usr/bin/python3",
        &["-I", "-c", QUERY],
        Duration::from_secs(12),
    )
    .await?;
    parse(&output)
}

pub(super) async fn remove(reviewed: &Refs) -> Result<()> {
    ensure!(
        !reviewed.is_empty() && unused().await? == *reviewed,
        "Unused runtimes changed. Scan again."
    );
    let mut args = vec![
        "uninstall",
        "--user",
        "--runtime",
        "--no-related",
        "--noninteractive",
        "-y",
    ];
    args.extend(reviewed.iter().map(|(name, _)| name.as_str()));
    system::capture_stdout("/usr/bin/flatpak", &args, Duration::from_secs(900)).await?;
    let installed = system::capture_stdout(
        "/usr/bin/flatpak",
        &["list", "--user", "--runtime", "--all", "--columns=ref:full"],
        Duration::from_secs(15),
    )
    .await?;
    ensure!(
        !reviewed.iter().any(|(name, _)| installed
            .lines()
            .any(|line| line.trim().trim_start_matches("runtime/") == &name[8..])),
        "A reviewed runtime is still installed"
    );
    Ok(())
}

#[test]
fn unused_query_rejects_app_refs_and_missing_commits() {
    let commit = "f".repeat(64);
    assert!(parse(&format!(
        r#"[["runtime/org.example.Test/x86_64/stable","{commit}"]]"#
    ))
    .is_ok());
    assert!(parse(&format!(
        r#"[["app/org.example.Test/x86_64/stable","{commit}"]]"#
    ))
    .is_err());
    assert!(parse(r#"[["runtime/org.example.Test/x86_64/stable",""]]"#).is_err());
}
