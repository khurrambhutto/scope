use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::fs::{self, DirEntry};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::classify::{classify_dir, DiskCategory, XdgDirs};
use super::mounts::{device_is_rotational, mount_for, read_mounts, MountEntry, MountTable};
use super::tree::{Builder, DiskNode, DiskTree, NodeId, NodeKind};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsUsage {
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub home: PathBuf,
    pub include_system: bool,
    pub snapshot_depth: usize,
    pub snapshot_interval: Duration,
    pub threads: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ScanProgress {
    pub tree: Arc<DiskTree>,
    pub totals: Vec<(DiskCategory, u64)>,
    pub usage: FsUsage,
    pub complete: bool,
    pub unreadable_dirs: u64,
    pub entries_seen: u64,
}

#[derive(Clone, Copy, Debug)]
struct Tuning {
    large_file_min: u64,
    max_large_files: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            large_file_min: 32 * 1024 * 1024,
            max_large_files: 12,
        }
    }
}

const SYSTEM_SKIP: [&str; 4] = ["/proc", "/sys", "/dev", "/run"];
const SEEN_SHARDS: usize = 64;
const MAX_THREADS: usize = 16;
const ROTATIONAL_THREADS: usize = 2;
const WORKER_STACK_BYTES: usize = 4 * 1024 * 1024;
const BLOCK_BYTES: u64 = 512;

pub fn scan(
    options: &ScanOptions,
    cancel: &AtomicBool,
    on_progress: impl FnMut(ScanProgress) + Send,
) {
    run(options, cancel, Tuning::default(), on_progress);
}

pub fn filesystem_usage(home: &Path, mounts: &[MountEntry]) -> FsUsage {
    let mut usage = statvfs_usage(home).unwrap_or_default();
    let home_source = mount_for(mounts, home).map(|m| m.source.as_str());
    let root_source = mount_for(mounts, Path::new("/")).map(|m| m.source.as_str());
    if matches!((home_source, root_source), (Some(h), Some(r)) if h != r) {
        if let Some(root) = statvfs_usage(Path::new("/")) {
            usage.total = usage.total.saturating_add(root.total);
            usage.used = usage.used.saturating_add(root.used);
            usage.free = usage.free.saturating_add(root.free);
        }
    }
    usage
}

fn statvfs_usage(path: &Path) -> Option<FsUsage> {
    let stat = rustix::fs::statvfs(path).ok()?;
    let unit = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Some(FsUsage {
        total: stat.f_blocks.saturating_mul(unit),
        free: stat.f_bavail.saturating_mul(unit),
        used: stat
            .f_blocks
            .saturating_sub(stat.f_bfree)
            .saturating_mul(unit),
    })
}

#[derive(Clone, Debug)]
struct Class {
    category: DiskCategory,
    rebuildable: bool,
    owner: Option<Arc<str>>,
    read_only: bool,
}

struct Ctx<'a> {
    home: PathBuf,
    xdg: XdgDirs,
    mounts: MountTable,
    cancel: &'a AtomicBool,
    tuning: Tuning,
    usage: FsUsage,
    arena: Mutex<Builder>,
    seen: SeenSet,
    entries_seen: AtomicU64,
    unreadable_dirs: AtomicU64,
}

fn run(
    options: &ScanOptions,
    cancel: &AtomicBool,
    tuning: Tuning,
    mut on_progress: impl FnMut(ScanProgress) + Send,
) {
    let mounts = read_mounts();
    let usage = filesystem_usage(&options.home, &mounts);
    let threads = thread_count(options);
    let ctx = Ctx {
        home: options.home.clone(),
        xdg: XdgDirs::current(&options.home),
        mounts: MountTable::new(mounts, &options.home),
        cancel,
        tuning,
        usage,
        arena: Mutex::new(Builder::new()),
        seen: SeenSet::new(),
        entries_seen: AtomicU64::new(0),
        unreadable_dirs: AtomicU64::new(0),
    };
    let (home_id, system_id) = ctx.create_roots(options.include_system);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(WORKER_STACK_BYTES)
        .build()
        .ok();

    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let ctx = &ctx;
        scope.spawn(move || {
            let walk = || walk_roots(ctx, home_id, system_id);
            match &pool {
                Some(pool) => pool.install(walk),
                None => walk(),
            }
            drop(done_tx);
        });
        let mut interval = options.snapshot_interval;
        while let Err(mpsc::RecvTimeoutError::Timeout) = done_rx.recv_timeout(interval) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let started = Instant::now();
            let snapshot = ctx.snapshot(options.snapshot_depth);
            if ctx.is_cancelled() {
                break;
            }
            let progress = ctx.progress(snapshot, false);
            interval = snapshot_interval(options.snapshot_interval, started.elapsed());
            if !ctx.is_cancelled() {
                on_progress(progress);
            }
        }
    });

    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let progress = ctx.progress(ctx.finish(), true);
    if !ctx.is_cancelled() {
        on_progress(progress);
    }
}

