//! System cleaning from a fixed, reviewed list. A scan measures known caches
//! and system storage, a plan holds the items the user confirmed, and apply
//! rechecks each one before deleting it permanently.

mod folder;
mod native;
mod processes;
mod report;
mod rules;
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

pub use native::Native;
pub use report::{tools as tool_reports, Report};
pub use trash::TrashSet;

/// Smaller finds are noise next to the space people clean for.
const MIN_BYTES: u64 = 1024 * 1024;
const MAX_WORKERS: usize = 8;

/// Names in a sandboxed app's cache folder that may hold more than a cache:
/// edit history, credentials, models, environments, offline or site data.
const KEEP_IN_APP_CACHES: &[&str] = &[
    "applications",
    "bazel",
    "cabal",
    "CacheStorage",
    "checkpoints",
    "Cookies",
    "corepack",
    "coursier",
    "Cypress",
    "deno",
    "evolution",
    "Extensions",
    "gnome-boxes",
    "Google",
    "History",
    "huggingface",
    "IndexedDB",
    "JetBrains",
    "Local Storage",
    "LocalHistory",
    "Login Data",
    "lutris",
    "models",
    "ms-playwright",
    "pdm",
    "pipx",
    "pnpm",
    "pre-commit",
    "Preferences",
    "puppeteer",
    "pypoetry",
    "Service Worker",
    "Session Storage",
    "Sessions",
    "spotify",
    "torch",
    "tracker3",
    "unattended",
    "uv",
    "virtualenvs",
    "whisper",
    "winetricks",
    "yarn",
];
/// How deep those names are looked for; the whole top folder then stays.
const KEEP_DEPTH: usize = 3;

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
    Native(Native, Vec<PathBuf>),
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
            Action::Native(Native::Journal, _) => Some("/var/log/journal".into()),
            Action::Native(Native::AptDownloads, _) => Some("/var/cache/apt/archives".into()),
            Action::Native(_, folders) => folders.first().cloned(),
        }
    }
}

pub enum ScanUpdate {
    Item(Box<CleanItem>),
    Report(Report),
    Failed(String),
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
                        other => inspect(other, &bases, &running, cancel)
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

fn candidates(bases: &Bases, names: &HashMap<String, String>) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = rules::all().iter().map(Candidate::Rule).collect();
    found.extend(app_caches(bases, names));
    found.push(Candidate::Trash);
    found.push(Candidate::Native(Native::Journal));
    found.push(Candidate::Native(Native::AptDownloads));
    if native::has_user_flatpak_runtimes(bases) {
        found.push(Candidate::Native(Native::FlatpakRuntimes));
    }
    found.extend(
        report::unknown_caches(bases)
            .into_iter()
            .map(Candidate::Unknown),
    );
    found
}

/// Flatpak and Snap give every app its own cache folder at a fixed place.
fn app_caches(bases: &Bases, names: &HashMap<String, String>) -> Vec<Candidate> {
    let mut found = Vec::new();
    for (id, folder) in named_folders(&bases.home.join(".var/app")) {
        let cache = folder.join("cache");
        if rules::is_real_folder(&cache) {
            let id = format!("flatpak:{id}");
            found.push(app_cache(id, vec![cache], names, Users::Flatpak));
        }
    }
    for (name, folder) in named_folders(&bases.home.join("snap")) {
        let caches: Vec<PathBuf> = named_folders(&folder)
            .into_iter()
            .filter(|(revision, _)| {
                revision == "common"
                    || revision
                        .strip_prefix('x')
                        .unwrap_or(revision)
                        .parse::<u32>()
                        .is_ok()
            })
            .map(|(_, folder)| folder.join(".cache"))
            .filter(|cache| rules::is_real_folder(cache))
            .collect();
        if !caches.is_empty() {
            found.push(app_cache(
                format!("snap:{name}"),
                caches,
                names,
                Users::Snap,
            ));
        }
    }
    found
}

fn app_cache(
    id: String,
    folders: Vec<PathBuf>,
    names: &HashMap<String, String>,
    users: fn(String) -> Users,
) -> Candidate {
    let app = id.split_once(':').map_or("", |(_, app)| app).to_string();
    Candidate::App {
        label: names.get(&id).cloned().unwrap_or_else(|| app.clone()),
        id,
        folders,
        users: users(app),
    }
}

