use std::time::Duration;

use anyhow::{bail, Result};
use sha2::{Digest, Sha256};

use crate::domain::operations::Operation;
use crate::domain::package::PackageSource;
use crate::domain::rpm::DNF;
use crate::domain::safety;
use crate::domain::system::capture_output_env;

const SIMULATION_TIMEOUT: Duration = Duration::from_secs(60);
const KEEP_DEPENDENCIES: &str = "--setopt=clean_requirements_on_remove=False";
const USE_CHECKED_METADATA: &str = "--setopt=metadata_expire=never";

pub fn uninstall_args(package_id: &str) -> [&str; 6] {
    ["-C", "remove", "-y", KEEP_DEPENDENCIES, "--", package_id]
}

pub fn update_args(package_id: &str) -> [&str; 5] {
    ["upgrade", "-y", USE_CHECKED_METADATA, "--", package_id]
}

fn simulation_args(operation: Operation, package_id: &str) -> Vec<&str> {
    match operation {
        Operation::Uninstall => vec![
            "-C",
            "--assumeno",
            "remove",
            KEEP_DEPENDENCIES,
            "--",
            package_id,
        ],
        Operation::Update | Operation::Install => {
            vec!["-C", "--assumeno", "upgrade", "--", package_id]
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnfTransaction {
    pub installs: Vec<String>,
    pub upgrades: Vec<String>,
    pub removals: Vec<String>,
    pub fingerprint: String,
}

pub async fn simulate(operation: Operation, package_id: &str) -> Result<DnfTransaction> {
    if !safety::is_valid_dnf_name(package_id) {
        bail!("This package name is not valid.");
    }
    let output = capture_output_env(
        DNF,
        &simulation_args(operation, package_id),
        &[("LC_ALL", "C")],
        SIMULATION_TIMEOUT,
    )
    .await?;
    if output.exit_code.is_none() {
        bail!("The DNF check stopped before it finished.");
    }
    parse(
        &output.stdout,
        &output.stderr,
        operation,
        package_id,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Upgrade,
    Remove,
    Other,
}

fn section(header: &str) -> Option<Action> {
    let header = header.strip_suffix(':')?;
    Some(if header.starts_with("Removing") {
        Action::Remove
    } else if header.starts_with("Upgrading") {
        Action::Upgrade
    } else if header.starts_with("Installing")
        || header.starts_with("Reinstalling")
        || header.starts_with("Downgrading")
    {
        Action::Install
    } else if header.starts_with("Changing reason") {
        Action::Other
    } else {
        return None;
    })
}

pub fn parse(
    stdout: &str,
    stderr: &str,
    operation: Operation,
    package_id: &str,
) -> Result<DnfTransaction> {
    let messages = format!("{stdout}\n{stderr}");
    if let Some(problem) = resolve_problem(&messages) {
        bail!("DNF can't make this change: {problem}");
    }
    let mut installs = Vec::new();
    let mut upgrades = Vec::new();
    let mut removals = Vec::new();
    let mut rows = Vec::new();
    let mut in_table = false;
    let mut current = None;
    let mut summary = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !in_table {
            in_table = trimmed.starts_with("Package ") && trimmed.contains(" Version ");
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "Transaction Summary:" {
            summary = true;
            break;
        }
        if !line.starts_with(' ') {
            current = Some(section(trimmed).ok_or_else(|| {
                anyhow::anyhow!("DNF planned a change Scope doesn't recognize: {trimmed}")
            })?);
            continue;
        }
        let Some(action) = current else {
            bail!("DNF's plan could not be read.");
        };
        let columns: Vec<_> = trimmed.split_whitespace().collect();
        if columns.first() == Some(&"replacing") {
            let Some(name) = columns.get(1) else {
                bail!("DNF's plan could not be read.");
            };
            rows.push(format!("replacing {}", columns[1..].join(" ")));
            removals.push(name.to_string());
            continue;
        }
        if columns.len() < 5 || !safety::is_valid_dnf_name(columns[0]) {
            bail!("DNF's plan could not be read.");
        }
        let name = columns[0].to_string();
        rows.push(format!("{} {}", label(action), columns[..3].join(" ")));
        match action {
            Action::Install => installs.push(name),
            Action::Upgrade => upgrades.push(name),
            Action::Remove => removals.push(name),
            Action::Other => {}
        }
    }
    if !summary {
        if messages.lines().any(|line| line.trim() == "Nothing to do.") {
            bail!(match operation {
                Operation::Uninstall => format!("{package_id} is not installed."),
                Operation::Update | Operation::Install => {
                    format!("No update is available for {package_id} right now.")
                }
            });
        }
        bail!("DNF's plan could not be read.");
    }
    for list in [&mut installs, &mut upgrades, &mut removals] {
        list.sort();
        list.dedup();
    }
    removals.retain(|name| !upgrades.contains(name) && !installs.contains(name));
    let target_present = match operation {
        Operation::Uninstall => removals.iter().any(|name| name == package_id),
        Operation::Update | Operation::Install => upgrades.iter().any(|name| name == package_id),
    };
    if !target_present {
        bail!("DNF's plan doesn't include {package_id}.");
    }
    for name in removals.iter().map(String::as_str).chain([package_id]) {
        let protection = safety::check_package(PackageSource::Dnf, name);
        if protection.protected {
            bail!(protection
                .reason
                .unwrap_or_else(|| format!("'{name}' is protected.")));
        }
    }
    rows.sort();
    let fingerprint = format!("{:x}", Sha256::digest(rows.join("\n").as_bytes()));
    Ok(DnfTransaction {
        installs,
        upgrades,
        removals,
        fingerprint,
    })
}

fn label(action: Action) -> &'static str {
    match action {
        Action::Install => "install",
        Action::Upgrade => "upgrade",
        Action::Remove => "remove",
        Action::Other => "other",
    }
}

fn resolve_problem(messages: &str) -> Option<String> {
    let mut lines = messages.lines().map(str::trim);
    lines.find(|line| line.starts_with("Failed to resolve the transaction"))?;
    let problems: Vec<_> = lines
        .filter_map(|line| {
            line.strip_prefix("Problem")
                .and_then(|rest| rest.split_once(": "))
                .map(|(_, text)| text.to_string())
        })
        .collect();
    Some(if problems.is_empty() {
        "the change could not be worked out.".into()
    } else {
        problems.join("; ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMOVE_HTOP: &str = "Package Arch   Version        Repository      Size
Removing:
 htop   x86_64 0:3.5.3-1.fc45 fedora     520.8 KiB

Transaction Summary:
 Removing:           1 package

After this operation, 521 KiB will be freed (install 0 B, remove 521 KiB).
Operation aborted by the user.
";

    const REMOVE_GTK4: &str = "Package                           Arch   Version            Repository      Size
Removing:
 gtk4                             x86_64 0:4.24.1-1.fc45    fedora      29.2 MiB
Removing dependent packages:
 gnome-calculator                 x86_64 0:51.1-1.fc45      updates      8.7 MiB

Transaction Summary:
 Removing:           2 packages
";

    const UPGRADE_CURL: &str = "Updating and loading repositories:
Repositories loaded.
Package              Arch   Version         Repository                            Size
Upgrading:
 curl                x86_64 0:8.21.0-9.fc45 updates                          487.9 KiB
   replacing curl    x86_64 0:8.21.0-8.fc45 b704409885364945b3d86ac354cb16b4 487.9 KiB
 libcurl             x86_64 0:8.21.0-9.fc45 updates                            1.1 MiB
   replacing libcurl x86_64 0:8.21.0-8.fc45 b704409885364945b3d86ac354cb16b4   1.1 MiB

Transaction Summary:
 Upgrading:          2 packages
 Replacing:          2 packages
";

    #[test]
    fn uninstall_keeps_dependencies_and_never_prompts() {
        assert_eq!(
            uninstall_args("htop").join(" "),
            "-C remove -y --setopt=clean_requirements_on_remove=False -- htop"
        );
        assert_eq!(
            simulation_args(Operation::Uninstall, "htop").join(" "),
            "-C --assumeno remove --setopt=clean_requirements_on_remove=False -- htop"
        );
    }

    #[test]
    fn update_uses_the_package_information_that_was_checked() {
        assert_eq!(
            update_args("curl").join(" "),
            "upgrade -y --setopt=metadata_expire=never -- curl"
        );
        assert_eq!(
            simulation_args(Operation::Update, "curl").join(" "),
            "-C --assumeno upgrade -- curl"
        );
    }

    #[test]
    fn reads_a_simple_removal() {
        let plan = parse(REMOVE_HTOP, "", Operation::Uninstall, "htop").unwrap();
        assert_eq!(plan.removals, vec!["htop"]);
        assert!(plan.installs.is_empty() && plan.upgrades.is_empty());
    }

    #[test]
    fn lists_other_apps_that_would_be_removed() {
        let plan = parse(REMOVE_GTK4, "", Operation::Uninstall, "gtk4");
        assert!(plan.is_err(), "gtk4 itself is protected");
        let output = REMOVE_GTK4.replace("gtk4  ", "demo  ");
        let plan = parse(&output, "", Operation::Uninstall, "demo").unwrap();
        assert_eq!(plan.removals, vec!["demo", "gnome-calculator"]);
    }

    #[test]
    fn upgrade_replacements_are_not_counted_as_removals() {
        let plan = parse(UPGRADE_CURL, "", Operation::Update, "curl").unwrap();
        assert_eq!(plan.upgrades, vec!["curl", "libcurl"]);
        assert!(plan.removals.is_empty());
    }

    #[test]
    fn an_update_that_removes_a_protected_package_is_blocked() {
        let output = UPGRADE_CURL.replace("   replacing libcurl", "   replacing systemd");
        assert!(parse(&output, "", Operation::Update, "curl").is_err());
    }

    #[test]
    fn a_removal_that_takes_a_protected_package_with_it_is_blocked() {
        let output = REMOVE_HTOP.replace(
            "\nTransaction Summary:",
            "Removing dependent packages:\n sudo   x86_64 0:1.9-1.fc45 fedora     1.0 MiB\n\nTransaction Summary:",
        );
        let error = parse(&output, "", Operation::Uninstall, "htop").unwrap_err();
        assert!(error.to_string().contains("sudo"));
    }

    #[test]
    fn dnf_refusals_are_explained() {
        let error = parse(
            "",
            "Failed to resolve the transaction:\nProblem: The operation would result in removing the following protected packages: dnf5\n",
            Operation::Uninstall,
            "dnf5",
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "DNF can't make this change: The operation would result in removing the following protected packages: dnf5"
        );
    }

    #[test]
    fn nothing_to_do_is_explained_for_each_action() {
        let output = "Updating and loading repositories:\nRepositories loaded.\nNothing to do.\n";
        assert_eq!(
            parse(output, "", Operation::Update, "htop").unwrap_err().to_string(),
            "No update is available for htop right now."
        );
        assert_eq!(
            parse("", "No packages to remove for argument: htop\n\nNothing to do.\n", Operation::Uninstall, "htop")
                .unwrap_err()
                .to_string(),
            "htop is not installed."
        );
    }

    #[test]
    fn unknown_sections_and_missing_targets_fail_closed() {
        let unknown = REMOVE_HTOP.replace("Removing:", "Skipping packages with conflicts:");
        assert!(parse(&unknown, "", Operation::Uninstall, "htop").is_err());
        assert!(parse(REMOVE_HTOP, "", Operation::Uninstall, "vim").is_err());
        assert!(parse(REMOVE_HTOP, "", Operation::Update, "htop").is_err());
        assert!(parse("garbage", "", Operation::Uninstall, "htop").is_err());
    }

    #[test]
    fn fingerprint_changes_when_the_plan_changes() {
        let first = parse(REMOVE_HTOP, "", Operation::Uninstall, "htop").unwrap();
        let again = parse(REMOVE_HTOP, "", Operation::Uninstall, "htop").unwrap();
        let newer = parse(
            &REMOVE_HTOP.replace("0:3.5.3-1", "0:3.5.4-1"),
            "",
            Operation::Uninstall,
            "htop",
        )
        .unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        assert_ne!(first.fingerprint, newer.fingerprint);
    }
}
