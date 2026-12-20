use super::*;
use std::os::unix::fs::PermissionsExt as _;

struct Fixture {
    _temp: tempfile::TempDir,
    roots: Roots,
    launcher: PathBuf,
    root: PathBuf,
}
fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = home.join(".local/opt/Handy");
    let applications = home.join(".local/share/applications");
    let processes = temp.path().join("proc");
    for path in [
        root.join("usr/bin"),
        applications.clone(),
        processes.clone(),
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(root.join("AppRun"), b"#!/bin/sh\nexec usr/bin/handy\n").unwrap();
    std::fs::set_permissions(root.join("AppRun"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(root.join("usr/bin/handy"), b"app").unwrap();
    std::fs::write(
        root.join("Handy.desktop"),
        "[Desktop Entry]\nType=Application\nName=Handy\nExec=handy\n",
    )
    .unwrap();
    let launcher = applications.join("handy.desktop");
    std::fs::write(
        &launcher,
        format!(
            "[Desktop Entry]\nType=Application\nName=Handy\nExec={}\nIcon={}\n",
            root.join("AppRun").display(),
            root.join("handy.png").display()
        ),
    )
    .unwrap();
    std::fs::create_dir(processes.join("self")).unwrap();
    std::fs::write(processes.join("self/mountinfo"), "").unwrap();
    Fixture {
        _temp: temp,
        roots: Roots {
            home,
            applications,
            other_applications: Vec::new(),
            processes,
        },
        launcher,
        root,
    }
}

#[test]
fn dedicated_appdir_is_discovered_without_including_downloads() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    assert_eq!(install.root, f.root);
    assert_eq!(install.launchers, vec![f.launcher]);
}

#[test]
fn arbitrary_local_executable_is_not_an_installation() {
    let f = fixture();
    std::fs::remove_file(f.root.join("Handy.desktop")).unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[test]
fn replaced_root_and_new_launcher_invalidate_preview() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    std::fs::copy(&f.launcher, f.roots.applications.join("second.desktop")).unwrap();
    assert!(verify_with_roots(&f.roots, &install).is_err());
}

#[test]
fn symlinked_root_is_rejected() {
    let f = fixture();
    let real = f.roots.home.join("Handy-real");
    std::fs::rename(&f.root, &real).unwrap();
    std::os::unix::fs::symlink(real, &f.root).unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[test]
fn foreign_launcher_claim_blocks_root_removal() {
    let mut f = fixture();
    let other = f._temp.path().join("system-applications");
    std::fs::create_dir(&other).unwrap();
    std::fs::copy(&f.launcher, other.join("handy.desktop")).unwrap();
    f.roots.other_applications.push(other);
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[tokio::test]
async fn running_executable_blocks_uninstall() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let process = f.roots.processes.join("123");
    std::fs::create_dir(&process).unwrap();
    std::os::unix::fs::symlink(f.root.join("usr/bin/handy"), process.join("exe")).unwrap();
    let result = remove(
        &f.roots,
        &install,
        &[],
        |_| async { panic!("running app reached Trash") },
        &|_| {},
    )
    .await;
    assert!(!result.success && result.message.contains("still running"));
}

#[tokio::test]
async fn uninstall_rejects_a_missing_review_before_touching_app_files() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let result = uninstall(&install, &Default::default(), &|_| {}).await;
    assert!(!result.success && result.message.contains("reviewed uninstall plan"));
    assert!(f.root.exists() && f.launcher.exists());
}

#[tokio::test]
async fn only_previewed_protected_processes_can_be_acknowledged_for_app_files() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let process = f.roots.processes.join("123");
    std::fs::create_dir(&process).unwrap();
    std::os::unix::fs::symlink("/usr/bin/unrelated", process.join("exe")).unwrap();
    std::fs::write(process.join("cmdline"), b"/usr/bin/unrelated\0").unwrap();
    std::fs::write(
        process.join("stat"),
        format!("123 (fixture) {} 42", vec!["0"; 19].join(" ")),
    )
    .unwrap();
    for gaps in [vec![], vec!["123:41".into()]] {
        let result = remove(
            &f.roots,
            &install,
            &gaps,
            |_| async { panic!("unreviewed process gap reached Trash") },
            &|_| {},
        )
        .await;
        assert!(!result.success && f.root.exists() && f.launcher.exists());
    }
    let trash = f._temp.path().join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let result = remove(
        &f.roots,
        &install,
        &["123:42".into()],
        |path| {
            let trash = &trash;
            async move {
                std::fs::rename(&path, trash.join(path.file_name().unwrap()))?;
                Ok(())
            }
        },
        &|_| {},
    )
    .await;
    assert!(
        result.success && !f.root.exists() && !f.launcher.exists(),
        "{result:?}"
    );
}