fn snapshot_interval(minimum: Duration, cost: Duration) -> Duration {
    // Allow roughly four times the snapshot cost for walking, with at most
    // one second between progress reports on a slow machine.
    minimum.max(cost.saturating_mul(4).min(Duration::from_secs(1)))
}

fn thread_count(options: &ScanOptions) -> usize {
    if let Some(threads) = options.threads {
        return threads.max(1);
    }
    if device_is_rotational(&options.home) {
        return ROTATIONAL_THREADS;
    }
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(MAX_THREADS)
}

fn walk_roots(ctx: &Ctx, home_id: NodeId, system_id: Option<NodeId>) {
    let home_class = Class {
        category: DiskCategory::Other,
        rebuildable: false,
        owner: None,
        read_only: false,
    };
    walk_dir(ctx, &ctx.home, home_id, "Home", &home_class, true);
    if let Some(system_id) = system_id {
        let system_class = Class {
            category: DiskCategory::System,
            rebuildable: false,
            owner: None,
            read_only: true,
        };
        walk_dir(
            ctx,
            Path::new("/"),
            system_id,
            "System",
            &system_class,
            true,
        );
    }
}

fn walk_dir(ctx: &Ctx, path: &Path, id: NodeId, name: &str, parent: &Class, is_root: bool) {
    if ctx.is_cancelled() {
        return;
    }
    let system = parent.read_only;
    let Ok(read) = fs::read_dir(path) else {
        let own = resolve(ctx, path, name, parent, is_root, false);
        ctx.mark_unreadable(id, &own);
        return;
    };
    let mut collected = Collected::default();
    for entry in read {
        if ctx.is_cancelled() {
            return;
        }
        if let Ok(entry) = entry {
            collected.visit(ctx, &entry, system);
        }
    }
    let own = resolve(ctx, path, name, parent, is_root, collected.has_tag);
    let child_ids = ctx.attach(id, &own, &mut collected);
    let subdirs = std::mem::take(&mut collected.subdirs);
    if subdirs.is_empty() {
        return;
    }
    let own_ref = &own;
    rayon::scope(|s| {
        for ((child_name, child_path), child_id) in subdirs.into_iter().zip(child_ids) {
            s.spawn(move |_| walk_dir(ctx, &child_path, child_id, &child_name, own_ref, false));
        }
    });
}

fn resolve(
    ctx: &Ctx,
    path: &Path,
    name: &str,
    parent: &Class,
    is_root: bool,
    has_tag: bool,
) -> Class {
    if is_root {
        return parent.clone();
    }
    let (category, rebuildable, owner) = classify_dir(
        &ctx.home,
        &ctx.xdg,
        (parent.category, parent.rebuildable),
        path,
        name,
        has_tag,
    );
    Class {
        category,
        rebuildable,
        owner: owner.map(Arc::from).or_else(|| parent.owner.clone()),
        read_only: parent.read_only,
    }
}

#[derive(Default)]
struct Collected {
    subdirs: Vec<(Arc<str>, PathBuf)>,
    local: Local,
    has_tag: bool,
}

