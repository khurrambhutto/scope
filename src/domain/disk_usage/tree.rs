use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::classify::DiskCategory;

pub type NodeId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Directory,
    File,
    OtherFiles { count: u64 },
    Unreadable,
}

#[derive(Clone, Debug)]
pub struct DiskNode {
    pub name: Arc<str>,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub bytes: u64,
    pub kind: NodeKind,
    pub category: DiskCategory,
    pub rebuildable: bool,
    pub owner: Option<Arc<str>>,
    pub read_only: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DiskTree {
    pub nodes: Vec<DiskNode>,
    pub root: NodeId,
    pub home: Option<NodeId>,
    pub system: Option<NodeId>,
    pub home_path: PathBuf,
}

impl DiskTree {
    pub fn category_totals(&self) -> Vec<(DiskCategory, u64)> {
        let mut sums = [0u64; DiskCategory::ALL.len()];
        for node in &self.nodes {
            let children = node.children.iter().fold(0u64, |sum, &child| {
                sum.saturating_add(self.node(child).bytes)
            });
            let own = node.bytes.saturating_sub(children);
            if let Some(index) = DiskCategory::ALL.iter().position(|&c| c == node.category) {
                sums[index] = sums[index].saturating_add(own);
            }
        }
        let mut totals: Vec<(DiskCategory, u64)> = DiskCategory::ALL
            .iter()
            .copied()
            .zip(sums)
            .filter(|&(_, bytes)| bytes > 0)
            .collect();
        totals.sort_by_key(|&(category, bytes)| {
            let tail = matches!(category, DiskCategory::System | DiskCategory::Other);
            (
                tail,
                category == DiskCategory::Other,
                std::cmp::Reverse(bytes),
            )
        });
        totals
    }

    pub fn node(&self, id: NodeId) -> &DiskNode {
        &self.nodes[id as usize]
    }

    pub fn path(&self, id: NodeId) -> Option<PathBuf> {
        let node = self.nodes.get(id as usize)?;
        if id == self.root || matches!(node.kind, NodeKind::OtherFiles { .. }) {
            return None;
        }
        let chain = self.ancestors(id);
        let anchor = chain
            .iter()
            .rposition(|&c| Some(c) == self.home || Some(c) == self.system)?;
        let mut path = if Some(chain[anchor]) == self.home {
            self.home_path.clone()
        } else {
            PathBuf::from("/")
        };
        for &c in &chain[anchor + 1..] {
            path.push(self.node(c).name.as_ref());
        }
        Some(path)
    }

    pub fn ancestors(&self, id: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(id);
        while let Some(c) = current {
            chain.push(c);
            current = self.nodes.get(c as usize).and_then(|n| n.parent);
        }
        chain.reverse();
        chain
    }
}

pub(super) struct Builder {
    nodes: Vec<DiskNode>,
    home: Option<NodeId>,
    system: Option<NodeId>,
}

impl Builder {
    pub(super) fn new() -> Self {
        Self {
            nodes: vec![DiskNode {
                name: "Disk".into(),
                parent: None,
                children: Vec::new(),
                bytes: 0,
                kind: NodeKind::Directory,
                category: DiskCategory::Other,
                rebuildable: false,
                owner: None,
                read_only: false,
            }],
            home: None,
            system: None,
        }
    }

    pub(super) fn push(&mut self, node: DiskNode) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(node);
        id
    }

    pub(super) fn node_mut(&mut self, id: NodeId) -> &mut DiskNode {
        &mut self.nodes[id as usize]
    }

    pub(super) fn set_home(&mut self, id: NodeId) {
        self.home = Some(id);
    }

    pub(super) fn set_system(&mut self, id: NodeId) {
        self.system = Some(id);
    }

    pub(super) fn add_bytes(&mut self, id: NodeId, bytes: u64) {
        let mut current = Some(id);
        while let Some(c) = current {
            let node = &mut self.nodes[c as usize];
            node.bytes = node.bytes.saturating_add(bytes);
            current = node.parent;
        }
    }

    // Keep the copy separate from finish so workers can resume before sorting.
    pub(super) fn pruned(&self, max_depth: usize) -> Self {
        let mut snapshot = Self {
            nodes: vec![shallow_copy(&self.nodes[0], None)],
            home: None,
            system: None,
        };
        let mut source = vec![0];
        let mut level_start = 0;
        for depth in 0..max_depth {
            let level_end = source.len();
            if level_start == level_end {
                break;
            }
            for parent in level_start..level_end {
                let children = &self.nodes[source[parent] as usize].children;
                if depth + 1 < max_depth {
                    source.extend_from_slice(children);
                }
                let first = snapshot.nodes.len() as NodeId;
                for &child in children {
                    let id = snapshot.push(shallow_copy(
                        &self.nodes[child as usize],
                        Some(parent as NodeId),
                    ));
                    if Some(child) == self.home {
                        snapshot.home = Some(id);
                    }
                    if Some(child) == self.system {
                        snapshot.system = Some(id);
                    }
                }
                snapshot.nodes[parent].children = (first..snapshot.nodes.len() as NodeId).collect();
            }
            level_start = level_end;
        }
        snapshot
    }

