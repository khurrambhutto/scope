use super::*;

#[test]
fn rejects_protected_archive_metadata() {
    assert!(metadata("systemd\n999\namd64\n").is_err());
}

#[test]
fn rejects_invalid_package_names() {
    for name in [
        "-option",
        "../escape",
        "app:amd64",
        "App",
        "a",
        "app*",
        "app name",
    ] {
        assert!(metadata(&format!("{name}\n1.0\nall\n")).is_err(), "{name}");
    }
}

#[test]
fn accepts_debian_names_and_epochs() {
    assert_eq!(
        metadata("demo-app+tools\n2:1.0-3\nall\n").unwrap().1,
        "2:1.0-3"
    );
}

fn install_plan(source: &Path, sha256: &str, package_id: &str) -> DebInstallPlan {
    DebInstallPlan {
        source: source.into(),
        sha256: sha256.into(),
        package_id: package_id.into(),
        version: "1.0".into(),
        architecture: "all".into(),
        installed_version: None,
        metadata: Default::default(),
        size_bytes: 0,
        changes: vec![],
    }
}

fn registered_fixture(directory: &Path, plan_id: &str) -> (PathBuf, Arc<Archive>) {
    let source = directory.join("changed.deb");
    std::fs::write(&source, "preview bytes").unwrap();
    let archive = Arc::new(Archive::copy(&source).unwrap());
    deb_archive::register(plan_id, &source, Arc::clone(&archive));
    (source, archive)
}

#[tokio::test]
async fn revalidation_and_apply_never_copy_the_opened_file_again() {
    // These integration checks execute the native Debian tools.
    if !crate::domain::apt::native_system() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let plan_id = "deb-test-no-copy";
    let (source, archive) = registered_fixture(directory.path(), plan_id);
    let plan = install_plan(&source, archive.sha256(), "scope-deb-fixture-absent");
    drop(archive);
    std::fs::remove_file(&source).unwrap();
    revalidate(plan_id, &plan).await.unwrap();
    let verified = verified_archive(plan_id, &plan).await.unwrap();
    assert_eq!(verified.sha256(), plan.sha256);
    let error = verified_archive(plan_id, &plan).await.err().unwrap();
    assert!(
        error.to_string().contains("Open the .deb again."),
        "{error}"
    );
}

#[tokio::test]
async fn missing_private_copy_fails_closed() {
    let plan = install_plan(
        Path::new("/does-not-exist.deb"),
        "digest",
        "scope-deb-fixture",
    );
    for error in [
        revalidate("deb-test-never-registered", &plan)
            .await
            .unwrap_err(),
        verified_archive("deb-test-never-registered", &plan)
            .await
            .err()
            .unwrap(),
    ] {
        assert!(
            error.to_string().contains("Open the .deb again."),
            "{error}"
        );
    }
}

#[tokio::test]
async fn tampered_private_copy_is_rejected_before_querying_installed_state() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let plan_id = "deb-test-tampered";
    let (source, archive) = registered_fixture(directory.path(), plan_id);
    let mut plan = install_plan(&source, archive.sha256(), "scope-deb-fixture-absent");
    plan.installed_version = Some("changed-state-would-also-fail".into());
    std::fs::set_permissions(archive.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(archive.path(), "different bytes").unwrap();
    drop(archive);
    assert!(verified_archive(plan_id, &plan)
        .await
        .err()
        .unwrap()
        .to_string()
        .contains("changed since preview"));
}

#[tokio::test]
async fn protection_is_rechecked_before_reading_archive() {
    let plan = DebInstallPlan {
        source: PathBuf::from("/does-not-exist.deb"),
        sha256: String::new(),
        package_id: "apt".into(),
        version: "1.0".into(),
        architecture: "all".into(),
        installed_version: None,
        metadata: Default::default(),
        size_bytes: 0,
        changes: vec![],
    };
    assert!(revalidate("deb-test-protected", &plan)
        .await
        .unwrap_err()
        .to_string()
        .contains("protected package"));
}