impl Collected {
    fn visit(&mut self, ctx: &Ctx, entry: &DirEntry, system: bool) {
        ctx.entries_seen.fetch_add(1, Ordering::Relaxed);
        let Ok(file_type) = entry.file_type() else {
            return;
        };
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        if file_type.is_dir() {
            let path = entry.path();
            if ctx.skip_dir(&path, system) {
                return;
            }
            let Ok(meta) = entry.metadata() else {
                return;
            };
            if ctx.seen.insert(meta.dev(), meta.ino()) {
                self.subdirs.push((Arc::from(name.as_ref()), path));
            }
            return;
        }
        if name == "CACHEDIR.TAG" && file_type.is_file() {
            self.has_tag = true;
        }
        let Ok(meta) = entry.metadata() else {
            return;
        };
        if meta.nlink() > 1 && !ctx.seen.insert(meta.dev(), meta.ino()) {
            return;
        }
        let size = meta.blocks().saturating_mul(BLOCK_BYTES);
        self.local.add_file(&name, size, ctx.tuning);
    }
}

#[derive(Default)]
struct Local {
    large: BinaryHeap<Reverse<(u64, Arc<str>)>>,
    other_bytes: u64,
    other_count: u64,
    total: u64,
}

impl Local {
    fn add_file(&mut self, name: &str, size: u64, tuning: Tuning) {
        self.total = self.total.saturating_add(size);
        if size < tuning.large_file_min {
            self.fold(size);
            return;
        }
        self.large.push(Reverse((size, name.into())));
        if self.large.len() > tuning.max_large_files {
            if let Some(Reverse((smallest, _))) = self.large.pop() {
                self.fold(smallest);
            }
        }
    }

    fn fold(&mut self, size: u64) {
        self.other_bytes = self.other_bytes.saturating_add(size);
        self.other_count += 1;
    }

    fn take_large(&mut self) -> Vec<(u64, Arc<str>)> {
        let mut files: Vec<_> = std::mem::take(&mut self.large)
            .into_iter()
            .map(|Reverse(file)| file)
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        files
    }
}

