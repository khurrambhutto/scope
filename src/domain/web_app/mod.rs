//! Web-app shortcuts that Chromium-based browsers write into the user's
//! applications folder (`--app-id=<id>` or `--app=<url>`). Scope can only move
//! the shortcut and its dedicated hicolor icons to Trash; the site, its data
//! and the browser's own app list stay with the browser.

use std::future::Future;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::domain::appimage::desktop::{tokenize, unescape, DesktopFile};
use crate::domain::extracted_app::{Identity, Roots};
use crate::domain::operations::OperationResult;
use crate::domain::system::trash::is_missing;

const ENTRY_LIMIT: usize = 100_000;
const WALK_TIMEOUT: Duration = Duration::from_secs(3);
const ICON_EXTENSIONS: &[&str] = &["png", "svg", "xpm"];

/// Browser launch programs, matched by file name, and their display names.
const BROWSERS: &[(&str, &str)] = &[
    ("google-chrome", "Google Chrome"),
    ("google-chrome-stable", "Google Chrome"),
    ("google-chrome-beta", "Google Chrome Beta"),
    ("google-chrome-unstable", "Google Chrome Dev"),
    ("chromium", "Chromium"),
    ("chromium-browser", "Chromium"),
    ("brave", "Brave"),
    ("brave-browser", "Brave"),
    ("brave-browser-stable", "Brave"),
    ("brave-browser-beta", "Brave Beta"),
    ("brave-browser-nightly", "Brave Nightly"),
    ("microsoft-edge", "Microsoft Edge"),
    ("microsoft-edge-stable", "Microsoft Edge"),
    ("microsoft-edge-beta", "Microsoft Edge Beta"),
    ("microsoft-edge-dev", "Microsoft Edge Dev"),
    ("vivaldi", "Vivaldi"),
    ("vivaldi-stable", "Vivaldi"),
    ("vivaldi-snapshot", "Vivaldi Snapshot"),
    ("opera", "Opera"),
    ("thorium-browser", "Thorium"),
    ("helium", "Helium"),
    ("helium-browser", "Helium"),
    ("helium-wrapper", "Helium"),
];

