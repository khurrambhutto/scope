use super::*;

const ID: &str = "hnpfjngllnobngcgfapefoaidbinmjnm";

struct Fixture {
    temp: tempfile::TempDir,
    roots: Roots,
    launcher: PathBuf,
    icons: Vec<PathBuf>,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap().join("home");
    let applications = home.join(".local/share/applications");
    std::fs::create_dir_all(&applications).unwrap();
    let launcher = applications.join(format!("chrome-{ID}-Default.desktop"));
    std::fs::write(
        &launcher,
        format!("[Desktop Entry]\nVersion=1.0\nTerminal=false\nType=Application\nName=WhatsApp Web\nExec=/opt/helium/helium-wrapper --profile-directory=Default --app-id={ID}\nIcon=chrome-{ID}-Default\nStartupWMClass=crx_{ID}\n"),
    )
    .unwrap();
    let mut icons = Vec::new();
    for size in ["32x32", "128x128"] {
        let apps = home
            .join(".local/share/icons/hicolor")
            .join(size)
            .join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        let icon = apps.join(format!("chrome-{ID}-Default.png"));
        std::fs::write(&icon, b"png").unwrap();
        std::fs::write(apps.join("other.png"), b"keep").unwrap();
        icons.push(icon);
    }
    icons.sort();
    Fixture {
        roots: Roots {
            home,
            applications,
            other_applications: Vec::new(),
            processes: temp.path().join("proc"),
        },
        temp,
        launcher,
        icons,
    }
}

fn rename_into(trash: &Path) -> impl Fn(PathBuf) -> std::future::Ready<Result<()>> + '_ {
    move |path| {
        std::future::ready(
            std::fs::rename(&path, trash.join(path.file_name().unwrap())).map_err(Into::into),
        )
    }
}

#[test]
fn helium_shortcut_is_a_web_app_with_its_dedicated_icons() {
    let f = fixture();
    let app = discover_with_roots(&f.roots, &f.launcher).unwrap();
    assert_eq!(app.label(), "Web app · Helium");
    assert_eq!(app.icons, f.icons);
}

#[test]
fn ordinary_browser_launcher_is_not_a_web_app() {
    let f = fixture();
    std::fs::write(
        &f.launcher,
        "[Desktop Entry]\nType=Application\nName=Helium\nExec=/opt/helium/helium-wrapper --profile-directory=Work %U\nIcon=helium\n",
    )
    .unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher).is_err());
}

#[test]
fn unknown_program_needs_the_chromium_shortcut_convention() {
    let f = fixture();
    let text = std::fs::read_to_string(&f.launcher)
        .unwrap()
        .replace("/opt/helium/helium-wrapper", "/opt/fork/fork-browser");
    std::fs::write(&f.launcher, &text).unwrap();
    assert_eq!(
        discover_with_roots(&f.roots, &f.launcher).unwrap().label(),
        "Web app"
    );
    let renamed = f.roots.applications.join("fork.desktop");
    std::fs::write(&renamed, text.replace(&format!("crx_{ID}"), "fork")).unwrap();
    assert!(discover_with_roots(&f.roots, &renamed).is_err());
}

#[test]
fn icon_used_by_another_launcher_is_kept() {
    let f = fixture();
    std::fs::write(
        f.roots.applications.join("copy.desktop"),
        format!("[Desktop Entry]\nType=Application\nName=Copy\nExec=/usr/bin/true\nIcon=chrome-{ID}-Default\n"),
    )
    .unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher)
        .unwrap()
        .icons
        .is_empty());
}

#[test]
fn icon_name_without_the_app_id_is_never_removed() {
    let f = fixture();
    let text = std::fs::read_to_string(&f.launcher)
        .unwrap()
        .replace(&format!("Icon=chrome-{ID}-Default"), "Icon=other");
    std::fs::write(&f.launcher, text).unwrap();
    assert!(discover_with_roots(&f.roots, &f.launcher)
        .unwrap()
        .icons
        .is_empty());
}