impl Ctx<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn skip_dir(&self, path: &Path, system: bool) -> bool {
        if system && (path == self.home || SYSTEM_SKIP.iter().any(|skip| path == Path::new(skip))) {
            return true;
        }
        self.mounts.skips(path, system)
    }

    fn create_roots(&self, include_system: bool) -> (NodeId, Option<NodeId>) {
        let mut arena = lock(&self.arena);
        let home = arena.push(root_node("Home", DiskCategory::Other, false));
        arena.node_mut(0).children.push(home);
        arena.set_home(home);
        let system = include_system.then(|| {
            let system = arena.push(root_node("System", DiskCategory::System, true));
            arena.node_mut(0).children.push(system);
            arena.set_system(system);
            system
        });
        (home, system)
    }

    fn attach(&self, id: NodeId, own: &Class, collected: &mut Collected) -> Vec<NodeId> {
        // Build labels and sort large files before taking the shared arena lock.
        let large = collected.local.take_large();
        let count = collected.local.other_count;
        let other = (count > 0).then(|| {
            new_node(
                other_label(count).into(),
                id,
                NodeKind::OtherFiles { count },
                collected.local.other_bytes,
                own,
            )
        });
        let mut arena = lock(&self.arena);
        set_class(arena.node_mut(id), own);
        let child_ids: Vec<NodeId> = collected
            .subdirs
            .iter()
            .map(|(name, _)| arena.push(new_node(name.clone(), id, NodeKind::Directory, 0, own)))
            .collect();
        let mut children =
            Vec::with_capacity(child_ids.len() + large.len() + usize::from(other.is_some()));
        children.extend_from_slice(&child_ids);
        for (size, name) in large {
            children.push(arena.push(new_node(name, id, NodeKind::File, size, own)));
        }
        if let Some(other) = other {
            children.push(arena.push(other));
        }
        arena.node_mut(id).children = children;
        arena.add_bytes(id, collected.local.total);
        child_ids
    }

    fn mark_unreadable(&self, id: NodeId, own: &Class) {
        let mut arena = lock(&self.arena);
        let node = arena.node_mut(id);
        set_class(node, own);
        node.kind = NodeKind::Unreadable;
        self.unreadable_dirs.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self, depth: usize) -> DiskTree {
        let snapshot = lock(&self.arena).pruned(depth);
        snapshot.finish(&self.home)
    }

    fn finish(&self) -> DiskTree {
        let builder = std::mem::replace(&mut *lock(&self.arena), Builder::new());
        builder.finish(&self.home)
    }

    fn progress(&self, tree: DiskTree, complete: bool) -> ScanProgress {
        ScanProgress {
            totals: tree.category_totals(),
            tree: Arc::new(tree),
            usage: self.usage,
            complete,
            unreadable_dirs: self.unreadable_dirs.load(Ordering::Relaxed),
            entries_seen: self.entries_seen.load(Ordering::Relaxed),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn root_node(name: &str, category: DiskCategory, read_only: bool) -> DiskNode {
    DiskNode {
        name: name.into(),
        parent: Some(0),
        children: Vec::new(),
        bytes: 0,
        kind: NodeKind::Directory,
        category,
        rebuildable: false,
        owner: None,
        read_only,
    }
}

fn set_class(node: &mut DiskNode, class: &Class) {
    node.category = class.category;
    node.rebuildable = class.rebuildable;
    node.owner = class.owner.clone();
    node.read_only = class.read_only;
}

fn new_node(name: Arc<str>, parent: NodeId, kind: NodeKind, bytes: u64, class: &Class) -> DiskNode {
    DiskNode {
        name,
        parent: Some(parent),
        children: Vec::new(),
        bytes,
        kind,
        category: class.category,
        rebuildable: class.rebuildable,
        owner: class.owner.clone(),
        read_only: class.read_only,
    }
}

fn other_label(count: u64) -> String {
    if count == 1 {
        "1 other file".to_string()
    } else {
        format!("{count} other files")
    }
}

struct SeenSet {
    shards: Vec<Mutex<HashSet<(u64, u64)>>>,
}

impl SeenSet {
    fn new() -> Self {
        Self {
            shards: (0..SEEN_SHARDS)
                .map(|_| Mutex::new(HashSet::new()))
                .collect(),
        }
    }

    fn insert(&self, dev: u64, ino: u64) -> bool {
        let shard = ((dev ^ ino) as usize) % SEEN_SHARDS;
        lock(&self.shards[shard]).insert((dev, ino))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::os::unix::fs::PermissionsExt;

    fn options(home: &Path, include_system: bool, interval: Duration) -> ScanOptions {
        ScanOptions {
            home: home.to_path_buf(),
            include_system,
            snapshot_depth: 6,
            snapshot_interval: interval,
            threads: Some(4),
        }
    }

    fn run_scan(home: &Path, tuning: Tuning, interval: Duration) -> Vec<ScanProgress> {
        let cancel = AtomicBool::new(false);
        let mut out = Vec::new();
        run(&options(home, false, interval), &cancel, tuning, |p| {
            out.push(p)
        });
        out
    }

    fn final_tree(home: &Path, tuning: Tuning) -> Arc<DiskTree> {
        let mut all = run_scan(home, tuning, Duration::from_secs(3600));
        let last = all.pop().expect("final snapshot");
        assert!(last.complete);
        assert_eq!(last.totals, last.tree.category_totals());
        last.tree
    }

    fn write_file(path: &Path, len: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        let mut state = len as u64 * 2_654_435_761 + 1;
        let data: Vec<u8> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        fs::write(path, data).expect("write");
    }

    fn allocated(path: &Path) -> u64 {
        fs::symlink_metadata(path).expect("stat").blocks() * BLOCK_BYTES
    }

    fn expected_bytes(root: &Path) -> u64 {
        let mut seen = HashSet::new();
        let mut total = 0;
        for entry in walkdir::WalkDir::new(root).follow_links(false).min_depth(1) {
            let meta = entry.expect("walk").metadata().expect("meta");
            if meta.is_dir() {
                continue;
            }
            if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
                continue;
            }
            total += meta.blocks() * BLOCK_BYTES;
        }
        total
    }

    fn find(tree: &DiskTree, name: &str) -> NodeId {
        (0..tree.nodes.len() as NodeId)
            .find(|&id| tree.node(id).name.as_ref() == name)
            .expect("node present")
    }

    fn assert_directory_totals(tree: &DiskTree) {
        for (id, node) in tree.nodes.iter().enumerate() {
            if node.kind != NodeKind::Directory {
                continue;
            }
            let sum: u64 = node.children.iter().map(|&c| tree.node(c).bytes).sum();
            assert_eq!(node.bytes, sum, "node {id} ({})", node.name);
        }
    }

    #[test]
    fn subtree_totals_match_children_and_expected_allocation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("a/x.bin"), 100_000);
        write_file(&home.join("a/b/y.bin"), 300_000);
        write_file(&home.join("c/z.txt"), 10);
        write_file(&home.join("top.bin"), 50_000);
        let tuning = Tuning {
            large_file_min: 64 * 1024,
            max_large_files: 12,
        };

        let tree = final_tree(home, tuning);
        let home_id = tree.home.expect("home node");
        assert_eq!(tree.node(0).name.as_ref(), "Disk");
        assert_eq!(tree.node(home_id).name.as_ref(), "Home");
        assert_eq!(tree.node(home_id).bytes, expected_bytes(home));
        assert_eq!(tree.node(0).bytes, tree.node(home_id).bytes);
        assert_directory_totals(&tree);

        let x = tree.node(find(&tree, "x.bin"));
        assert_eq!(x.kind, NodeKind::File);
        assert_eq!(x.bytes, allocated(&home.join("a/x.bin")));
    }

    #[test]
    fn hard_links_are_counted_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("one.bin"), 200_000);
        fs::create_dir_all(home.join("sub")).expect("mkdir");
        fs::hard_link(home.join("one.bin"), home.join("sub/two.bin")).expect("link");
        fs::hard_link(home.join("one.bin"), home.join("three.bin")).expect("link");

        let tree = final_tree(home, Tuning::default());
        let home_id = tree.home.expect("home node");
        assert_eq!(tree.node(home_id).bytes, allocated(&home.join("one.bin")));
        assert_eq!(tree.node(home_id).bytes, expected_bytes(home));
    }

    #[test]
    fn symlinks_are_never_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("real/big.bin"), 200_000);
        std::os::unix::fs::symlink(home.join("real"), home.join("link")).expect("symlink");

        let tree = final_tree(home, Tuning::default());
        let home_id = tree.home.expect("home node");
        assert_eq!(tree.node(home_id).bytes, expected_bytes(home));
        assert!(tree
            .nodes
            .iter()
            .all(|n| !(n.name.as_ref() == "link" && n.kind == NodeKind::Directory)));
    }

    #[test]
    fn small_files_fold_into_one_other_node() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let mut expected = 0;
        for i in 0..5 {
            let path = home.join(format!("many/f{i}.txt"));
            write_file(&path, 2_000 + i);
            expected += allocated(&path);
        }
        write_file(&home.join("single/one.txt"), 1_000);
        fs::create_dir_all(home.join("empty")).expect("mkdir");

        let tree = final_tree(home, Tuning::default());
        let many = tree.node(find(&tree, "many"));
        assert_eq!(many.children.len(), 1);
        let other = tree.node(many.children[0]);
        assert_eq!(other.kind, NodeKind::OtherFiles { count: 5 });
        assert_eq!(other.name.as_ref(), "5 other files");
        assert_eq!(other.bytes, expected);

        let single = tree.node(tree.node(find(&tree, "single")).children[0]);
        assert_eq!(single.name.as_ref(), "1 other file");
        assert_eq!(single.kind, NodeKind::OtherFiles { count: 1 });
        assert!(tree.node(find(&tree, "empty")).children.is_empty());
    }

    #[test]
    fn large_files_are_capped_per_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("big/a300.bin"), 300_000);
        write_file(&home.join("big/b250.bin"), 250_000);
        write_file(&home.join("big/c200.bin"), 200_000);
        write_file(&home.join("big/d150.bin"), 150_000);
        let tuning = Tuning {
            large_file_min: 100_000,
            max_large_files: 2,
        };

        let tree = final_tree(home, tuning);
        let big = tree.node(find(&tree, "big"));
        let folded = allocated(&home.join("big/c200.bin")) + allocated(&home.join("big/d150.bin"));
        let other = big
            .children
            .iter()
            .map(|&c| tree.node(c))
            .find(|n| matches!(n.kind, NodeKind::OtherFiles { .. }))
            .expect("folded group");
        assert_eq!(other.kind, NodeKind::OtherFiles { count: 2 });
        assert_eq!(other.bytes, folded);
        let files: Vec<&str> = big
            .children
            .iter()
            .map(|&c| tree.node(c))
            .filter(|n| n.kind == NodeKind::File)
            .map(|n| n.name.as_ref())
            .collect();
        assert_eq!(files, vec!["a300.bin", "b250.bin"]);
        assert_eq!(big.children.len(), 3);
        assert_directory_totals(&tree);
    }

    #[test]
    fn classification_flows_into_nodes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("project/node_modules/pkg/index.js"), 100);
        write_file(&home.join(".cache/app/blob.bin"), 100);
        write_file(&home.join("build_out/CACHEDIR.TAG"), 40);
        write_file(&home.join("build_out/obj.bin"), 100);

        let tree = final_tree(home, Tuning::default());
        let modules = tree.node(find(&tree, "node_modules"));
        assert_eq!(modules.category, DiskCategory::Developer);
        assert!(modules.rebuildable);
        let pkg = tree.node(find(&tree, "pkg"));
        assert!(pkg.rebuildable);
        assert_eq!(pkg.category, DiskCategory::Developer);
        let cache = tree.node(find(&tree, ".cache"));
        assert_eq!(cache.category, DiskCategory::Cache);
        assert!(cache.rebuildable);
        let build = tree.node(find(&tree, "build_out"));
        assert_eq!(build.category, DiskCategory::Cache);
        assert!(build.rebuildable);
        assert!(!tree.node(find(&tree, "project")).rebuildable);
    }

    #[test]
    fn unreadable_directory_is_marked_and_counted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let locked = home.join("locked");
        write_file(&locked.join("secret.bin"), 1_000);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
        if fs::read_dir(&locked).is_ok() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
            return;
        }

        let progress = run_scan(home, Tuning::default(), Duration::from_secs(3600));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
        let last = progress.last().expect("final snapshot");
        let node = last.tree.node(find(&last.tree, "locked"));
        assert_eq!(node.kind, NodeKind::Unreadable);
        assert_eq!(node.bytes, 0);
        assert!(node.children.is_empty());
        assert_eq!(last.unreadable_dirs, 1);
    }

    #[test]
    fn cancelled_scan_sends_no_snapshots() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_file(&dir.path().join("a.bin"), 1_000);
        let cancel = AtomicBool::new(true);
        let mut count = 0;
        scan(&options(dir.path(), false, Duration::ZERO), &cancel, |_| {
            count += 1
        });
        assert_eq!(count, 0);
    }

    #[test]
    fn costly_snapshots_back_off_without_delaying_small_scans() {
        let minimum = Duration::from_millis(150);
        assert_eq!(
            snapshot_interval(minimum, Duration::from_millis(5)),
            minimum
        );
        assert_eq!(
            snapshot_interval(minimum, Duration::from_millis(80)),
            Duration::from_millis(320)
        );
        assert_eq!(
            snapshot_interval(minimum, Duration::MAX),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn exactly_one_final_snapshot_and_partials_are_pruned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_file(&home.join("a/b/c/d/deep.bin"), 5_000);
        for i in 0..40 {
            write_file(&home.join(format!("d{}/f{i}.txt", i % 4)), 3_000);
        }
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let scan_options = ScanOptions {
            snapshot_depth: 2,
            snapshot_interval: Duration::ZERO,
            ..options(home, false, Duration::ZERO)
        };
        run(&scan_options, &cancel, Tuning::default(), |p| seen.push(p));

        let (last, partial) = seen.split_last().expect("final snapshot");
        assert!(last.complete);
        assert_eq!(last.totals, last.tree.category_totals());
        assert!(partial.iter().all(|p| !p.complete));
        assert_eq!(seen.iter().filter(|p| p.complete).count(), 1);
        for progress in partial {
            for id in 0..progress.tree.nodes.len() as NodeId {
                assert!(progress.tree.ancestors(id).len() <= 3, "depth limit of 2");
            }
        }
        let deepest = find(&last.tree, "d");
        assert!(last.tree.ancestors(deepest).len() > 3);
        assert_eq!(
            last.tree.node(last.tree.home.expect("home")).bytes,
            expected_bytes(home)
        );
        assert_directory_totals(&last.tree);
    }

    #[test]
    fn filesystem_usage_reports_space_for_a_temp_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage = filesystem_usage(dir.path(), &read_mounts());
        assert!(usage.total > 0);
        assert!(usage.used + usage.free <= usage.total);
    }
}