fn named_folders(parent: &Path) -> Vec<(String, PathBuf)> {
    if !rules::is_real_folder(parent) {
        return Vec::new();
    }
    std::fs::read_dir(parent)
        .into_iter()
        .flatten()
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
) -> Option<CleanItem> {
    let mut item = match candidate {
        Candidate::Rule(rule) => {
            let paths: Vec<PathBuf> = rule
                .places
                .iter()
                .flat_map(|place| rules::expand(place, bases))
                .collect();
            let (folders, bytes) = review_all(paths, &rule.keep, bases, cancel)?;
            let (action, size) = match &rule.command {
                None => (Action::Folders(folders), Size::Bytes(bytes)),
                Some(command) => {
                    if !native::tool_available(command) {
                        return None;
                    }
                    let paths = folders.into_iter().map(|folder| folder.path).collect();
                    (
                        Action::Native(Native::Tool(command.clone()), paths),
                        Size::UpTo(bytes),
                    )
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
            let keep = kept_in_app_caches(folders);
            let (folders, bytes) = review_all(folders.clone(), &keep, bases, cancel)?;
            CleanItem {
                id: id.clone(),
                group: Group::Apps,
                label: label.clone(),
                size: Size::Bytes(bytes),
                default_selected: false,
                cost: Some("The app rebuilds its cache".into()),
                blocked: None,
                action: Action::Folders(folders),
                users: users.clone(),
            }
        }
        Candidate::Trash => {
            let (set, bytes) = trash::review(bases, cancel).ok()??;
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
                Native::Journal => (
                    "journal",
                    "System logs older than 2 weeks",
                    "Old system logs are lost",
                    Size::Bytes(native::journal_bytes()),
                ),
                Native::AptDownloads => (
                    "apt-downloads",
                    "APT downloads",
                    "Downloaded again when needed",
                    Size::Bytes(native::apt_bytes()),
                ),
                Native::FlatpakRuntimes => (
                    "flatpak-runtimes",
                    "Unused Flatpak runtimes",
                    "Downloaded again when needed",
                    Size::Unknown,
                ),
                Native::Tool(_) => return None,
            };
            system_item(
                id,
                label,
                cost,
                size,
                Action::Native(native.clone(), Vec::new()),
            )
        }
        Candidate::Unknown(_) => return None,
    };
    if item.size != Size::Unknown && item.size.rank() < MIN_BYTES {
        return None;
    }
    item.blocked = item.users.blocked(running);
    Some(item)
}

/// The kept names plus every direct child that has one of them inside.
fn kept_in_app_caches(folders: &[PathBuf]) -> Vec<String> {
    let mut keep: Vec<String> = KEEP_IN_APP_CACHES.iter().map(|s| s.to_string()).collect();
    for folder in folders {
        for entry in walkdir::WalkDir::new(folder)
            .min_depth(1)
            .max_depth(KEEP_DEPTH)
            .follow_links(false)
            .same_file_system(true)
            .into_iter()
            .filter_map(Result::ok)
        {
            let name = entry.file_name().to_string_lossy();
            if !KEEP_IN_APP_CACHES
                .iter()
                .any(|kept| name.eq_ignore_ascii_case(kept))
            {
                continue;
            }
            let top = entry
                .path()
                .strip_prefix(folder)
                .ok()
                .and_then(|path| path.iter().next())
                .and_then(|top| top.to_str());
            if let Some(top) = top.filter(|top| !keep.iter().any(|kept| kept == top)) {
                keep.push(top.to_string());
            }
        }
    }
    keep
}

fn system_item(id: &str, label: &str, cost: &str, size: Size, action: Action) -> CleanItem {
    CleanItem {
        id: id.into(),
        group: Group::System,
        label: label.into(),
        size,
        default_selected: false,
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
    bases: &Bases,
    cancel: &AtomicBool,
) -> Option<(Vec<Folder>, u64)> {
    let (folders, sizes): (Vec<Folder>, Vec<u64>) = paths
        .into_iter()
        .filter_map(|path| folder::review(path, keep, bases, cancel).ok())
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

/// Cleans one item and measures what it freed, even when it partly failed.
async fn clean(item: CleanItem, bases: &Bases) -> (u64, Result<()>) {
    let reviewed = item.size.known();
    if let Action::Native(native, folders) = &item.action {
        let measure = |native: Native, folders: Vec<PathBuf>, home: PathBuf| async move {
            tokio::task::spawn_blocking(move || native_bytes(&native, &folders, &home))
                .await
                .unwrap_or(0)
        };
        let before = measure(native.clone(), folders.clone(), bases.home.clone()).await;
        let outcome = native::run(native).await;
        let after = measure(native.clone(), folders.clone(), bases.home.clone()).await;
        return (before.saturating_sub(after), outcome);
    }
    let bases = bases.clone();
    tokio::task::spawn_blocking(move || {
        let idle = AtomicBool::new(false);
        match &item.action {
            Action::Folders(folders) => {
                let mut outcome = Ok(());
                for folder in folders {
                    if let Err(error) = folder::clear(folder, &bases) {
                        outcome = Err(error);
                    }
                }
                if outcome.is_ok() {
                    return (reviewed, outcome);
                }
                let left: u64 = folders
                    .iter()
                    .filter_map(|folder| {
                        folder::review(folder.path.clone(), &folder.keep, &bases, &idle).ok()
                    })
                    .map(|(_, bytes)| bytes)
                    .sum();
                (reviewed.saturating_sub(left), outcome)
            }
            Action::Trash(set) => {
                let outcome = trash::empty(set, &bases);
                if outcome.is_ok() {
                    return (reviewed, outcome);
                }
                let left = trash::review(&bases, &idle)
                    .ok()
                    .flatten()
                    .map_or(reviewed, |(_, bytes)| bytes);
                (reviewed.saturating_sub(left), outcome)
            }
            Action::Native(..) => (0, Ok(())),
        }
    })
    .await
    .unwrap_or_else(|_| (0, Err(anyhow::anyhow!("Cleaning stopped unexpectedly"))))
}

/// Used space before and after a tool ran; only the difference is meaningful.
fn native_bytes(native: &Native, folders: &[PathBuf], home: &Path) -> u64 {
    match native {
        Native::Journal => native::journal_bytes(),
        Native::AptDownloads => native::apt_bytes(),
        Native::Tool(_) => folder::measure(
            folders.iter().map(PathBuf::as_path),
            &AtomicBool::new(false),
        ),
        Native::FlatpakRuntimes => {
            crate::domain::disk_usage::walker::filesystem_usage(
                home,
                &crate::domain::disk_usage::mounts::read_mounts(),
            )
            .used
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, bases: &Bases, paths: &[PathBuf], programs: &[&str]) -> CleanItem {
        let (folders, bytes) =
            review_all(paths.to_vec(), &[], bases, &AtomicBool::new(false)).unwrap();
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
        assert!(result.freed >= 50_000);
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
    fn sandboxed_app_caches_keep_their_protected_children() {
        let home = tempfile::tempdir().unwrap();
        let bases = Bases::under(home.path());
        let app = home.path().join(".var/app/com.example.Music/cache");
        for name in ["http", "spotify", "ide/JetBrains/idea"] {
            std::fs::create_dir_all(app.join(name)).unwrap();
            std::fs::write(app.join(name).join("x"), vec![1; 2 * 1024 * 1024]).unwrap();
        }
        std::fs::create_dir_all(home.path().join("snap/tool/12/.cache")).unwrap();
        std::fs::create_dir_all(home.path().join("snap/tool/notes/.cache")).unwrap();
        std::os::unix::fs::symlink("12", home.path().join("snap/tool/current")).unwrap();
        let names = HashMap::from([("flatpak:com.example.Music".to_string(), "Music".to_string())]);
        let found = app_caches(&bases, &names);
        assert_eq!(found.len(), 2);
        let Candidate::App { folders, .. } = &found[1] else {
            panic!("expected the snap")
        };
        assert_eq!(folders, &[home.path().join("snap/tool/12/.cache")]);
        let item = inspect(
            &found[0],
            &bases,
            &Ok(Running::default()),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            (item.label.as_str(), item.default_selected),
            ("Music", false)
        );
        let Action::Folders(folders) = &item.action else {
            panic!("expected folders")
        };
        folder::clear(&folders[0], &bases).unwrap();
        assert!(!app.join("http").exists() && app.join("spotify/x").exists());
        assert!(app.join("ide/JetBrains/idea/x").exists());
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
                ScanUpdate::Failed(message) => println!("failed: {message}"),
            }
        });
        println!("scan took {:?}", started.elapsed());
    }
}