    pub(super) fn finish(mut self, home_path: &Path) -> DiskTree {
        sort_children(&mut self.nodes);
        DiskTree {
            nodes: self.nodes,
            root: 0,
            home: self.home,
            system: self.system,
            home_path: home_path.to_path_buf(),
        }
    }
}

fn shallow_copy(node: &DiskNode, parent: Option<NodeId>) -> DiskNode {
    DiskNode {
        name: node.name.clone(),
        parent,
        children: Vec::new(),
        bytes: node.bytes,
        kind: node.kind,
        category: node.category,
        rebuildable: node.rebuildable,
        owner: node.owner.clone(),
        read_only: node.read_only,
    }
}

fn sort_children(nodes: &mut [DiskNode]) {
    let bytes: Vec<u64> = nodes.iter().map(|n| n.bytes).collect();
    for node in nodes.iter_mut() {
        node.children.sort_by_key(|&c| Reverse(bytes[c as usize]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, parent: Option<NodeId>, kind: NodeKind, bytes: u64) -> DiskNode {
        DiskNode {
            name: name.into(),
            parent,
            children: Vec::new(),
            bytes,
            kind,
            category: DiskCategory::Other,
            rebuildable: false,
            owner: None,
            read_only: false,
        }
    }

    fn sample() -> Builder {
        let mut b = Builder::new();
        let home = b.push(node("Home", Some(0), NodeKind::Directory, 0));
        let small = b.push(node("small", Some(home), NodeKind::File, 10));
        let big = b.push(node("big", Some(home), NodeKind::Directory, 0));
        let deep = b.push(node("deep", Some(big), NodeKind::File, 40));
        let system = b.push(node("System", Some(0), NodeKind::Directory, 0));
        let usr = b.push(node("usr", Some(system), NodeKind::Directory, 7));
        b.node_mut(0).children = vec![home, system];
        b.node_mut(home).children = vec![small, big];
        b.node_mut(big).children = vec![deep];
        b.node_mut(system).children = vec![usr];
        b.set_home(home);
        b.set_system(system);
        b.add_bytes(small, 10);
        b.add_bytes(deep, 40);
        b.add_bytes(usr, 7);
        b
    }

    #[test]
    fn path_resolves_home_and_system_anchors() {
        let tree = sample().finish(Path::new("/home/tester"));
        assert_eq!(tree.path(0), None);
        assert_eq!(tree.path(1), Some(PathBuf::from("/home/tester")));
        assert_eq!(tree.path(4), Some(PathBuf::from("/home/tester/big/deep")));
        assert_eq!(tree.path(6), Some(PathBuf::from("/usr")));
    }

    #[test]
    fn path_is_none_for_other_files_group() {
        let mut b = sample();
        let other = b.push(node(
            "2 other files",
            Some(1),
            NodeKind::OtherFiles { count: 2 },
            5,
        ));
        let tree = b.finish(Path::new("/home/tester"));
        assert_eq!(tree.path(other), None);
    }

    #[test]
    fn ancestors_run_root_first_and_end_with_id() {
        let tree = sample().finish(Path::new("/home/tester"));
        assert_eq!(tree.ancestors(4), vec![0, 1, 3, 4]);
        assert_eq!(tree.ancestors(0), vec![0]);
    }

    #[test]
    fn add_bytes_propagates_to_every_ancestor() {
        let tree = sample().finish(Path::new("/home/tester"));
        assert_eq!(tree.node(0).bytes, 10 + 40 + 7);
        assert_eq!(tree.node(1).bytes, 50);
        assert_eq!(tree.node(3).bytes, 40);
    }

    #[test]
    fn finish_sorts_children_by_bytes_descending() {
        let tree = sample().finish(Path::new("/home/tester"));
        assert_eq!(tree.node(1).children, vec![3, 2]);
        assert_eq!(tree.node(0).children, vec![1, 5]);
    }

    #[test]
    fn pruned_keeps_depth_and_remaps_anchors() {
        let b = sample();
        let tree = b.pruned(1).finish(Path::new("/home/tester"));
        assert_eq!(tree.nodes.len(), 3, "root, home and system only");
        let home = tree.home.map(|id| tree.node(id));
        assert_eq!(home.map(|n| n.name.as_ref()), Some("Home"));
        assert_eq!(home.map(|n| n.bytes), Some(50));
        assert!(tree.node(tree.home.unwrap_or(0)).children.is_empty());
        assert_eq!(tree.node(tree.system.unwrap_or(0)).bytes, 7);
        assert_eq!(
            tree.path(tree.home.unwrap_or(0)),
            Some(PathBuf::from("/home/tester"))
        );
    }

    #[test]
    fn pruned_children_are_sorted_and_parents_are_remapped() {
        let tree = sample().pruned(3).finish(Path::new("/home/tester"));
        let home = tree.home.unwrap_or(0);
        let names: Vec<&str> = tree
            .node(home)
            .children
            .iter()
            .map(|&c| tree.node(c).name.as_ref())
            .collect();
        assert_eq!(names, vec!["big", "small"]);
        let deep = tree.node(home).children[0];
        let deep_leaf = tree.node(deep).children[0];
        assert_eq!(tree.node(deep_leaf).name.as_ref(), "deep");
        assert_eq!(tree.node(deep_leaf).parent, Some(deep));
        assert_eq!(
            tree.path(deep_leaf),
            Some(PathBuf::from("/home/tester/big/deep"))
        );
    }
}
