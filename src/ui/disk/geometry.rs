use std::f32::consts::TAU;

use crate::domain::disk_usage::{DiskTree, NodeId};

pub const CENTRE: f32 = 290.;
pub const DESIGN_SIZE: f32 = 580.;
pub const RING_RADII: [(f32, f32); 4] = [(100., 160.), (164., 212.), (216., 250.), (254., 272.)];
pub const HUB_RADIUS: f32 = 90.;
pub const SEGMENT_GAP: f32 = 2.4;
pub const MIN_SPAN: f32 = 0.003;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arc {
    pub a0: f32,
    pub a1: f32,
    pub r0: f32,
    pub r1: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub key: u64,
    pub depth: usize,
    pub sibling_index: usize,
    pub arc: Arc,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawArc {
    pub a0: f32,
    pub a1: f32,
    pub r0: f32,
    pub r1: f32,
    pub corner: f32,
}

pub fn layout(tree: &DiskTree, focus: NodeId) -> Vec<Segment> {
    let mut out = Vec::new();
    if tree.nodes.get(focus as usize).is_some() {
        place(tree, focus, 0., TAU, 0, &mut out);
    }
    out
}

fn place(tree: &DiskTree, parent: NodeId, a0: f32, a1: f32, depth: usize, out: &mut Vec<Segment>) {
    // The walker already maintains subtree totals. Visit descendants only
    // when their parent is wide enough to draw.
    let node = tree.node(parent);
    if depth >= RING_RADII.len() || node.bytes == 0 {
        return;
    }
    let (r0, r1) = RING_RADII[depth];
    let total = node.bytes as f64;
    let mut a = a0;
    for (sibling_index, &child) in node.children.iter().enumerate() {
        let size = tree.node(child).bytes as f64;
        if size <= 0. {
            continue;
        }
        let b = a + (a1 - a0) * (size / total) as f32;
        if b - a > MIN_SPAN {
            out.push(Segment {
                key: u64::from(child),
                depth,
                sibling_index,
                arc: Arc {
                    a0: a,
                    a1: b,
                    r0,
                    r1,
                },
            });
            place(tree, child, a, b, depth + 1, out);
        }
        a = b;
    }
}

#[derive(Clone, Debug, Default)]
pub struct HitIndex {
    rings: [Vec<Span>; RING_RADII.len()],
}

#[derive(Clone, Copy, Debug)]
struct Span {
    a0: f32,
    a1: f32,
    id: usize,
}

impl HitIndex {
    pub fn new<'a>(segments: impl IntoIterator<Item = (usize, &'a Segment)>) -> Self {
        let mut rings: [Vec<Span>; RING_RADII.len()] = Default::default();
        for (id, segment) in segments {
            if let Some(ring) = rings.get_mut(segment.depth) {
                ring.push(Span {
                    a0: segment.arc.a0,
                    a1: segment.arc.a1,
                    id,
                });
            }
        }
        for ring in &mut rings {
            ring.sort_by(|a, b| a.a0.total_cmp(&b.a0));
        }
        Self { rings }
    }
}

pub fn hit_test(index: &HitIndex, x: f32, y: f32) -> Option<usize> {
    let radius = x.hypot(y);
    let depth = RING_RADII
        .iter()
        .position(|&(r0, r1)| radius >= r0 && radius <= r1)?;
    let mut angle = x.atan2(-y);
    if angle < 0. {
        angle += TAU;
    }
    let spans = &index.rings[depth];
    let next = spans.partition_point(|span| span.a0 <= angle);
    let span = spans.get(next.checked_sub(1)?)?;
    (angle < span.a1).then_some(span.id)
}

pub fn in_hub(x: f32, y: f32) -> bool {
    x * x + y * y < HUB_RADIUS * HUB_RADIUS
}

pub fn polar(r: f32, a: f32) -> (f32, f32) {
    (r * a.sin(), -r * a.cos())
}

pub fn drawable(arc: Arc) -> Option<DrawArc> {
    let span = arc.a1 - arc.a0;
    let mid = (arc.r0 + arc.r1) / 2.;
    let thickness = arc.r1 - arc.r0;
    if span <= 0. || mid <= 0. {
        return None;
    }
    let corner = 4.0_f32
        .min((span * mid - SEGMENT_GAP) / 2. - 0.3)
        .min((thickness - SEGMENT_GAP) / 2. - 0.3);
    if corner <= 0.15 {
        return None;
    }
    let inset = corner + SEGMENT_GAP / 2.;
    let pad = (inset / mid).min(span / 2.01);
    Some(DrawArc {
        a0: arc.a0 + pad,
        a1: arc.a1 - pad,
        r0: arc.r0 + inset,
        r1: arc.r1 - inset,
        corner,
    })
}

