use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::domain::operations::Operation;
use crate::domain::package::PackageSource;
use crate::domain::safety;
use crate::domain::system::capture_output_env;

const SIMULATION_TIMEOUT: Duration = Duration::from_secs(30);

pub fn uninstall_args(package_id: &str) -> [&str; 6] {
    [
        "-o",
        "APT::Get::AutomaticRemove=false",
        "purge",
        "-y",
        "--",
        package_id,
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AptTransaction {
    pub installs: Vec<String>,
    pub upgrades: Vec<String>,
    pub removals: Vec<String>,
    pub fingerprint: String,
}

pub async fn simulate(operation: Operation, package_id: &str) -> anyhow::Result<AptTransaction> {
    let mut args = vec!["-s"];
    match operation {
        Operation::Uninstall => args.extend(uninstall_args(package_id)),
        Operation::Update | Operation::Install => {
            args.extend(["install", "-y", "--", package_id]);
        }
    }
    let output =
        capture_output_env("apt-get", &args, &[("LC_ALL", "C")], SIMULATION_TIMEOUT).await?;
    if !output.success {
        anyhow::bail!("APT simulation failed: {}", output.stderr.trim())
    }
    let native = if package_id.contains(':') {
        Some(crate::domain::apt::native_architecture().await?)
    } else {
        None
    };
    let alias = native
        .as_deref()
        .and_then(|arch| crate::domain::apt::native_alias(package_id, arch));
    parse_actions(&output.stdout, operation, package_id, alias)
}

pub fn parse(
    stdout: &str,
    operation: Operation,
    package_id: &str,
) -> anyhow::Result<AptTransaction> {
    parse_actions(stdout, operation, package_id, None)
}

fn parse_actions(
    stdout: &str,
    operation: Operation,
    package_id: &str,
    native_alias: Option<&str>,
) -> anyhow::Result<AptTransaction> {
    let mut installs = Vec::new();
    let mut upgrades = Vec::new();
    let mut removals = Vec::new();
    let mut actions = Vec::new();
    let mut target_purged = false;
    for line in stdout.lines().map(str::trim) {
        let mut fields = line.split_whitespace();
        let (Some(action), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !matches!(action, "Inst" | "Remv" | "Purg" | "Conf") {
            continue;
        }
        actions.push(line.split_whitespace().collect::<Vec<_>>().join(" "));
        let name = if Some(name) == native_alias {
            package_id
        } else {
            name
        };
        match action {
            "Remv" | "Purg" => {
                target_purged |= action == "Purg" && name == package_id;
                removals.push(name.to_owned());
            }
            "Inst" if fields.next().is_some_and(|value| value.starts_with('[')) => {
                upgrades.push(name.to_owned());
            }
            "Inst" => installs.push(name.to_owned()),
            _ => {}
        }
    }
    installs.sort();
    installs.dedup();
    upgrades.sort();
    upgrades.dedup();
    removals.sort();
    removals.dedup();
    let target_present = match operation {
        Operation::Uninstall => target_purged,
        Operation::Install | Operation::Update => installs
            .iter()
            .chain(&upgrades)
            .any(|name| name == package_id),
    };
    if !target_present {
        anyhow::bail!("APT simulation did not include the requested package action")
    }
    for removal in &removals {
        let protection = safety::check_package(PackageSource::Apt, removal);
        if protection.protected {
            anyhow::bail!(
                "APT would remove protected package '{removal}': {}",
                protection.reason.unwrap_or_else(|| "protected".into())
            )
        }
    }
    actions.sort();
    let canonical = format!(
        "install:{}\nupgrade:{}\nremove:{}\nactions:{}\n",
        installs.join(","),
        upgrades.join(","),
        removals.join(","),
        actions.join("\n")
    );
    let fingerprint = format!("{:x}", Sha256::digest(canonical.as_bytes()));
    Ok(AptTransaction {
        installs,
        upgrades,
        removals,
        fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purge_command_disables_autoremove_and_separates_the_package_argument() {
        assert_eq!(
            uninstall_args("gimp:amd64"),
            [
                "-o",
                "APT::Get::AutomaticRemove=false",
                "purge",
                "-y",
                "--",
                "gimp:amd64"
            ]
        );
    }

    #[test]
    fn purge_records_include_config_only_and_dependent_packages() {
        let transaction = parse(
            "Purg gimp [3.0]\nPurg gimp-data\nRemv gimp-plugin [1.0]\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap();
        assert_eq!(transaction.removals, ["gimp", "gimp-data", "gimp-plugin"]);
    }

    #[test]
    fn uninstall_rejects_a_remove_only_simulation() {
        assert!(parse("Remv gimp [3.0]\n", Operation::Uninstall, "gimp").is_err());
    }

    #[test]
    fn purge_rejects_protected_indirect_configuration_cleanup() {
        let error = parse(
            "Purg gimp [3.0]\nPurg systemd\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap_err();
        assert!(error.to_string().contains("protected package 'systemd'"));
    }

    #[test]
    fn update_rejects_indirect_protected_purges() {
        assert!(parse(
            "Inst gimp [2.10] (3.0 Ubuntu [amd64])\nPurg systemd [255]\n",
            Operation::Update,
            "gimp",
        )
        .is_err());
    }

    #[test]
    fn fingerprint_changes_when_only_the_removal_effect_changes() {
        let remove = parse(
            "Purg gimp [3.0]\nRemv gimp-data [3.0]\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap();
        let purge = parse(
            "Purg gimp [3.0]\nPurg gimp-data [3.0]\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap();
        assert_ne!(remove.fingerprint, purge.fingerprint);
    }

    #[test]
    fn fingerprint_changes_when_the_purged_version_changes() {
        let first = parse("Purg gimp [2.10]\n", Operation::Uninstall, "gimp").unwrap();
        let second = parse("Purg gimp [3.0]\n", Operation::Uninstall, "gimp").unwrap();
        assert_ne!(first.fingerprint, second.fingerprint);
    }

    #[test]
    fn fingerprint_includes_action_versions_with_any_field_spacing() {
        let purge = |line| {
            parse(line, Operation::Uninstall, "demo")
                .unwrap()
                .fingerprint
        };
        assert_eq!(purge("Purg demo [1]"), purge("Purg\tdemo  [1]"));
        assert_ne!(purge("Purg\tdemo [1]"), purge("Purg\tdemo [2]"));
    }

    #[test]
    fn distinguishes_new_dependencies_from_upgrades_with_architecture_brackets() {
        let transaction = parse(
            "Inst demo (2.0 local-deb [amd64])\nInst libexample1 (1.0 Ubuntu [amd64])\nInst helper [1.0] (2.0 Ubuntu [amd64])\n",
            Operation::Install, "demo",
        ).unwrap();
        assert_eq!(transaction.installs, vec!["demo", "libexample1"]);
        assert_eq!(transaction.upgrades, vec!["helper"]);
    }

    #[test]
    fn fingerprint_changes_when_only_dependency_version_changes() {
        let first = parse(
            "Inst demo (1.0 local-deb [all])\nInst helper (1.0 Ubuntu [amd64])\n",
            Operation::Install,
            "demo",
        )
        .unwrap();
        let second = parse(
            "Inst demo (1.0 local-deb [all])\nInst helper (2.0 Ubuntu [amd64])\n",
            Operation::Install,
            "demo",
        )
        .unwrap();
        assert_ne!(first.fingerprint, second.fingerprint);
    }

    #[test]
    fn desktop_app_removal_cannot_remove_the_ubuntu_session() {
        for protected in ["ubuntu-session", "ubuntu-desktop-minimal"] {
            let output = format!("Purg nautilus [1.0]\nRemv {protected} [1.0]\n");
            let error = parse(&output, Operation::Uninstall, "nautilus").unwrap_err();
            assert!(error.to_string().contains(protected));
        }
    }

    #[test]
    fn install_rejects_indirect_protected_removals() {
        assert!(parse(
            "Inst demo (1.0 local-deb [all])\nRemv systemd [255]\n",
            Operation::Install,
            "demo"
        )
        .is_err());
    }

    #[test]
    fn parses_and_fingerprints_an_update_transaction() {
        let transaction = parse(
            "Inst gimp [2.10] (3.0 Ubuntu:stable [amd64])\nConf gimp (3.0 Ubuntu:stable [amd64])\n",
            Operation::Update,
            "gimp",
        )
        .unwrap();
        assert_eq!(transaction.upgrades, vec!["gimp"]);
    }

    #[test]
    fn rejects_an_indirect_protected_removal() {
        let error = parse(
            "Purg gimp [2.10]\nRemv systemd [255]\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap_err();
        assert!(error.to_string().contains("protected package 'systemd'"));
    }

    #[test]
    fn only_the_native_target_may_omit_its_qualifier() {
        let purge = "Purg demo [1.0]\nPurg demo:i386 [1.1]\n";
        let tx = parse_actions(purge, Operation::Uninstall, "demo:amd64", Some("demo")).unwrap();
        assert_eq!(tx.removals, ["demo:amd64", "demo:i386"]);
        assert!(parse("Purg demo [1.0]\n", Operation::Uninstall, "demo:i386").is_err());
        assert!(parse_actions(
            "Purg demo:i386 [1]\n",
            Operation::Uninstall,
            "demo:amd64",
            Some("demo")
        )
        .is_err());
        let update = parse_actions(
            "Inst demo [1] (2 Ubuntu [amd64])",
            Operation::Update,
            "demo:amd64",
            Some("demo"),
        )
        .unwrap();
        assert_eq!(update.upgrades, ["demo:amd64"]);
    }

    #[test]
    fn rejects_output_without_the_requested_action() {
        assert!(parse("0 upgraded, 0 removed.\n", Operation::Uninstall, "gimp").is_err());
    }

    #[test]
    fn fingerprint_changes_when_transaction_changes() {
        let first = parse("Purg gimp [1]\n", Operation::Uninstall, "gimp").unwrap();
        let second = parse(
            "Purg gimp [1]\nRemv gimp-data [1]\n",
            Operation::Uninstall,
            "gimp",
        )
        .unwrap();
        assert_ne!(first.fingerprint, second.fingerprint);
    }
}