fn fixture(directory: &Path, version: &str) -> PathBuf {
    let root = directory.join(format!("root-{version}"));
    std::fs::create_dir_all(root.join("DEBIAN")).unwrap();
    std::fs::write(root.join("DEBIAN/control"), format!(
        "Package: scope-deb-fixture\nVersion: {version}\nArchitecture: all\nMaintainer: Scope Tests <test@example.invalid>\nHomepage: https://example.invalid/app\nDescription: Disposable archive fixture\n .\n A longer description.\nSection: utils\nPriority: optional\n"
    )).unwrap();
    std::fs::write(root.join("DEBIAN/preinst"), "#!/bin/sh\nexit 99\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        root.join("DEBIAN/preinst"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let archive = directory.join(format!("a file with spaces-{version}.deb"));
    let output = std::process::Command::new("dpkg-deb")
        .args(["--build", "--root-owner-group"])
        .arg(root)
        .arg(&archive)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    archive
}

#[tokio::test]
async fn real_archive_metadata_and_isolated_apt_simulation_never_execute_scripts() {
    // These integration checks execute the native Debian tools.
    if !crate::domain::apt::native_system() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let source = fixture(directory.path(), "1.0");
    let archive = Archive::copy(&source).unwrap();
    let output = query(
        "dpkg-deb",
        &[
            "--show",
            "--showformat=${Package}\n${Version}\n${Architecture}\n${Homepage}\n${Description}\n",
            archive.argument().unwrap(),
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        metadata(&output).unwrap(),
        ("scope-deb-fixture".into(), "1.0".into(), "all".into())
    );
    let app = app_metadata(&output);
    assert_eq!(app.homepage.as_deref(), Some("https://example.invalid/app"));
    assert_eq!(
        app.description.as_deref(),
        Some("Disposable archive fixture\n\nA longer description.")
    );
    let status = directory.path().join("status");
    std::fs::write(&status, "").unwrap();
    let lists_option = format!(
        "Dir::State::lists={}",
        directory.path().join("lists").display()
    );
    let status_option = format!("Dir::State::status={}", status.display());
    let output = query(
        "apt-get",
        &[
            "-s",
            "-o",
            &status_option,
            "-o",
            "Dir::Etc::sourcelist=/dev/null",
            "-o",
            "Dir::Etc::sourceparts=-",
            "-o",
            &lists_option,
            "-o",
            "Debug::NoLocking=1",
            "install",
            "-y",
            "--",
            archive.argument().unwrap(),
        ],
    )
    .await
    .unwrap();
    let transaction =
        apt_transaction::parse(&output, Operation::Install, "scope-deb-fixture").unwrap();
    assert_eq!(transaction.installs, vec!["scope-deb-fixture"]);
    assert!(transaction.upgrades.is_empty());
    assert_eq!(std::fs::read_to_string(status).unwrap(), "");
}

#[tokio::test]
async fn corrupted_archive_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("bad.deb");
    std::fs::write(&source, "not a Debian archive").unwrap();
    assert!(preview(&source).await.is_err());
}

#[test]
fn install_rejects_indirect_protected_upgrades_but_accepts_new_dependencies() {
    let upgraded = apt_transaction::parse(
        "Inst demo (1.0 local-deb [all])\nInst libssl3 [3.0] (3.1 Ubuntu [amd64])\n",
        Operation::Install,
        "demo",
    )
    .unwrap();
    assert!(validate_transaction(&upgraded).is_err());
    let dependency = apt_transaction::parse(
        "Inst demo (1.0 local-deb [all])\nInst libssl3 (3.1 Ubuntu [amd64])\n",
        Operation::Install,
        "demo",
    )
    .unwrap();
    assert!(validate_transaction(&dependency).is_ok());
}

#[test]
fn rejects_installed_state_changes_for_both_new_installs_and_upgrades() {
    assert!(validate_installed_state(None, Some("1.0")).is_err());
    assert!(validate_installed_state(Some("1.0"), None).is_err());
    assert!(validate_installed_state(Some("1.0"), Some("1.1")).is_err());
    assert!(validate_installed_state(None, None).is_ok());
    assert!(validate_installed_state(Some("1.0"), Some("1.0")).is_ok());
}

#[test]
fn compact_install_preview_retains_additional_apt_changes() {
    let transaction = apt_transaction::parse(
        "Inst demo (2.0 local-deb [all])\nInst helper (1.0 Ubuntu [all])\nInst editor [1.0] (2.0 Ubuntu [all])\nRemv old-editor [1.0]\n",
        Operation::Install,
        "demo",
    ).unwrap();
    assert_eq!(
        transaction_changes(&transaction, "demo"),
        vec![
            "Also installs: helper.",
            "Also upgrades: editor.",
            "Removes: old-editor.",
        ]
    );
}

#[test]
fn compact_install_preview_omits_the_target_from_additional_changes() {
    let transaction = apt_transaction::parse(
        "Inst demo [1.0] (2.0 local-deb [all])\n",
        Operation::Install,
        "demo",
    )
    .unwrap();
    assert!(transaction_changes(&transaction, "demo").is_empty());
}

#[tokio::test]
async fn install_target_rejects_update_and_uninstall_routes() {
    let install = DebInstallPlan {
        source: PathBuf::from("/not-an-installed-package.deb"),
        sha256: "digest".into(),
        package_id: "demo".into(),
        version: "2.0".into(),
        architecture: "all".into(),
        installed_version: Some("1.0".into()),
        metadata: Default::default(),
        size_bytes: 0,
        changes: vec![],
    };
    let plan = OperationPlan {
        plan_id: "fixture".into(),
        operation: Operation::Install,
        target: OperationTarget::DebInstall {
            plan: Box::new(install),
        },
        display_name: "demo".into(),
        current_version: "1.0".into(),
        target_version: "2.0".into(),
        requires_auth: true,
        auth_method: AuthMethod::Pkexec,
        protected: false,
        protection_reason: None,
        steps: vec![],
        created_at_ms: 0,
        transaction_fingerprint: None,
        snap_details: None,
        cleanup: Default::default(),
    };
    let state = probe::ProbedPackage {
        present: true,
        version: Some("1.0".into()),
        has_update: Some(true),
    };
    assert!(super::super::update::revalidate(&plan, &state).is_err());
    assert!(super::super::uninstall::revalidate(&plan, &state).is_err());
    assert!(!super::super::update::apply(&plan, &|_| {}).await.success);
    assert!(!super::super::uninstall::apply(&plan, &|_| {}).await.success);
    assert!(apply(&plan, &|_| {}, &|_, _| {}).await.is_err());
}

#[test]
fn foreign_architectures_use_the_qualified_dpkg_identity() {
    assert_eq!(
        package_identity("demo", "all", "amd64\n", "").unwrap(),
        "demo"
    );
    assert_eq!(
        package_identity("demo", "amd64", "amd64\n", "").unwrap(),
        "demo"
    );
    assert_eq!(
        package_identity("demo", "i386", "amd64\n", "i386\narmhf\n").unwrap(),
        "demo:i386"
    );
    let error = package_identity("demo", "arm64", "amd64\n", "i386\n").unwrap_err();
    assert_eq!(
        error.to_string(),
        "This package is built for arm64, but this computer uses amd64."
    );
    assert!(
        ensure_allowed(&package_identity("systemd", "i386", "amd64", "i386").unwrap()).is_err()
    );
}

#[test]
fn foreign_simulation_matches_the_qualified_identity() {
    let transaction = apt_transaction::parse(
        "Inst demo:i386 (1.0 local-deb [i386])\nInst libdemo1:i386 (2.0 Ubuntu [i386])\nConf demo:i386 (1.0 local-deb [i386])\n",
        Operation::Install,
        "demo:i386",
    )
    .unwrap();
    assert_eq!(transaction.installs, ["demo:i386", "libdemo1:i386"]);
    assert!(apt_transaction::parse(
        "Inst demo (1.0 local-deb [amd64])\n",
        Operation::Install,
        "demo:i386"
    )
    .is_err());
    assert_eq!(
        transaction_changes(&transaction, "demo:i386"),
        ["Also installs: libdemo1:i386."]
    );
}

#[test]
fn install_command_keeps_conffiles_waits_for_locks_and_reports_status() {
    assert_eq!(
        install_args("/tmp/scope-deb-x/package.deb", true),
        [
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
            "-o",
            "DPkg::Lock::Timeout=300",
            "-o",
            "APT::Status-Fd=1",
            "install",
            "-y",
            "--no-remove",
            "--",
            "/tmp/scope-deb-x/package.deb",
        ]
    );
    assert!(!install_args("/tmp/x.deb", false).contains(&"--no-remove"));
    assert_eq!(
        simulation_args("/tmp/x.deb"),
        ["-s", "install", "-y", "--", "/tmp/x.deb"]
    );
}

#[tokio::test]
async fn version_messages_explain_reinstalls_and_downgrades() {
    // These integration checks execute the native Debian tools.
    if !crate::domain::apt::native_system() {
        return;
    }
    assert!(ensure_newer("demo", "2.0", "1.0").await.is_ok());
    assert_eq!(
        ensure_newer("demo", "1:1.0", "1:1.0")
            .await
            .unwrap_err()
            .to_string(),
        "demo 1:1.0 is already installed."
    );
    assert_eq!(
        ensure_newer("demo", "1.0", "1.0-2")
            .await
            .unwrap_err()
            .to_string(),
        "A newer version (1.0-2) is already installed."
    );
}
