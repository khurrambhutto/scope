//! System cleaning from a fixed, reviewed list. A scan measures known caches
//! and system storage, a plan holds the items the user confirmed, and apply
//! rechecks each one before deleting it permanently.

mod flatpak;
mod folder;
mod native;
mod processes;
mod report;
mod rules;
mod selection;
mod snapshot;
mod trash;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::Result;
use serde::Deserialize;

use crate::domain::operations::Plan;
use folder::Folder;
use processes::Running;
use rules::{Bases, Rule};

use native::Native;
pub use report::{tools as tool_reports, Report};
pub use trash::TrashSet;

/// Smaller finds are noise next to the space people clean for.
const MIN_BYTES: u64 = 1024 * 1024;
const MAX_WORKERS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub enum Group {
    Browsers,
    Apps,
    Developer,
    Games,
    #[serde(rename = "System caches")]
    System,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::System,
        Group::Browsers,
        Group::Apps,
        Group::Developer,
        Group::Games,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Browsers => "Browsers",
            Group::Apps => "Apps",
            Group::Developer => "Developer tools",
            Group::Games => "Games",
            Group::System => "System",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Bytes(u64),
    /// The tool decides how much of this it removes.
    UpTo(u64),
    Unknown,
}

impl Size {
    pub fn known(self) -> u64 {
        match self {
            Size::Bytes(bytes) => bytes,
            Size::UpTo(_) | Size::Unknown => 0,
        }
    }

