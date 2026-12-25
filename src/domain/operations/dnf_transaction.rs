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

impl DnfTransaction {
    pub fn update_args(&self, package_id: &str) -> Vec<String> {
        vec![
            "upgrade".into(),
            "-y".into(),
            USE_CHECKED_METADATA.into(),
            format!("--setopt=*.includepkgs={}", self.inbound.join(",")),
            "--".into(),
            format!(
                "{package_id}-{}",
                self.target_version.as_deref().unwrap_or_default()
            ),
        ]
    }

    pub(super) fn matches_plan(&self, plan: &super::OperationPlan) -> bool {
        plan.transaction_fingerprint.as_ref() == Some(&self.fingerprint)
            && (plan.operation == Operation::Uninstall
                || self.target_version.as_ref() == Some(&plan.target_version))
    }
}

pub async fn recheck(plan: &super::OperationPlan, operation: Operation) -> Result<DnfTransaction> {
    if plan.operation != operation
        || operation == Operation::Install
        || plan.protected
        || plan.transaction_fingerprint.is_none()
    {
        bail!("Missing or invalid DNF plan. Preview it again.");
    }
    let transaction = simulate(plan.operation, plan.target.id()).await?;
    if !transaction.matches_plan(plan) {
        bail!("The DNF transaction changed. Preview it again.");
    }
    Ok(transaction)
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
    pub target_version: Option<String>,
    inbound: Vec<String>,
}

pub async fn simulate(operation: Operation, package_id: &str) -> Result<DnfTransaction> {
    if !crate::domain::rpm::is_available() || !safety::is_valid_dnf_name(package_id) {
        bail!("This package name is not valid.");
    }
    let output = capture_output_env(
        &format!("/usr/bin/{DNF}"),
        &simulation_args(operation, package_id),
        &[("LC_ALL", "C")],
        SIMULATION_TIMEOUT,
    )
    .await?;
    if output.exit_code != Some(1)
        || (!output
            .stderr
            .trim_end()
            .ends_with("Operation aborted by the user.")
            && resolve_problem(&output.stderr).is_none())
    {
        bail!("The DNF check stopped before it finished.");
    }
    parse(&output.stdout, &output.stderr, operation, package_id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Upgrade,
    Remove,
}

fn section(header: &str) -> Option<Action> {
    match header {
        "Removing:" | "Removing dependent packages:" => Some(Action::Remove),
        "Upgrading:" | "Upgrading dependencies:" => Some(Action::Upgrade),
        "Installing:" | "Installing dependencies:" | "Installing weak dependencies:" => {
            Some(Action::Install)
        }
        _ => None,
    }
}

pub fn parse(
    stdout: &str,
    stderr: &str,
    operation: Operation,
    package_id: &str,
) -> Result<DnfTransaction> {
    if let Some(problem) = resolve_problem(stderr) {
        bail!("DNF can't make this change: {problem}");
    }
    if stderr.lines().any(|line| line.trim() == "Nothing to do.") {
        bail!("DNF found no changes for {package_id}.");
    }
    let invalid = || anyhow::anyhow!("DNF's transaction could not be verified.");
    let (table, summary) = stdout
        .split_once("Transaction Summary:")
        .ok_or_else(invalid)?;
    let mut lines = table.lines();
    if !lines.next().is_some_and(|line| {
        line.split_whitespace()
            .eq(["Package", "Arch", "Version", "Repository", "Size"])
    }) {
        bail!(invalid());
    }
    let mut inbound = Vec::new();
    let mut installs = Vec::new();
    let mut upgrades = Vec::new();
    let mut removals = Vec::new();
    let mut target_version = None;
    let mut rows = Vec::new();
    let mut current = None;
    let mut pending = None;
    let mut seen = std::collections::HashSet::new();
    for line in lines.filter(|line| !line.trim().is_empty()) {
        if !line.starts_with(' ') {
            current = Some(section(line.trim()).ok_or_else(invalid)?);
            continue;
        }
        let action = current.ok_or_else(invalid)?;
        let columns: Vec<_> = line.split_whitespace().collect();
        let (replacing, fields) = match columns.as_slice() {
            ["replacing", rest @ ..] => (true, rest),
            fields => (false, fields),
        };
        let &[name, arch, evr, repo, size, unit] = fields else {
            bail!(invalid());
        };
        if !safety::is_valid_dnf_name(name)
            || !crate::domain::rpm::valid_evr(evr)
            || !arch.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || repo.contains('…')
            || !size.parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.)
            || !matches!(unit, "B" | "KiB" | "MiB" | "GiB" | "TiB")
        {
            bail!(invalid());
        }
        let protection = if operation == Operation::Update && name != package_id {
            safety::check_dnf_update_dependency(name)
        } else {
            safety::check_package(PackageSource::Dnf, name)
        };
        if protection.protected {
            bail!(protection
                .reason
                .unwrap_or_else(|| format!("'{name}' is protected.")));
        }
        if replacing {
            // Other obsoletes would remove an app without showing it in the update dialog.
            if pending.take() != Some((name, arch)) || action != Action::Upgrade {
                bail!("DNF would replace another package. Use DNF directly.");
            }
        } else {
            if pending.is_some() || !seen.insert(name) {
                bail!(invalid());
            }
            if operation == Operation::Update {
                inbound.push(format!("{name}-{evr}.{arch}"));
            }
            match (operation, action) {
                (Operation::Uninstall, Action::Remove) => removals.push(name.to_owned()),
                (Operation::Update, Action::Upgrade) => {
                    pending = Some((name, arch));
                    upgrades.push(name.to_owned());
                    if name == package_id {
                        target_version = Some(evr.strip_prefix("0:").unwrap_or(evr).to_owned());
                    }
                }
                (Operation::Update, Action::Install) => installs.push(name.to_owned()),
                _ => bail!("DNF planned unexpected package changes. Use DNF directly."),
            }
        }
        rows.push(format!(
            "{} {name} {arch} {evr} {repo}",
            if replacing { "replace" } else { label(action) }
        ));
    }
    let mut counts = std::collections::HashMap::new();
    for line in summary.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [verb, count, "package" | "packages"] = fields.as_slice() else {
            bail!(invalid());
        };
        let count = count.parse::<usize>()?;
        if count == 0 || counts.insert(*verb, count).is_some() {
            bail!(invalid());
        }
    }
    for (verb, expected) in [
        ("Removing:", removals.len()),
        ("Upgrading:", upgrades.len()),
        ("Replacing:", upgrades.len()),
        ("Installing:", installs.len()),
    ] {
        if counts.remove(verb).unwrap_or(0) != expected {
            bail!(invalid());
        }
    }
    if pending.is_some()
        || !counts.is_empty()
        || !seen.contains(package_id)
        || (operation == Operation::Update && target_version.is_none())
    {
        bail!(invalid());
    }
    rows.sort();
    let fingerprint = format!("{:x}", Sha256::digest(rows.join("\n").as_bytes()));
    Ok(DnfTransaction {
        inbound,
        installs,
        upgrades,
        removals,
        fingerprint,
        target_version,
    })
}