/// Flatpak application IDs of Chromium-based browsers.
const FLATPAK_BROWSERS: &[(&str, &str)] = &[
    ("com.google.Chrome", "Google Chrome"),
    ("com.google.ChromeDev", "Google Chrome Dev"),
    ("org.chromium.Chromium", "Chromium"),
    (
        "io.github.ungoogled_software.ungoogled_chromium",
        "Ungoogled Chromium",
    ),
    ("com.brave.Browser", "Brave"),
    ("com.microsoft.Edge", "Microsoft Edge"),
    ("com.vivaldi.Vivaldi", "Vivaldi"),
    ("com.opera.Opera", "Opera"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebApp {
    pub launcher: PathBuf,
    pub browser: Option<String>,
    pub icons: Vec<PathBuf>,
    home: PathBuf,
    applications: PathBuf,
    identities: Vec<(PathBuf, Identity)>,
}

impl WebApp {
    pub fn label(&self) -> String {
        match &self.browser {
            Some(browser) => format!("Web app · {browser}"),
            None => "Web app".into(),
        }
    }

    pub fn browser_name(&self) -> &str {
        self.browser.as_deref().unwrap_or("the browser")
    }
}

enum Site {
    Id(String),
    Url,
}

pub fn discover(desktop_file: &Path) -> Result<WebApp> {
    discover_with_roots(&Roots::current()?, desktop_file)
}

pub fn discover_with_roots(roots: &Roots, desktop_file: &Path) -> Result<WebApp> {
    if desktop_file.parent() != Some(roots.applications.as_path()) {
        bail!("Only a shortcut directly in your applications directory can be removed");
    }
    let owner = Identity::read(&roots.home)?.owner();
    let launcher_id = Identity::read(desktop_file)?;
    if !desktop_file.is_file() || launcher_id.owner() != owner {
        bail!("The web app shortcut is not an owned regular file");
    }
    let desktop = DesktopFile::read_strict(desktop_file)?;
    if desktop.entry("Type") != Some("Application") {
        bail!("Not an application launcher");
    }
    let tokens = program_tokens(&unescape(desktop.entry("Exec").context("No Exec")?));
    let site = site(&tokens).context("Not a browser web app")?;
    let stem = desktop_file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("Launcher name is not valid UTF-8")?;
    let browser = browser(&tokens);
    if browser.is_none() {
        let Site::Id(id) = &site else {
            bail!("Unknown browser");
        };
        let conventional = desktop.entry("StartupWMClass") == Some(&format!("crx_{id}"))
            || stem.split('-').nth(1) == Some(id.as_str());
        if !conventional {
            bail!("Unknown browser");
        }
    }
    let mut identities = vec![(desktop_file.to_path_buf(), launcher_id)];
    let icon = desktop.entry("Icon").map(unescape).filter(|icon| {
        !icon.is_empty()
            && !icon.starts_with('.')
            && !icon.contains('/')
            && match &site {
                Site::Id(id) => icon.contains(id.as_str()),
                Site::Url => icon == stem,
            }
    });
    let mut icons = Vec::new();
    if let Some(icon) = icon {
        if !icon_claimed_elsewhere(roots, desktop_file, &icon)? {
            for path in dedicated_icons(roots, &icon, owner)? {
                identities.push((path.clone(), Identity::read(&path)?));
                icons.push(path);
            }
        }
    }
    Ok(WebApp {
        launcher: desktop_file.to_path_buf(),
        browser,
        icons,
        home: roots.home.clone(),
        applications: roots.applications.clone(),
        identities,
    })
}

fn program_tokens(exec: &str) -> Vec<String> {
    let mut tokens = tokenize(exec);
    if tokens.first().is_some_and(|t| t == "env") {
        let skip = 1 + tokens[1..]
            .iter()
            .take_while(|t| t.split_once('=').is_some_and(|(k, _)| !k.is_empty()))
            .count();
        tokens.drain(..skip);
    }
    tokens
}

fn site(tokens: &[String]) -> Option<Site> {
    tokens.iter().skip(1).find_map(|token| {
        if let Some(id) = token.strip_prefix("--app-id=") {
            (id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)))
                .then(|| Site::Id(id.into()))
        } else {
            token
                .strip_prefix("--app=")
                .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
                .map(|_| Site::Url)
        }
    })
}

fn browser(tokens: &[String]) -> Option<String> {
    let program = Path::new(tokens.first()?).file_name()?.to_str()?;
    if let Some((_, name)) = BROWSERS.iter().find(|(binary, _)| *binary == program) {
        return Some((*name).into());
    }
    (program == "flatpak")
        .then(|| {
            tokens.iter().find_map(|token| {
                FLATPAK_BROWSERS
                    .iter()
                    .find(|(id, _)| id == token)
                    .map(|(_, name)| (*name).into())
            })
        })
        .flatten()
}

fn ordinary_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
        && path.canonicalize().is_ok_and(|real| real == path)
}

/// Owned regular icon files named exactly `<icon>.<ext>` in the user's hicolor
/// theme. Linked folders or files are never included.
fn dedicated_icons(roots: &Roots, icon: &str, owner: u32) -> Result<Vec<PathBuf>> {
    let Some(data) = roots.applications.parent() else {
        return Ok(Vec::new());
    };
    let hicolor = data.join("icons/hicolor");
    if !ordinary_dir(&hicolor) {
        return Ok(Vec::new());
    }
    let mut icons = Vec::new();
    for (count, entry) in std::fs::read_dir(&hicolor)?.enumerate() {
        if count >= 256 {
            bail!("The icon theme has too many size folders to inspect");
        }
        let apps = entry?.path().join("apps");
        if !ordinary_dir(&apps) {
            continue;
        }
        for extension in ICON_EXTENSIONS {
            let path = apps.join(format!("{icon}.{extension}"));
            if path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.uid() == owner)
            {
                icons.push(path);
            }
        }
    }
    icons.sort();
    Ok(icons)
}