#[test]
fn linked_icons_and_launchers_are_excluded() {
    let f = fixture();
    std::fs::remove_file(&f.icons[0]).unwrap();
    std::os::unix::fs::symlink(f.temp.path().join("elsewhere.png"), &f.icons[0]).unwrap();
    let app = discover_with_roots(&f.roots, &f.launcher).unwrap();
    assert_eq!(app.icons, vec![f.icons[1].clone()]);
    let linked = f.roots.applications.join("linked.desktop");
    std::os::unix::fs::symlink(&f.launcher, &linked).unwrap();
    assert!(discover_with_roots(&f.roots, &linked).is_err());
}

#[tokio::test]
async fn removal_moves_only_the_shortcut_and_its_icons() {
    let f = fixture();
    let app = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let trash = f.temp.path().join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let result = remove(&f.roots, &app, rename_into(&trash), &|_| {}).await;
    assert!(result.success && result.warnings.is_empty(), "{result:?}");
    assert!(!f.launcher.exists() && f.icons.iter().all(|icon| !icon.exists()));
    let others = f
        .roots
        .home
        .join(".local/share/icons/hicolor/32x32/apps/other.png");
    assert_eq!(std::fs::read(others).unwrap(), b"keep");
}

#[tokio::test]
async fn changed_shortcut_is_not_removed() {
    let f = fixture();
    let app = discover_with_roots(&f.roots, &f.launcher).unwrap();
    std::fs::write(
        &f.launcher,
        std::fs::read_to_string(&f.launcher).unwrap() + "\n",
    )
    .unwrap();
    let result = remove(
        &f.roots,
        &app,
        |_| async { panic!("changed shortcut reached Trash") },
        &|_| {},
    )
    .await;
    assert!(!result.success && f.launcher.exists());
}

#[tokio::test]
async fn checked_trash_rejects_a_replaced_shortcut() {
    let f = fixture();
    let app = discover_with_roots(&f.roots, &f.launcher).unwrap();
    let expected = app.expected(&f.launcher).unwrap();
    let launcher = f.launcher.clone();
    std::fs::remove_file(&launcher).unwrap();
    std::fs::write(&launcher, b"[Desktop Entry]\n").unwrap();
    let trash = f.temp.path().join("Trash");
    let moved = crate::domain::system::trash::trash_checked_into(&launcher, &trash, move |c| {
        anyhow::ensure!(Identity::read(c)? == expected, "changed");
        Ok(())
    })
    .await;
    assert!(moved.is_err() && launcher.exists());
}

fn package(f: &Fixture) -> crate::domain::package::InstalledPackage {
    let mut pkg = crate::domain::package::InstalledPackage::new(
        crate::domain::package::PackageSource::Desktop,
        f.launcher.to_string_lossy(),
    );
    pkg.app_kind = crate::domain::package::AppKind::Gui;
    pkg.version = "1".into();
    pkg.web_app = Some(Box::new(
        discover_with_roots(&f.roots, &f.launcher).unwrap(),
    ));
    pkg
}

#[test]
fn web_app_rows_offer_uninstall_and_are_labelled_with_their_browser() {
    let f = fixture();
    let pkg = package(&f);
    assert!(crate::domain::listing::can_uninstall(&pkg));
    assert_eq!(crate::theme::package_source_label(&pkg), "Web app · Helium");
}

#[test]
fn safety_rejects_a_shortcut_reviewed_in_another_context() {
    let f = fixture();
    let target = crate::domain::operations::OperationTarget::from_package(&package(&f)).unwrap();
    assert!(matches!(
        target,
        crate::domain::operations::OperationTarget::WebApp { .. }
    ));
    assert!(crate::domain::safety::check_target(&target).protected);
}

#[tokio::test]
async fn web_apps_are_never_updated() {
    let f = fixture();
    let mut pkg = package(&f);
    pkg.has_update = true;
    let error = crate::domain::operations::update::preview(&pkg)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("update with their browser"));
}