#[tokio::test]
async fn uninstall_moves_tree_and_launcher_but_preserves_documents() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let documents = f.roots.home.join("Documents");
    std::fs::create_dir(&documents).unwrap();
    std::fs::write(documents.join("notes.md"), b"keep").unwrap();
    let trash = f._temp.path().join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let result = remove(
        &f.roots,
        &install,
        &[],
        |path| {
            let trash = &trash;
            async move {
                std::fs::rename(&path, trash.join(path.file_name().unwrap()))?;
                Ok(())
            }
        },
        &|_| {},
    )
    .await;
    assert!(result.success && result.warnings.is_empty(), "{result:?}");
    assert!(!f.root.exists());
    assert!(!f.launcher.exists());
    assert_eq!(std::fs::read(documents.join("notes.md")).unwrap(), b"keep");
    assert!(trash.join("Handy/usr/bin/handy").exists());
}

#[tokio::test]
async fn failed_launcher_move_is_reported_after_tree_removal() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let trash = f._temp.path().join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let result = remove(
        &f.roots,
        &install,
        &[],
        |path| {
            let trash = &trash;
            let launcher = &f.launcher;
            async move {
                if &path == launcher {
                    bail!("fixture failure");
                }
                std::fs::rename(&path, trash.join(path.file_name().unwrap()))?;
                Ok(())
            }
        },
        &|_| {},
    )
    .await;
    assert!(result.success && !f.root.exists() && f.launcher.exists());
    assert!(result.warnings[0].contains("fixture failure"));
}
#[test]
fn same_device_mount_under_installation_is_rejected() {
    let f = fixture();
    std::fs::write(
        f.roots.processes.join("self/mountinfo"),
        format!(
            "12 11 0:1 / {} rw - tmpfs tmpfs rw\n",
            f.root.join("usr").display()
        ),
    )
    .unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[test]
fn launcher_action_claiming_tree_blocks_removal() {
    let f = fixture();
    std::fs::write(f.roots.applications.join("editor.desktop"), format!("[Desktop Entry]\nType=Application\nName=Other\nExec=/usr/bin/editor\n[Desktop Action open]\nExec={}\n", f.root.join("AppRun").display())).unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[tokio::test]
async fn successful_trash_status_without_absence_is_not_success() {
    let f = fixture();
    let install = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let result = remove(&f.roots, &install, &[], |_| async { Ok(()) }, &|_| {}).await;
    assert!(!result.success && f.root.exists() && f.launcher.exists());
}

#[tokio::test]
#[ignore = "read-only live metadata; needs SCOPE_VERIFY_EXTRACTED_DESKTOP"]
async fn readonly_live_extracted_installation_discovery() {
    let path = PathBuf::from(
        std::env::var_os("SCOPE_VERIFY_EXTRACTED_DESKTOP")
            .expect("explicit launcher path required"),
    );
    let installation = discover(&path).unwrap();
    println!(
        "Live read-only extracted candidate: {} at {}, {} verified launchers",
        installation.name,
        installation.root.display(),
        installation.launchers.len()
    );
    verify(&installation).unwrap();
    let mut package = crate::domain::package::InstalledPackage::new(
        crate::domain::package::PackageSource::Desktop,
        path.to_string_lossy(),
    );
    package.extracted_installation = Some(Box::new(installation));
    let plan = crate::domain::app_data::preview(&package).await;
    for warning in &plan.warnings {
        println!("Coverage: {warning}");
    }
    match crate::domain::app_data::preflight(&plan, &[]) {
        Ok(()) => println!("Live read-only extracted preflight: ready"),
        Err(error) => println!("Live read-only extracted preflight: {error}"),
    }
}

fn empty_roots(temp: &tempfile::TempDir) -> Roots {
    let home = temp.path().canonicalize().unwrap().join("home");
    let applications = home.join(".local/share/applications");
    let processes = temp.path().join("proc");
    std::fs::create_dir_all(&applications).unwrap();
    std::fs::create_dir_all(processes.join("self")).unwrap();
    std::fs::write(processes.join("self/mountinfo"), "").unwrap();
    Roots {
        home,
        applications,
        other_applications: Vec::new(),
        processes,
    }
}

fn write_executable(path: &Path, contents: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn zed(temp: &tempfile::TempDir) -> (Roots, PathBuf, PathBuf) {
    let roots = empty_roots(temp);
    let root = roots.home.join(".local/zed.app");
    write_executable(&root.join("bin/zed"), b"\x7fELFcli");
    write_executable(&root.join("libexec/zed-editor"), b"\x7fELFeditor");
    std::fs::create_dir_all(root.join("share/applications")).unwrap();
    std::fs::write(
        root.join("share/applications/dev.zed.Zed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zed\nExec=zed %U\nIcon=zed\n",
    )
    .unwrap();
    let launcher = roots.applications.join("dev.zed.Zed.desktop");
    std::fs::write(
        &launcher,
        format!(
            "[Desktop Entry]\nType=Application\nName=Zed\nTryExec={bin}\nExec={bin} %U\nIcon={root}/share/icons/hicolor/512x512/apps/zed.png\nActions=NewWorkspace;\n\n[Desktop Action NewWorkspace]\nExec={bin} --new %U\nName=Open a new workspace\n",
            bin = root.join("bin/zed").display(),
            root = root.display()
        ),
    )
    .unwrap();
    let bin = roots.home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(root.join("bin/zed"), bin.join("zed")).unwrap();
    std::os::unix::fs::symlink("../zed.app/bin/zed", bin.join("zed-relative")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", bin.join("other")).unwrap();
    (roots, launcher, root)
}

fn rename_into(trash: &Path) -> impl Fn(PathBuf) -> std::future::Ready<Result<()>> + '_ {
    move |path| {
        std::future::ready(
            std::fs::rename(&path, trash.join(path.file_name().unwrap())).map_err(Into::into),
        )
    }
}

#[test]
fn zed_install_is_discovered_with_only_its_absolute_command_link() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    let install = discover_with_roots(&roots, &launcher).unwrap();
    assert_eq!(install.root, root);
    assert_eq!(
        install.links().collect::<Vec<_>>(),
        vec![roots.home.join(".local/bin/zed")]
    );
}

#[test]
fn zed_without_its_bundled_editor_stays_discovery_only() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    std::fs::remove_file(root.join("libexec/zed-editor")).unwrap();
    assert!(discover_with_roots(&roots, &launcher).is_err());
}

#[test]
fn zed_layout_outside_its_reviewed_root_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    let moved = roots.home.join(".local/zed-copy.app");
    std::fs::rename(&root, &moved).unwrap();
    let text = std::fs::read_to_string(&launcher)
        .unwrap()
        .replace("zed.app", "zed-copy.app");
    std::fs::write(&launcher, text).unwrap();
    assert!(discover_with_roots(&roots, &launcher).is_err());
}

#[test]
fn zed_bundle_naming_another_app_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    std::fs::write(
        root.join("share/applications/dev.zed.Zed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Other\n",
    )
    .unwrap();
    assert!(discover_with_roots(&roots, &launcher).is_err());
}

fn antigravity(temp: &tempfile::TempDir, product: &str) -> (Roots, PathBuf, PathBuf) {
    let roots = empty_roots(temp);
    let root = roots.home.join(".local/share/Antigravity");
    write_executable(
        &root.join("antigravity"),
        b"#!/usr/bin/env bash\nexec \"$SCRIPT_DIR/antigravity-bin\" \"$@\"\n",
    );
    write_executable(&root.join("antigravity-bin"), b"\x7fELFelectron");
    std::fs::create_dir_all(root.join("resources")).unwrap();
    crate::domain::app_bundle::asar::write_fixture(
        &root.join("resources/app.asar"),
        &format!(r#"{{"name":"antigravity","productName":"{product}","version":"2.9.1"}}"#),
    );
    let launcher = roots.applications.join("antigravity.desktop");
    std::fs::write(
        &launcher,
        format!(
            "[Desktop Entry]\nType=Application\nName=Antigravity\nIcon={root}/antigravity.png\nTryExec={root}/antigravity\nExec={root}/antigravity %U\nPath={root}\n",
            root = root.display()
        ),
    )
    .unwrap();
    (roots, launcher, root)
}

#[test]
fn antigravity_install_reads_its_version_from_the_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = antigravity(&temp, "Antigravity");
    let install = discover_with_roots(&roots, &launcher).unwrap();
    assert_eq!((install.root, install.version.as_str()), (root, "2.9.1"));
}

#[test]
fn antigravity_folder_with_another_bundle_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, _) = antigravity(&temp, "Something Else");
    assert!(discover_with_roots(&roots, &launcher).is_err());
}