/// Whether any other launcher in an XDG applications folder uses the same
/// icon name; such icons stay. An incomplete search keeps the shortcut
/// unmanaged.
fn icon_claimed_elsewhere(roots: &Roots, launcher: &Path, icon: &str) -> Result<bool> {
    let start = Instant::now();
    let mut visited = 0;
    for base in std::iter::once(&roots.applications).chain(&roots.other_applications) {
        let mut pending = vec![(base.clone(), 0)];
        while let Some((dir, depth)) = pending.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("Cannot check shared icon use"),
            };
            for entry in entries {
                visited += 1;
                if visited > ENTRY_LIMIT || start.elapsed() > WALK_TIMEOUT {
                    bail!("Shared icon search is incomplete");
                }
                let path = entry?.path();
                let meta = path.symlink_metadata()?;
                if meta.is_dir() {
                    if depth >= 8 {
                        bail!("Shared icon search exceeded its depth bound");
                    }
                    pending.push((path, depth + 1));
                    continue;
                }
                if path == launcher || path.extension().is_none_or(|ext| ext != "desktop") {
                    continue;
                }
                let other = DesktopFile::read(&path)
                    .context("Cannot read a launcher while checking shared icons")?;
                if other.entry("Icon").map(unescape).as_deref() == Some(icon) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

pub fn verify(web_app: &WebApp) -> Result<()> {
    verify_with_roots(&Roots::current()?, web_app)
}

pub fn verify_with_roots(roots: &Roots, web_app: &WebApp) -> Result<()> {
    if web_app.home != roots.home || web_app.applications != roots.applications {
        bail!("Web app shortcut context changed");
    }
    if &discover_with_roots(roots, &web_app.launcher)? != web_app {
        bail!("The web app shortcut changed since preview; rescan first");
    }
    Ok(())
}

pub async fn uninstall(
    web_app: &WebApp,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult {
    let roots = match Roots::current() {
        Ok(roots) => roots,
        Err(error) => return OperationResult::failed(error.to_string()),
    };
    remove(
        &roots,
        web_app,
        |path| {
            let expected = web_app.expected(&path);
            async move {
                let expected = expected.context("Reviewed shortcut identity is missing")?;
                crate::domain::system::trash::trash_checked(&path, move |candidate| {
                    if Identity::read(candidate)? != expected {
                        bail!("The shortcut changed before Trash");
                    }
                    Ok(())
                })
                .await
            }
        },
        on_line,
    )
    .await
}

impl WebApp {
    fn expected(&self, path: &Path) -> Option<Identity> {
        self.identities
            .iter()
            .find(|(original, _)| original == path)
            .map(|(_, identity)| identity.clone())
    }
}

async fn remove<F, Fut>(
    roots: &Roots,
    web_app: &WebApp,
    trash: F,
    on_line: &(dyn Fn(&str) + Send + Sync),
) -> OperationResult
where
    F: Fn(PathBuf) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    if let Err(error) = verify_with_roots(roots, web_app) {
        return OperationResult::failed(error.to_string());
    }
    if let Err(error) = trash(web_app.launcher.clone()).await {
        return OperationResult::failed(format!(
            "Could not move the web app shortcut to Trash: {error}"
        ));
    }
    if !is_missing(&web_app.launcher) {
        return OperationResult::failed(
            "The web app shortcut remains or cannot be verified after Trash.",
        );
    }
    on_line(&format!(
        "[scope] moved {} to Trash",
        web_app.launcher.display()
    ));
    let mut warnings = Vec::new();
    for icon in &web_app.icons {
        if web_app
            .expected(icon)
            .is_none_or(|expected| Identity::read(icon).ok() != Some(expected))
        {
            warnings.push(format!("Skipped {}: icon changed", icon.display()));
            continue;
        }
        match trash(icon.clone()).await {
            Err(error) => warnings.push(format!("{}: {error}", icon.display())),
            Ok(()) if !is_missing(icon) => warnings.push(format!(
                "{} remains or cannot be verified after Trash",
                icon.display()
            )),
            Ok(()) => {}
        }
    }
    for warning in &warnings {
        on_line(warning);
    }
    OperationResult {
        success: true,
        message: "The web app shortcut was moved to Trash.".into(),
        logs: String::new(),
        exit_code: Some(0),
        warnings,
        cleanup: Vec::new(),
    }
}

#[cfg(test)]
mod tests;