    /// Orders rows; unknown sizes come last.
    pub fn rank(self) -> u64 {
        match self {
            Size::Bytes(bytes) | Size::UpTo(bytes) => bytes,
            Size::Unknown => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Folders(Vec<Folder>),
    Trash(TrashSet),
    Native(Native, Vec<Folder>),
}

/// What must not run while an item is cleaned.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Users {
    Programs(Vec<String>),
    Flatpak(String),
    Snap(String),
}

impl Users {
    fn blocked(&self, running: &Result<Running>) -> Option<String> {
        if matches!(self, Users::Programs(programs) if programs.is_empty()) {
            return None;
        }
        let Ok(running) = running else {
            return Some("Running apps could not be checked".into());
        };
        match self {
            Users::Programs(programs) => running
                .program(programs)
                .map(|name| format!("{name} is running")),
            Users::Flatpak(id) => running.flatpak(id).then(|| "App is running".into()),
            Users::Snap(name) => running.snap(name).then(|| "App is running".into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanItem {
    pub id: String,
    pub group: Group,
    pub label: String,
    pub size: Size,
    pub default_selected: bool,
    /// What cleaning costs, for items that are not ticked by default.
    pub cost: Option<String>,
    /// Why the item cannot be cleaned now.
    pub blocked: Option<String>,
    action: Action,
    users: Users,
}

impl CleanItem {
    #[cfg(test)]
    pub(crate) fn test_cache(id: &str, size: Size) -> Self {
        Self {
            id: id.into(),
            group: Group::Developer,
            label: id.into(),
            size,
            default_selected: false,
            cost: None,
            blocked: None,
            action: Action::Folders(Vec::new()),
            users: Users::Programs(Vec::new()),
        }
    }

    pub fn trash_count(&self) -> Option<usize> {
        match &self.action {
            Action::Trash(set) => Some(set.count()),
            _ => None,
        }
    }

    pub fn location_label(&self) -> Option<String> {
        if let Action::Folders(folders) = &self.action {
            if folders.len() > 1 {
                return Some(format!("{} folders", folders.len()));
            }
        }
        self.location().map(|p| p.display().to_string())
    }

    pub fn requires_auth(&self) -> bool {
        matches!(&self.action, Action::Native(native, _) if native.requires_auth())
    }

    /// The folder to show, or their common parent.
    pub fn location(&self) -> Option<PathBuf> {
        match &self.action {
            Action::Folders(folders) => {
                let mut common = folders.first()?.path.clone();
                while !folders
                    .iter()
                    .all(|folder| folder.path.starts_with(&common))
                {
                    common.pop();
                }
                Some(common)
            }
            Action::Trash(set) => Some(set.path.clone()),
            Action::Native(Native::Journal(_), _) => Some("/var/log/journal".into()),
            Action::Native(Native::AptDownloads(_), _) => Some("/var/cache/apt/archives".into()),
            Action::Native(_, folders) => folders.first().map(|f| f.path.clone()),
        }
    }
}

pub enum ScanUpdate {
    Item(Box<CleanItem>),
    Report(Report),
    Failed(String),
    Warning(String),
}

enum Candidate {
    Rule(&'static Rule),
    App {
        id: String,
        label: String,
        folders: Vec<PathBuf>,
        users: Users,
    },
    Trash,
    Native(Native),
    Unknown(PathBuf),
}

/// Finds and measures everything on the list. `names` maps `flatpak:<id>` and
/// `snap:<name>` to the names the app list shows.
pub fn scan(
    names: &HashMap<String, String>,
    cancel: &AtomicBool,
    emit: &(dyn Fn(ScanUpdate) + Sync),
) {
    let bases = match Bases::current() {
        Ok(bases) => bases,
        Err(error) => return emit(ScanUpdate::Failed(error.to_string())),
    };
    let running = Running::now();
    if running.is_err() {
        emit(ScanUpdate::Warning(
            "Process inspection incomplete. App caches are unavailable.".into(),
        ));
    }
    let candidates = candidates(&bases, names);
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .min(MAX_WORKERS);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while !cancel.load(Ordering::Relaxed) {
                    let Some(candidate) = candidates.get(next.fetch_add(1, Ordering::Relaxed))
                    else {
                        return;
                    };
                    let found = match candidate {
                        Candidate::Unknown(path) => {
                            report::measure_unknown(path.clone(), cancel).map(ScanUpdate::Report)
                        }
                        other => inspect(other, &bases, &running, cancel, &|message| {
                            emit(ScanUpdate::Warning(message))
                        })
                        .map(|item| ScanUpdate::Item(Box::new(item))),
                    };
                    // A cancelled measurement is incomplete.
                    if let Some(found) = found.filter(|_| !cancel.load(Ordering::Relaxed)) {
                        emit(found);
                    }
                }
            });
        }
    });
}

pub async fn unused_runtimes() -> Option<ScanUpdate> {
    let bases = Bases::current().ok()?;
    if !bases.data.join("flatpak/runtime").is_dir() || !Path::new("/usr/bin/flatpak").is_file() {
        return None;
    }
    let refs = match flatpak::unused().await {
        Ok(refs) if !refs.is_empty() => refs,
        Ok(_) => return None,
        Err(_) => {
            return Some(ScanUpdate::Warning(
                "Unused runtimes could not be verified with libflatpak.".into(),
            ))
        }
    };
    inspect(
        &Candidate::Native(Native::FlatpakRuntimes(refs)),
        &bases,
        &Ok(Running::default()),
        &AtomicBool::new(false),
        &|_| {},
    )
    .map(|i| ScanUpdate::Item(Box::new(i)))
}

fn candidates(bases: &Bases, names: &HashMap<String, String>) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = rules::all().iter().map(Candidate::Rule).collect();
    found.extend(app_caches(bases, names));
    // Keep the complete model directory visible as report-only, even though
    // the catalog now reaches into its interrupted downloads.
    if let Some(cache) = bases.root(rules::Base::Cache) {
        let hub = cache.join("huggingface");
        if rules::is_real_folder(&hub) {
            found.push(Candidate::Unknown(hub));
        }
    }
    found.push(Candidate::Trash);
    for native in [Native::Journal([0; 32]), Native::AptDownloads([0; 32])] {
        found.push(Candidate::Native(native));
    }
    found.extend(
        report::unknown_caches(bases)
            .into_iter()
            .map(Candidate::Unknown),
    );
    found
}

/// Only installed apps with reviewed, product-specific cache locations qualify.
/// A sandbox's cache root itself is never a deletion target.
fn app_caches(bases: &Bases, names: &HashMap<String, String>) -> Vec<Candidate> {
    let mut found = Vec::new();
    for (source, app, root, profile) in [
        (
            "flatpak",
            "org.mozilla.firefox",
            ".var/app/org.mozilla.firefox/cache",
            "mozilla/firefox",
        ),
        (
            "flatpak",
            "app.zen_browser.zen",
            ".var/app/app.zen_browser.zen/cache",
            "zen",
        ),
        (
            "snap",
            "firefox",
            "snap/firefox/common/.cache",
            "mozilla/firefox",
        ),
        (
            "snap",
            "thunderbird",
            "snap/thunderbird/common/.cache",
            "thunderbird",
        ),
    ] {
        let id = format!("{source}:{app}");
        let Some(label) = names.get(&id) else {
            continue;
        };
        let parent = bases.home.join(root).join(profile);
        let folders: Vec<_> = named_folders(&parent)
            .into_iter()
            .map(|(_, dir)| dir.join("cache2"))
            .filter(|path| rules::is_real_folder(path))
            .collect();
        if !folders.is_empty() {
            found.push(Candidate::App {
                id,
                label: format!("{label} web cache"),
                folders,
                users: if source == "snap" {
                    Users::Snap(app.into())
                } else {
                    Users::Flatpak(app.into())
                },
            });
        }
    }
    found
}