#[tokio::test]
async fn zed_uninstall_moves_root_launcher_and_link_but_keeps_other_links() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    let install = discover_with_roots(&roots, &launcher).unwrap();
    let trash = temp.path().join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let result = remove(&roots, &install, &[], rename_into(&trash), &|_| {}).await;
    assert!(result.success && result.warnings.is_empty(), "{result:?}");
    let bin = roots.home.join(".local/bin");
    assert!(!root.exists() && !launcher.exists() && is_missing(&bin.join("zed")));
    assert!(bin.join("other").symlink_metadata().is_ok());
    assert!(bin.join("zed-relative").symlink_metadata().is_ok());
}

#[tokio::test]
async fn retargeted_command_link_stops_removal_before_trash() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    let install = discover_with_roots(&roots, &launcher).unwrap();
    let link = roots.home.join(".local/bin/zed");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", &link).unwrap();
    let result = remove(
        &roots,
        &install,
        &[],
        |_| async { panic!("changed install reached Trash") },
        &|_| {},
    )
    .await;
    assert!(!result.success && root.exists());
}

#[test]
fn checked_link_identity_rejects_a_replaced_link() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, launcher, root) = zed(&temp);
    let install = discover_with_roots(&roots, &launcher).unwrap();
    let link = roots.home.join(".local/bin/zed");
    let expected = install.expected(&link).unwrap();
    assert!(expected.matches(&link).is_ok());
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(root.join("libexec/zed-editor"), &link).unwrap();
    assert!(expected.matches(&link).is_err());
}
