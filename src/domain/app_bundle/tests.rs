use super::*;

fn home() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap().join("home");
    std::fs::create_dir_all(&home).unwrap();
    (temp, home)
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

#[test]
fn electron_wrapper_resolves_to_its_app_folder_and_asar_version() {
    let (_temp, home) = home();
    let app = home.join(".local/share/Antigravity");
    write(
        &app.join("antigravity"),
        "#!/bin/sh\nexec ./antigravity-bin\n",
    );
    std::fs::create_dir_all(app.join("resources")).unwrap();
    asar::write_fixture(
        &app.join("resources/app.asar"),
        r#"{"name":"antigravity","productName":"Antigravity","version":"2.9.1"}"#,
    );
    assert_eq!(folder(&app.join("antigravity"), &home), Some(app.clone()));
    assert_eq!(version(&app).as_deref(), Some("2.9.1"));
    let package = asar_package(&app.join("resources/app.asar")).unwrap();
    assert_eq!(package.product_name.as_deref(), Some("Antigravity"));
}

#[test]
fn wrapper_in_a_shared_folder_has_no_app_folder() {
    let (_temp, home) = home();
    write(&home.join(".local/bin/tool"), "#!/bin/sh\n");
    std::fs::create_dir_all(home.join(".local/bin/resources/app")).unwrap();
    assert_eq!(folder(&home.join(".local/bin/tool"), &home), None);
}

#[test]
fn plain_folder_without_bundle_markers_is_not_an_app_folder() {
    let (_temp, home) = home();
    write(&home.join("tools/thing/run.sh"), "#!/bin/sh\n");
    assert_eq!(folder(&home.join("tools/thing/run.sh"), &home), None);
}

#[test]
fn zed_style_bin_wrapper_resolves_to_the_bundle_root() {
    let (_temp, home) = home();
    let app = home.join(".local/zed.app");
    write(&app.join("bin/zed"), "cli");
    write(&app.join("libexec/zed-editor"), "editor");
    write(&app.join("share/applications/dev.zed.Zed.desktop"), "");
    assert_eq!(folder(&app.join("bin/zed"), &home), Some(app));
}

#[test]
fn symlinked_metadata_and_oversized_versions_are_ignored() {
    let (_temp, home) = home();
    let app = home.join("apps-x/Thing");
    write(
        &home.join("elsewhere/package.json"),
        r#"{"version":"9.9.9"}"#,
    );
    std::fs::create_dir_all(app.join("resources/app")).unwrap();
    std::os::unix::fs::symlink(
        home.join("elsewhere/package.json"),
        app.join("resources/app/package.json"),
    )
    .unwrap();
    assert_eq!(version(&app), None);
    std::fs::remove_file(app.join("resources/app/package.json")).unwrap();
    write(
        &app.join("resources/app/package.json"),
        &format!(r#"{{"version":"{}"}}"#, "1".repeat(100)),
    );
    assert_eq!(version(&app), None);
    write(&app.join("product-info.json"), r#"{"version":"2025.1"}"#);
    assert_eq!(version(&app).as_deref(), Some("2025.1"));
}

#[test]
fn truncated_asar_index_is_rejected() {
    let (_temp, home) = home();
    let path = home.join("app.asar");
    asar::write_fixture(&path, r#"{"version":"1.0.0"}"#);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() - 4]).unwrap();
    assert!(asar_package(&path).is_none());
}