fn named_folders(parent: &Path) -> Vec<(String, PathBuf)> {
    if !rules::is_real_folder(parent) {
        return Vec::new();
    }
    std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .take(2000)
        .filter_map(Result::ok)
        .filter(|entry| rules::is_real_folder(&entry.path()))
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect()
}

fn inspect(
    candidate: &Candidate,
    bases: &Bases,
    running: &Result<Running>,
    cancel: &AtomicBool,
    warn: &dyn Fn(String),
) -> Option<CleanItem> {
    let mut item = match candidate {
        Candidate::Rule(rule) => {
            let paths: Vec<PathBuf> = rule
                .places
                .iter()
                .flat_map(|place| rules::expand(place, bases))
                .collect();
            let (folders, bytes) =
                review_all(paths, &rule.keep, rule.selection, bases, cancel, warn)?;
            let (action, size) = match &rule.command {
                None => (Action::Folders(folders), Size::Bytes(bytes)),
                Some(command) => {
                    let tool = native::tool(command).or_else(|| {
                        warn(format!(
                            "{} skipped. A verified {} executable is required.",
                            rule.label, command[0]
                        ));
                        None
                    })?;

                    (Action::Native(tool, folders), Size::UpTo(bytes))
                }
            };
            CleanItem {
                id: format!("rule:{}", rule.id),
                group: rule.group,
                label: rule.label.clone(),
                size,
                default_selected: rule.default,
                cost: (!rule.default).then(|| rule.cost.clone()),
                blocked: None,
                action,
                users: Users::Programs(rule.processes.clone()),
            }
        }
        Candidate::App {
            id,
            label,
            folders,
            users,
        } => {
            let (folders, bytes) = review_all(
                folders.clone(),
                &[],
                Some(selection::Selection::Gecko),
                bases,
                cancel,
                warn,
            )?;
            CleanItem {
                id: id.clone(),
                group: Group::Apps,
                label: label.clone(),
                size: Size::Bytes(bytes),
                default_selected: false,
                cost: Some("Web content may need to download again".into()),
                blocked: None,
                action: Action::Folders(folders),
                users: users.clone(),
            }
        }
        Candidate::Trash => {
            let (set, bytes) = trash::review(bases, cancel)
                .map_err(|e| warn(format!("Trash skipped: {e}")))
                .ok()??;
            system_item(
                "trash",
                "Trash",
                "Files in Trash cannot be restored",
                Size::Bytes(bytes),
                Action::Trash(set),
            )
        }
        Candidate::Native(native) => {
            let (id, label, cost, size) = match native {
                Native::Journal(_) => (
                    "journal",
                    "System logs older than 2 weeks",
                    "Old system logs are lost",
                    Size::UpTo(native::journal_bytes()),
                ),
                Native::AptDownloads(_) => (
                    "apt-downloads",
                    "APT downloads",
                    "Removes cached installers and partial downloads. Installed apps stay. Reinstalling may need another download.",
                    Size::UpTo(native::apt_bytes()),
                ),
                Native::FlatpakRuntimes(_) => (
                    "flatpak-runtimes",
                    "Unused Flatpak runtimes",
                    "Downloaded again when needed",
                    Size::Unknown,
                ),
                Native::Tool(..) => return None,
            };
            let mut item = system_item(
                id,
                label,
                cost,
                size,
                Action::Native(
                    native
                        .review()
                        .map_err(|e| warn(format!("{label} skipped: {e}")))
                        .ok()?,
                    Vec::new(),
                ),
            );
            if let Native::FlatpakRuntimes(refs) = native {
                item.cost = Some(
                    refs.iter()
                        .map(|(name, _)| &name[8..])
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            item
        }
        Candidate::Unknown(_) => return None,
    };
    if item.size != Size::Unknown && item.size.rank() < MIN_BYTES {
        return None;
    }
    item.blocked = item.users.blocked(running);
    Some(item)
}

fn system_item(id: &str, label: &str, cost: &str, size: Size, action: Action) -> CleanItem {
    CleanItem {
        id: id.into(),
        group: Group::System,
        label: label.into(),
        size,
        default_selected: matches!(&action, Action::Trash(_)),
        cost: Some(cost.into()),
        blocked: None,
        action,
        users: Users::Programs(Vec::new()),
    }
}

/// Folders that cannot be verified are left out rather than shown.
fn review_all(
    paths: Vec<PathBuf>,
    keep: &[String],
    selection: Option<selection::Selection>,
    bases: &Bases,
    cancel: &AtomicBool,
    warn: &dyn Fn(String),
) -> Option<(Vec<Folder>, u64)> {
    let (folders, sizes): (Vec<Folder>, Vec<u64>) = paths
        .into_iter()
        .filter_map(|path| {
            match selection {
                Some(selection) => selection.review(path.clone(), bases, cancel),
                None => folder::review(path.clone(), keep, bases, cancel),
            }
            .map_err(|error| warn(format!("Skipped {}: {error}", path.display())))
            .ok()
        })
        .filter(|(_, bytes)| *bytes > 0)
        .unzip();
    (!folders.is_empty()).then(|| (folders, sizes.iter().sum()))
}

/// The items the user is asked to confirm. Apply uses this stored copy only.
#[derive(Debug, Clone)]
pub struct CleanPlan {
    pub plan_id: String,
    pub items: Vec<CleanItem>,
    /// `label: reason` for choices that cannot be cleaned right now.
    pub skipped: Vec<String>,
}

impl Plan for CleanPlan {
    fn plan_id(&self) -> &str {
        &self.plan_id
    }
}

impl CleanPlan {
    /// Leaves out items whose app started since the scan.
    pub fn prepare(chosen: Vec<CleanItem>) -> Self {
        let running = Running::now();
        let mut items = Vec::new();
        let mut skipped = Vec::new();
        for item in chosen {
            if let Some(reason) = &item.blocked {
                skipped.push(format!("{}: {reason}", item.label));
                continue;
            }
            match item.users.blocked(&running) {
                Some(reason) => skipped.push(format!("{}: {reason}", item.label)),
                None => items.push(item),
            }
        }
        // Password prompts come last, after the work that needs none.
        items.sort_by_key(CleanItem::requires_auth);
        Self {
            plan_id: crate::domain::operations::new_plan_id(),
            items,
            skipped,
        }
    }

    /// Known bytes, and whether some items cannot say how much they free.
    pub fn size(&self) -> (u64, bool) {
        total(self.items.iter())
    }
}

pub fn total<'a>(items: impl Iterator<Item = &'a CleanItem>) -> (u64, bool) {
    items.fold((0, false), |(bytes, partial), item| {
        (
            bytes + item.size.known(),
            partial || !matches!(item.size, Size::Bytes(_)),
        )
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanResult {
    pub freed: u64,
    /// `label: reason` for everything that was not fully cleaned.
    pub problems: Vec<String>,
}

pub async fn apply(plan: CleanPlan, on_item: &(dyn Fn(usize) + Send + Sync)) -> CleanResult {
    match Bases::current() {
        Ok(bases) => apply_in(plan, &bases, on_item).await,
        Err(error) => CleanResult {
            freed: 0,
            problems: vec![error.to_string()],
        },
    }
}

async fn apply_in(
    plan: CleanPlan,
    bases: &Bases,
    on_item: &(dyn Fn(usize) + Send + Sync),
) -> CleanResult {
    let mut result = CleanResult::default();
    for (index, item) in plan.items.into_iter().enumerate() {
        on_item(index);
        let label = item.label.clone();
        if let Some(reason) = item.users.blocked(&Running::now()) {
            result.problems.push(format!("{label}: {reason}"));
            continue;
        }
        let (freed, outcome) = clean(item, bases).await;
        result.freed += freed;
        if let Err(error) = outcome {
            result.problems.push(format!("{label}: {error:#}"));
        }
    }
    result
}

/// Cap the observed free-space change by the measured removal. Open files,
/// shared blocks and concurrent writes can reduce the amount visible to statvfs.
fn free(path: &Path) -> Option<u64> {
    let stats = rustix::fs::statvfs(path).ok()?;
    Some(stats.f_bfree.saturating_mul(stats.f_frsize))
}

async fn clean(item: CleanItem, bases: &Bases) -> (u64, Result<()>) {
    let location = item.location().unwrap_or_else(|| bases.home.clone());
    let before = free(&location);
    let result = clean_inner(item, bases).await;
    let delta = before
        .zip(free(&location))
        .map_or(0, |(a, b)| b.saturating_sub(a));
    match result {
        Ok(bytes) => (bytes.min(delta), Ok(())),
        Err(error) => (0, Err(error)),
    }
}

async fn clean_inner(item: CleanItem, bases: &Bases) -> Result<u64> {
    let bases = bases.clone();
    let downloads = item.id == "rule:hf-incomplete";
    let running = item.users;
    match item.action {
        Action::Native(native, folders) => {
            if matches!(native, Native::AptDownloads(_) | Native::Journal(_))
                && native_bytes(&native, &folders) != item.size.rank()
            {
                anyhow::bail!("System storage changed. Scan again.");
            }
            let (folders, before) = tokio::task::spawn_blocking({
                let native = native.clone();
                move || -> Result<_> {
                    for folder in &folders {
                        let root = folder.checked(&bases)?;
                        let mut current = root.children(&[])?;
                        current.sort();
                        anyhow::ensure!(
                            current == folder.snapshot.names(),
                            "Tool cache changed. Scan again."
                        );
                    }
                    let bytes = native_bytes(&native, &folders);
                    Ok((folders, bytes))
                }
            })
            .await??;
            if let Some(reason) = running.blocked(&Running::now()) {
                anyhow::bail!("{reason}");
            }
            native::run(&native, folders.first().map(|f| f.path.as_path())).await?;
            if matches!(native, Native::FlatpakRuntimes(_)) {
                // The caller caps this by the observed filesystem delta.
                return Ok(u64::MAX);
            }
            let after =
                tokio::task::spawn_blocking(move || native_bytes(&native, &folders)).await?;
            Ok(before.saturating_sub(after))
        }
        action => {
            tokio::task::spawn_blocking(move || -> Result<u64> {
                match action {
                    Action::Folders(folders) => {
                        let mut bytes = 0;
                        for folder in &folders {
                            folder.checked(&bases)?;
                        }
                        for folder in folders {
                            if let Some(reason) = running.blocked(&Running::now()) {
                                anyhow::bail!("{reason}");
                            }
                            let mut locks = Vec::new();
                            if downloads {
                                for name in folder.snapshot.names() {
                                    locks.push(selection::download_lock(
                                        &folder.path,
                                        &name.to_string_lossy(),
                                    )?);
                                }
                            }
                            folder::clear(&folder, &bases)?;
                            drop(locks);
                            bytes += folder.snapshot.bytes();
                        }
                        Ok(bytes)
                    }
                    Action::Trash(set) => {
                        trash::empty(&set, &bases)?;
                        Ok(item.size.known())
                    }
                    _ => anyhow::bail!("Unexpected cleanup action"),
                }
            })
            .await?
        }
    }
}

fn native_bytes(native: &Native, folders: &[Folder]) -> u64 {
    match native {
        Native::Journal(_) => native::journal_bytes(),
        Native::AptDownloads(_) => native::apt_bytes(),
        Native::Tool(..) => folder::measure(
            folders.iter().map(|f| f.path.as_path()),
            &AtomicBool::new(false),
        ),
        Native::FlatpakRuntimes(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, bases: &Bases, paths: &[PathBuf], programs: &[&str]) -> CleanItem {
        let (folders, bytes) = review_all(
            paths.to_vec(),
            &[],
            None,
            bases,
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap();
        CleanItem {
            id: id.into(),
            group: Group::Apps,
            label: id.into(),
            size: Size::Bytes(bytes),
            default_selected: true,
            cost: None,
            blocked: None,
            action: Action::Folders(folders),
            users: Users::Programs(programs.iter().map(|name| name.to_string()).collect()),
        }
    }

    #[test]
    fn trash_starts_selected_and_counts_only_reviewed_entries() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let trash = bases.data.join("Trash");
        std::fs::create_dir_all(trash.join("files")).unwrap();
        std::fs::create_dir_all(trash.join("info")).unwrap();
        std::fs::write(trash.join("files/one"), vec![1; 2 * 1024 * 1024]).unwrap();
        let item = inspect(
            &Candidate::Trash,
            &bases,
            &Ok(Running::default()),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap();
        std::fs::write(trash.join("files/later"), b"later").unwrap();
        assert!(item.default_selected);
        assert_eq!(item.trash_count(), Some(1));
        assert!(item.cost.is_some());
    }

    fn cache(bases: &Bases, name: &str) -> PathBuf {
        let path = bases.cache.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("blob"), vec![1; 50_000]).unwrap();
        path
    }

    #[tokio::test]
    async fn apply_cleans_planned_items_and_reports_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let (first, second, third) = (
            cache(&bases, "first"),
            cache(&bases, "second"),
            cache(&bases, "third"),
        );
        // This test process itself is the running program.
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_str().unwrap();
        let mut changed = item("changed", &bases, std::slice::from_ref(&second), &[]);
        std::fs::rename(&second, bases.cache.join("moved")).unwrap();
        cache(&bases, "second");
        changed.size = Size::Bytes(60_000);
        let plan = CleanPlan {
            plan_id: "plan".into(),
            items: vec![
                item("good", &bases, std::slice::from_ref(&first), &[]),
                changed,
                item("busy", &bases, std::slice::from_ref(&third), &[own]),
            ],
            skipped: Vec::new(),
        };
        let steps = std::sync::Mutex::new(Vec::new());
        let result = apply_in(plan, &bases, &|index| steps.lock().unwrap().push(index)).await;

        assert!(!first.join("blob").exists());
        assert!(second.join("blob").exists() && third.join("blob").exists());
        assert!(first.is_dir());
        assert!(result.freed <= 65536);
        assert_eq!(*steps.lock().unwrap(), [0, 1, 2]);
        assert_eq!(result.problems.len(), 2, "{:?}", result.problems);
        assert!(result.problems[0].contains("changed since the scan"));
        assert!(result.problems[1].contains("is running"));
    }

    #[test]
    fn a_plan_leaves_out_apps_that_started_after_the_scan() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let path = cache(&bases, "tool");
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_str().unwrap();
        let plan = CleanPlan::prepare(vec![
            item("busy", &bases, std::slice::from_ref(&path), &[own]),
            item("idle", &bases, std::slice::from_ref(&path), &[]),
        ]);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].id, "idle");
        assert_eq!(plan.skipped.len(), 1);
    }

    #[test]
    fn sandboxed_app_caches_require_inventory_and_exact_cache_paths() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let root = bases.home.join(".var/app/org.mozilla.firefox/cache");
        for name in [
            "Saved work",
            "a/b/c/IndexedDB",
            "mozilla/firefox/profile/cache2/doomed/a/b/c/IndexedDB",
        ] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("blob"), vec![1; 2 * 1024 * 1024]).unwrap();
        }
        let cache = root.join("mozilla/firefox/profile/cache2");
        std::fs::create_dir(cache.join("entries")).unwrap();
        std::fs::write(
            cache.join("entries").join("A".repeat(40)),
            vec![1; 2 * 1024 * 1024],
        )
        .unwrap();
        assert!(app_caches(&bases, &HashMap::new()).is_empty());
        let names = HashMap::from([(
            "flatpak:org.mozilla.firefox".to_owned(),
            "Firefox".to_owned(),
        )]);
        let candidates = app_caches(&bases, &names);
        let item = inspect(
            &candidates[0],
            &bases,
            &Ok(Running::default()),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap();
        assert!(!item.default_selected);
        assert_eq!(
            item.location(),
            Some(root.join("mozilla/firefox/profile/cache2"))
        );
        let Action::Folders(folders) = item.action else {
            panic!("expected folders")
        };
        folder::clear(&folders[0], &bases).unwrap();
        assert!(cache.join("doomed/a/b/c/IndexedDB/blob").exists());
        assert!(!cache.join("entries").exists());
    }

    #[test]
    fn unreadable_process_lists_block_only_items_with_users() {
        let unknown: Result<Running> = Err(anyhow::anyhow!("no"));
        assert!(Users::Programs(vec!["x".into()])
            .blocked(&unknown)
            .is_some());
        assert!(Users::Flatpak("x".into()).blocked(&unknown).is_some());
        assert!(Users::Programs(Vec::new()).blocked(&unknown).is_none());
    }

    /// Read-only: prints what a scan of this machine finds.
    #[test]
    #[ignore = "reads the real HOME"]
    fn live_scan() {
        let started = std::time::Instant::now();
        scan(&HashMap::new(), &AtomicBool::new(false), &|update| {
            let at = started.elapsed().as_millis();
            match update {
                ScanUpdate::Item(item) => println!(
                    "{at:>6}ms {:?} {} {:?} {:?} {:?}",
                    item.group,
                    item.label,
                    item.size,
                    item.blocked,
                    item.location()
                ),
                ScanUpdate::Report(report) => println!("{at:>6}ms report {report:?}"),
                ScanUpdate::Warning(message) => println!("warning: {message}"),
                ScanUpdate::Failed(message) => println!("failed: {message}"),
            }
        });
        println!("scan took {:?}", started.elapsed());
    }
}
