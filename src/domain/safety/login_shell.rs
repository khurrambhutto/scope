use std::path::Path;
use std::time::Duration;

use anyhow::{ensure, Context, Result};

use crate::domain::{apt, system};

const TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn check(removals: &[String]) -> Result<()> {
    if removals.is_empty() {
        return Ok(());
    }
    let uid = rustix::process::getuid().as_raw().to_string();
    let record =
        system::capture_stdout_env("getent", &["passwd", &uid], &[("LC_ALL", "C")], TIMEOUT)
            .await
            .context("Could not determine your login shell")?;
    let shell = passwd_shell(&record, &uid)?;
    let canonical = tokio::fs::canonicalize(shell)
        .await
        .context("Could not resolve your login shell")?;
    let mut paths = vec![Path::new(shell)];
    if canonical != Path::new(shell) {
        paths.push(&canonical);
    }
    // Older dpkg databases can still record /bin on merged-/usr hosts.
    let legacy = canonical
        .strip_prefix("/usr/bin")
        .ok()
        .map(|name| Path::new("/bin").join(name));
    if let Some(path) = &legacy {
        if !paths.contains(&path.as_path())
            && tokio::fs::try_exists(path)
                .await
                .context("Could not inspect your login shell alias")?
            && tokio::fs::canonicalize(path)
                .await
                .context("Could not resolve your login shell alias")?
                == canonical
        {
            paths.push(path);
        }
    }
    let mut owners = Vec::new();
    for path in paths {
        let path = path.to_str().context("Invalid login shell path")?;
        ensure!(
            !path.contains(['*', '?', '[', '\\']),
            "Cannot verify login shell ownership for {path}"
        );
        let output =
            system::capture_output_env("dpkg-query", &["-S", path], &[("LC_ALL", "C")], TIMEOUT)
                .await
                .context("Could not look up your login shell package")?;
        owners.extend(parse_owners(path, &output)?);
    }
    if owners.is_empty() {
        return Ok(());
    }
    let native = apt::native_architecture()
        .await
        .context("Could not verify your login shell package architecture")?;
    protect(removals, &owners, &native)
}

fn passwd_shell<'a>(record: &'a str, uid: &str) -> Result<&'a str> {
    let fields: Vec<_> = record.trim_end_matches('\n').split(':').collect();
    ensure!(
        record.lines().count() == 1 && fields.len() == 7 && fields[2] == uid,
        "Could not verify your login shell record"
    );
    let shell = if fields[6].is_empty() {
        "/bin/sh"
    } else {
        fields[6]
    };
    ensure!(Path::new(shell).is_absolute(), "Invalid login shell path");
    Ok(shell)
}

fn parse_owners(path: &str, output: &system::ProcessOutput) -> Result<Vec<String>> {
    if output.exit_code == Some(1)
        && output.stdout.is_empty()
        && output.stderr.trim_end() == format!("dpkg-query: no path found matching pattern {path}")
    {
        return Ok(Vec::new());
    }
    ensure!(
        output.success && output.stderr.is_empty() && !output.stdout.is_empty(),
        "Could not verify the package owning your login shell ({path})"
    );
    let mut owners = Vec::new();
    for line in output.stdout.lines() {
        let names = line
            .strip_suffix(&format!(": {path}"))
            .context("Unexpected login shell ownership record")?;
        for name in names.split(", ") {
            ensure!(
                !name.is_empty() && !name.contains(char::is_whitespace),
                "Invalid login shell package"
            );
            owners.push(name.to_owned());
        }
    }
    Ok(owners)
}

fn protect(removals: &[String], owners: &[String], native: &str) -> Result<()> {
    fn normalized<'a>(id: &'a str, native: &str) -> &'a str {
        apt::native_alias(id, native)
            .or_else(|| id.strip_suffix(":all"))
            .unwrap_or(id)
    }
    for removal in removals {
        ensure!(
            !owners
                .iter()
                .any(|owner| normalized(owner, native) == normalized(removal, native)),
            "Cannot remove {removal}. It provides your login shell."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwd_requires_the_requested_user() {
        let record = "me:x:123:1::/home/me:/bin/fish\n";
        assert_eq!(passwd_shell(record, "123").unwrap(), "/bin/fish");
        assert!(passwd_shell(record, "456").is_err());
        assert!(passwd_shell("bad", "123").is_err());
    }

    #[test]
    fn shell_owner_blocks_direct_and_indirect_native_removals_only() {
        let output = system::ProcessOutput {
            success: true,
            exit_code: Some(0),
            stdout: "fish:amd64: /usr/bin/fish\n".into(),
            stderr: String::new(),
        };
        let owners = parse_owners("/usr/bin/fish", &output).unwrap();
        assert!(protect(&["fish:amd64".into()], &owners, "amd64").is_err());
        assert!(protect(&["app".into(), "fish".into()], &owners, "amd64").is_err());
        protect(&["fish:i386".into()], &owners, "amd64").unwrap();
        protect(&[], &owners, "amd64").unwrap();
    }

    #[test]
    fn only_explicit_no_match_is_unowned() {
        let mut output = system::ProcessOutput {
            success: false,
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "dpkg-query: no path found matching pattern /bin/custom\n".into(),
        };
        assert!(parse_owners("/bin/custom", &output).unwrap().is_empty());
        output.stderr = "database error".into();
        assert!(parse_owners("/bin/custom", &output).is_err());
    }
}