fn label(action: Action) -> &'static str {
    match action {
        Action::Install => "install",
        Action::Upgrade => "upgrade",
        Action::Remove => "remove",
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

    // DNF 5.4.6, Fedora 45, LC_ALL=C, --assumeno (stdout).
    const REMOVE_HTOP: &str = include_str!("fixtures/fedora45-htop.txt");
    const REMOVE_CMAKE: &str = include_str!("fixtures/fedora45-cmake.txt");
    const UPGRADE_CURL: &str = include_str!("fixtures/fedora45-curl.txt");
    const UPGRADE_VIM: &str = include_str!("fixtures/fedora45-vim.txt");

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
            parse(UPGRADE_VIM, "", Operation::Update, "vim-minimal").unwrap().update_args("vim-minimal").join(" "),
            "upgrade -y --setopt=metadata_expire=never --setopt=*.includepkgs=vim-data-2:9.2.1514-1.fc45.noarch,vim-minimal-2:9.2.1514-1.fc45.x86_64 -- vim-minimal-2:9.2.1514-1.fc45"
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
        let plan = parse(REMOVE_CMAKE, "", Operation::Uninstall, "cmake").unwrap();
        assert_eq!(plan.removals, vec!["cmake", "cmake-data"]);
    }

    #[test]
    fn checks_every_upgrade_and_replacement() {
        let plan = parse(UPGRADE_VIM, "", Operation::Update, "vim-minimal").unwrap();
        assert_eq!(plan.target_version.as_deref(), Some("2:9.2.1514-1.fc45"));
        assert!(plan.removals.is_empty());
        for bad in [
            UPGRADE_VIM.replace("replacing vim-data", "replacing other"),
            UPGRADE_VIM.replace("2 packages", "1 package"),
            UPGRADE_VIM.replace("Upgrading:", "Downgrading:"),
            UPGRADE_VIM.replace("2:9.2.1514-1.fc45", "garbage"),
            UPGRADE_VIM.replace("vim-data", "systemd"),
        ] {
            assert!(parse(&bad, "", Operation::Update, "vim-minimal").is_err());
        }
        let curl = parse(UPGRADE_CURL, "", Operation::Update, "curl").unwrap();
        assert_eq!(curl.upgrades, ["curl", "libcurl", "libnghttp3", "libzstd"]);
        assert!(parse(UPGRADE_CURL, "", Operation::Update, "libcurl").is_err());
        assert!(parse(
            &UPGRADE_CURL.replace("libzstd", "glibc"),
            "",
            Operation::Update,
            "curl"
        )
        .is_err());
        let changed = UPGRADE_VIM.replace("updates", "other");
        assert_ne!(
            plan.fingerprint,
            parse(&changed, "", Operation::Update, "vim-minimal")
                .unwrap()
                .fingerprint
        );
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