pub fn outline(arc: Arc) -> Option<Arc> {
    let span = arc.a1 - arc.a0;
    let mid = (arc.r0 + arc.r1) / 2.;
    if span <= 0. || mid <= 0. {
        return None;
    }
    let inset = SEGMENT_GAP / 2. + 0.2;
    let pad = (inset / mid).min(span / 2.2);
    Some(Arc {
        a0: arc.a0 + pad,
        a1: arc.a1 - pad,
        r0: arc.r0 + inset,
        r1: arc.r1 - inset,
    })
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_2, PI};

    use super::*;

    use crate::domain::disk_usage::{tree::DiskNode, DiskCategory, NodeKind};

    fn node(bytes: u64, children: Vec<NodeId>) -> DiskNode {
        DiskNode {
            name: "".into(),
            parent: None,
            children,
            bytes,
            kind: NodeKind::Directory,
            category: DiskCategory::Other,
            owner: None,
            rebuildable: false,
            read_only: false,
        }
    }

    fn tree(nodes: Vec<DiskNode>) -> DiskTree {
        DiskTree {
            nodes,
            ..Default::default()
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn sample_tree() -> DiskTree {
        tree(vec![
            node(4, vec![1, 2]),
            node(3, vec![3, 4]),
            node(1, vec![]),
            node(2, vec![]),
            node(1, vec![]),
        ])
    }

    fn by_key(segments: &[Segment], key: u64) -> &Segment {
        segments.iter().find(|s| s.key == key).expect("segment")
    }

    #[test]
    fn layout_is_proportional_to_value() {
        let segments = layout(&sample_tree(), 0);
        let a = by_key(&segments, 1).arc;
        let b = by_key(&segments, 2).arc;
        assert!(near(a.a1 - a.a0, TAU * 0.75), "A spans 3/4 of the ring");
        assert!(near(b.a1 - b.a0, TAU * 0.25), "B spans 1/4 of the ring");
        assert!(
            near(a.a0, 0.) && near(b.a1, TAU),
            "root children fill the ring"
        );
        assert_eq!((a.r0, a.r1), RING_RADII[0]);
    }

    #[test]
    fn children_nest_inside_parent_arc() {
        let segments = layout(&sample_tree(), 0);
        let parent = by_key(&segments, 1).arc;
        let big = by_key(&segments, 3);
        let small = by_key(&segments, 4);
        assert_eq!(big.depth, 1);
        assert_eq!((big.arc.r0, big.arc.r1), RING_RADII[1]);
        assert!(near(big.arc.a1 - big.arc.a0, TAU * 0.5));
        assert!(near(small.arc.a1 - small.arc.a0, TAU * 0.25));
        assert!(big.arc.a0 >= parent.a0 - 1e-6 && small.arc.a1 <= parent.a1 + 1e-6);
        assert!(near(small.arc.a0, big.arc.a1), "siblings are adjacent");
        assert_eq!(small.sibling_index, 1);
    }

    #[test]
    fn zero_value_children_are_skipped() {
        let tree = tree(vec![node(5, vec![1, 2]), node(0, vec![]), node(5, vec![])]);
        let segments = layout(&tree, 0);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].key, 2);
        assert!(near(segments[0].arc.a1 - segments[0].arc.a0, TAU));
    }

    #[test]
    fn spans_at_or_below_min_span_are_not_drawn() {
        let count = |n: NodeId| {
            let mut nodes = vec![node(n.into(), (1..=n).collect())];
            nodes.extend((1..=n).map(|_| node(1, vec![])));
            layout(&tree(nodes), 0).len()
        };
        assert_eq!(count(1500), 1500);
        assert_eq!(count(3000), 0);
    }

    #[test]
    fn depth_is_capped_at_four_rings() {
        let mut nodes: Vec<_> = (0..6).map(|i| node(1, vec![i + 1])).collect();
        nodes[5].children.clear();
        let segments = layout(&tree(nodes), 0);
        assert_eq!(segments.len(), RING_RADII.len());
        assert!(segments.iter().all(|s| s.depth < RING_RADII.len()));
        assert_eq!(segments.last().map(|s| s.depth), Some(3));
    }

    #[test]
    fn empty_input_lays_out_nothing() {
        assert!(layout(&DiskTree::default(), 0).is_empty());
        assert!(layout(&tree(vec![node(0, vec![])]), 0).is_empty());
    }

    fn sample_index() -> (Vec<Segment>, HitIndex) {
        let segments = layout(&sample_tree(), 0);
        let index = HitIndex::new(segments.iter().enumerate());
        (segments, index)
    }

    #[test]
    fn hit_test_finds_each_ring() {
        let (segments, index) = sample_index();
        let id_of = |key: u64| segments.iter().position(|s| s.key == key);
        let (x, y) = polar(130., PI / 4.);
        assert_eq!(hit_test(&index, x, y), id_of(1));
        let (x, y) = polar(130., TAU * 0.9);
        assert_eq!(hit_test(&index, x, y), id_of(2));
        let (x, y) = polar(190., PI / 4.);
        assert_eq!(hit_test(&index, x, y), id_of(3));
        let (x, y) = polar(190., TAU * 0.6);
        assert_eq!(hit_test(&index, x, y), id_of(4));
    }

    #[test]
    fn hit_test_rejects_hub_gaps_and_outside() {
        let (_, index) = sample_index();
        assert!(in_hub(0., 0.));
        assert_eq!(hit_test(&index, 0., 0.), None, "hub");
        let (x, y) = polar(95., FRAC_PI_2);
        assert_eq!(hit_test(&index, x, y), None, "between hub and ring 0");
        let (x, y) = polar(162., FRAC_PI_2);
        assert_eq!(hit_test(&index, x, y), None, "radial gap between rings");
        let (x, y) = polar(300., FRAC_PI_2);
        assert_eq!(hit_test(&index, x, y), None, "outside the rings");
        assert!(!in_hub(polar(95., 0.).0, polar(95., 0.).1));
    }

    #[test]
    fn hit_test_angles_wrap_from_twelve_oclock() {
        let (segments, index) = sample_index();
        let b = segments.iter().position(|s| s.key == 2);
        let (x, y) = polar(130., TAU - 0.01);
        assert_eq!(hit_test(&index, x, y), b);
        let (x, y) = polar(130., 0.);
        assert_eq!(
            hit_test(&index, x, y),
            segments.iter().position(|s| s.key == 1)
        );
    }

    #[test]
    fn drawable_insets_and_rounds_real_segments() {
        let arc = Arc {
            a0: 0.,
            a1: FRAC_PI_2,
            r0: 100.,
            r1: 160.,
        };
        let d = drawable(arc).expect("large enough to draw");
        assert!(d.corner > 0.15 && d.corner <= 4.);
        assert!(d.a0 > arc.a0 && d.a1 < arc.a1);
        assert!(d.r0 > arc.r0 && d.r1 < arc.r1);
        let outer_edge = d.r1 + d.corner;
        assert!(near(outer_edge, arc.r1 - SEGMENT_GAP / 2.));
        let inner_edge = d.r0 - d.corner;
        assert!(near(inner_edge, arc.r0 + SEGMENT_GAP / 2.));
    }

    #[test]
    fn drawable_is_none_for_tiny_arcs() {
        let tiny_span = Arc {
            a0: 0.,
            a1: 0.001,
            r0: 100.,
            r1: 160.,
        };
        assert_eq!(drawable(tiny_span), None);
        let thin = Arc {
            a0: 0.,
            a1: FRAC_PI_2,
            r0: 100.,
            r1: 103.,
        };
        assert_eq!(drawable(thin), None);
        let empty = Arc {
            a0: 1.,
            a1: 1.,
            r0: 100.,
            r1: 160.,
        };
        assert_eq!(drawable(empty), None);
    }

    #[test]
    fn outline_is_inside_the_segment() {
        let arc = Arc {
            a0: 0.,
            a1: 1.,
            r0: 164.,
            r1: 212.,
        };
        let o = outline(arc).expect("outline");
        assert!(o.a0 > arc.a0 && o.a1 < arc.a1);
        assert!(o.r0 > arc.r0 && o.r1 < arc.r1);
    }
}
