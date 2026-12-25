//! Where editor groups sit in the editor area: a tree of splits, each laying out its
//! children side by side (a row) or stacked (a column), with a size weight per child.
//!
//! Plain data with no UI, so every operation is tested here. The tree is kept
//! normalized: no split has fewer than two children, and a split never directly holds
//! another split of the same axis (those are merged), so each layout has one shape.

/// Identifies an editor group.
pub type GroupId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Children side by side, left to right.
    Row,
    /// Children stacked, top to bottom.
    Column,
}

impl Axis {
    fn flipped(self) -> Self {
        match self {
            Axis::Row => Axis::Column,
            Axis::Column => Axis::Row,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn axis(self) -> Axis {
        match self {
            Direction::Left | Direction::Right => Axis::Row,
            Direction::Up | Direction::Down => Axis::Column,
        }
    }

    /// Whether the direction points after (right of, below) its starting point.
    fn forward(self) -> bool {
        matches!(self, Direction::Right | Direction::Down)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Group(GroupId),
    Split(Split),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    /// Stable while the split exists, to find it again from a resize drag.
    pub id: u64,
    pub axis: Axis,
    pub children: Vec<Node>,
    /// Relative sizes, one per child (any positive scale).
    pub weights: Vec<f32>,
}

/// A rectangle in the editor area, as fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

const EPSILON: f32 = 1e-4;

#[derive(Clone, Debug)]
pub struct Layout {
    root: Node,
    next_split_id: u64,
}

impl Layout {
    pub fn new(group: GroupId) -> Self {
        Self {
            root: Node::Group(group),
            next_split_id: 0,
        }
    }

    /// A layout of an earlier window. The ids of its splits are given anew.
    pub fn from_root(mut root: Node) -> Self {
        fn number(node: &mut Node, next: &mut u64) {
            if let Node::Split(split) = node {
                split.id = *next;
                *next += 1;
                split.children.iter_mut().for_each(|c| number(c, next));
            }
        }
        normalize(&mut root);
        let mut next_split_id = 0;
        number(&mut root, &mut next_split_id);
        Self {
            root,
            next_split_id,
        }
    }

    pub fn root(&self) -> &Node {
        &self.root
    }

    /// Every group, in reading order (left to right, top to bottom within each split).
    pub fn groups(&self) -> Vec<GroupId> {
        fn walk(node: &Node, out: &mut Vec<GroupId>) {
            match node {
                Node::Group(id) => out.push(*id),
                Node::Split(split) => split.children.iter().for_each(|c| walk(c, out)),
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    /// Puts `new` next to `target`, in `direction`, sharing `target`'s space.
    /// Returns false (changing nothing) if `target` is not in the layout.
    pub fn split(&mut self, target: GroupId, new: GroupId, direction: Direction) -> bool {
        let axis = direction.axis();
        let next_id = &mut self.next_split_id;
        let done = split_at(&mut self.root, target, new, direction, axis, next_id);
        if done {
            normalize(&mut self.root);
        }
        done
    }

    /// Takes `group` out; its space goes to its neighbours. The last group cannot be
    /// removed. Returns whether it was removed.
    pub fn remove(&mut self, group: GroupId) -> bool {
        if matches!(self.root, Node::Group(_)) {
            return false;
        }
        let removed = remove_from(&mut self.root, group);
        if removed {
            normalize(&mut self.root);
        }
        removed
    }

    /// Where each group is, as fractions of the editor area.
    pub fn rects(&self) -> Vec<(GroupId, Rect)> {
        fn walk(node: &Node, rect: Rect, out: &mut Vec<(GroupId, Rect)>) {
            match node {
                Node::Group(id) => out.push((*id, rect)),
                Node::Split(split) => {
                    let total: f32 = split.weights.iter().sum();
                    let mut offset = 0.;
                    for (child, weight) in split.children.iter().zip(&split.weights) {
                        let share = weight / total;
                        let part = match split.axis {
                            Axis::Row => Rect {
                                x: rect.x + rect.w * offset,
                                w: rect.w * share,
                                ..rect
                            },
                            Axis::Column => Rect {
                                y: rect.y + rect.h * offset,
                                h: rect.h * share,
                                ..rect
                            },
                        };
                        walk(child, part, out);
                        offset += share;
                    }
                }
            }
        }
        let mut out = Vec::new();
        let whole = Rect {
            x: 0.,
            y: 0.,
            w: 1.,
            h: 1.,
        };
        walk(&self.root, whole, &mut out);
        out
    }

    /// The group next to `group` in `direction`: of those touching its edge, the one
    /// sharing the most of that edge (ties go to the one nearest its middle, then to
    /// the first in reading order).
    pub fn neighbor(&self, group: GroupId, direction: Direction) -> Option<GroupId> {
        let rects = self.rects();
        let from = rects.iter().find(|(id, _)| *id == group)?.1;
        // Positions along the direction's axis and across it.
        let (edge, span) = match direction {
            Direction::Left => (from.x, (from.y, from.y + from.h)),
            Direction::Right => (from.x + from.w, (from.y, from.y + from.h)),
            Direction::Up => (from.y, (from.x, from.x + from.w)),
            Direction::Down => (from.y + from.h, (from.x, from.x + from.w)),
        };
        let middle = (span.0 + span.1) / 2.;
        rects
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| *id != group)
            .filter_map(|(index, (id, r))| {
                let (near, cross) = match direction {
                    Direction::Left => (r.x + r.w, (r.y, r.y + r.h)),
                    Direction::Right => (r.x, (r.y, r.y + r.h)),
                    Direction::Up => (r.y + r.h, (r.x, r.x + r.w)),
                    Direction::Down => (r.y, (r.x, r.x + r.w)),
                };
                let overlap = span.1.min(cross.1) - span.0.max(cross.0);
                ((near - edge).abs() < EPSILON && overlap > EPSILON).then(|| {
                    let distance = ((cross.0 + cross.1) / 2. - middle).abs();
                    (*id, overlap, distance, index)
                })
            })
            .max_by(|a, b| {
                a.1.total_cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
            })
            .map(|(id, ..)| id)
    }

    /// Moves the border after child `index` of split `split` to `fraction` of the
    /// split's size, keeping both children at least `min_fraction` of it.
    pub fn resize(&mut self, split: u64, index: usize, fraction: f32, min_fraction: f32) {
        let Some(node) = find_split(&mut self.root, split) else {
            return;
        };
        if index + 1 >= node.children.len() || !fraction.is_finite() {
            return;
        }
        let total: f32 = node.weights.iter().sum();
        let before: f32 = node.weights[..index].iter().sum();
        let pair = node.weights[index] + node.weights[index + 1];
        let min = (min_fraction * total).min(pair / 2.);
        let first = (fraction * total - before).clamp(min, pair - min);
        node.weights[index] = first;
        node.weights[index + 1] = pair - first;
    }

    /// Gives every child of `split` (or of every split, with `None`) the same size.
    pub fn even(&mut self, split: Option<u64>) {
        fn walk(node: &mut Node, split: Option<u64>) {
            if let Node::Split(s) = node {
                if split.is_none() || split == Some(s.id) {
                    s.weights.iter_mut().for_each(|w| *w = 1.);
                }
                s.children.iter_mut().for_each(|c| walk(c, split));
            }
        }
        walk(&mut self.root, split);
    }

    /// Turns rows into columns and columns into rows, everywhere.
    pub fn flip(&mut self) {
        fn walk(node: &mut Node) {
            if let Node::Split(s) = node {
                s.axis = s.axis.flipped();
                s.children.iter_mut().for_each(walk);
            }
        }
        walk(&mut self.root);
    }
}

fn split_at(
    node: &mut Node,
    target: GroupId,
    new: GroupId,
    direction: Direction,
    axis: Axis,
    next_id: &mut u64,
) -> bool {
    match node {
        Node::Group(id) if *id == target => {
            let pair = if direction.forward() {
                vec![Node::Group(target), Node::Group(new)]
            } else {
                vec![Node::Group(new), Node::Group(target)]
            };
            *next_id += 1;
            *node = Node::Split(Split {
                id: *next_id,
                axis,
                children: pair,
                weights: vec![1., 1.],
            });
            true
        }
        Node::Group(_) => false,
        Node::Split(split) => {
            // Splitting along the parent's own axis adds a sibling, halving the target.
            if split.axis == axis
                && let Some(i) = split
                    .children
                    .iter()
                    .position(|c| *c == Node::Group(target))
            {
                let half = split.weights[i] / 2.;
                split.weights[i] = half;
                let at = if direction.forward() { i + 1 } else { i };
                split.children.insert(at, Node::Group(new));
                split.weights.insert(at, half);
                return true;
            }
            split
                .children
                .iter_mut()
                .any(|c| split_at(c, target, new, direction, axis, next_id))
        }
    }
}

fn remove_from(node: &mut Node, group: GroupId) -> bool {
    let Node::Split(split) = node else {
        return false;
    };
    if let Some(i) = split.children.iter().position(|c| *c == Node::Group(group)) {
        split.children.remove(i);
        split.weights.remove(i);
        return true;
    }
    split.children.iter_mut().any(|c| remove_from(c, group))
}

fn find_split(node: &mut Node, id: u64) -> Option<&mut Split> {
    let Node::Split(split) = node else {
        return None;
    };
    if split.id == id {
        return Some(split);
    }
    split.children.iter_mut().find_map(|c| find_split(c, id))
}

/// Collapses splits left with one child and merges a split into a parent of the same
/// axis (its children take its share of the parent's space).
fn normalize(node: &mut Node) {
    let Node::Split(split) = node else {
        return;
    };
    split.children.iter_mut().for_each(normalize);
    let mut children = Vec::with_capacity(split.children.len());
    let mut weights = Vec::with_capacity(split.weights.len());
    for (child, weight) in split.children.drain(..).zip(split.weights.drain(..)) {
        match child {
            Node::Split(inner) if inner.axis == split.axis => {
                let total: f32 = inner.weights.iter().sum();
                for (c, w) in inner.children.into_iter().zip(inner.weights) {
                    children.push(c);
                    weights.push(weight * w / total);
                }
            }
            other => {
                children.push(other);
                weights.push(weight);
            }
        }
    }
    split.children = children;
    split.weights = weights;
    if split.children.len() == 1 {
        let only = split.children.pop().expect("one child");
        *node = only;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(node: &Node) -> String {
        match node {
            Node::Group(id) => id.to_string(),
            Node::Split(s) => {
                let inner: Vec<String> = s.children.iter().map(shape).collect();
                match s.axis {
                    Axis::Row => format!("[{}]", inner.join(" ")),
                    Axis::Column => format!("{{{}}}", inner.join(" ")),
                }
            }
        }
    }

    #[test]
    fn splitting_adds_siblings_along_an_axis_and_nests_across_it() {
        let mut l = Layout::new(1);
        assert!(l.split(1, 2, Direction::Right));
        assert_eq!(shape(l.root()), "[1 2]");
        assert!(l.split(1, 3, Direction::Right));
        assert_eq!(shape(l.root()), "[1 3 2]");
        assert!(l.split(3, 4, Direction::Down));
        assert_eq!(shape(l.root()), "[1 {3 4} 2]");
        assert!(l.split(4, 5, Direction::Up));
        assert_eq!(shape(l.root()), "[1 {3 5 4} 2]");
        assert!(l.split(1, 6, Direction::Left));
        assert_eq!(shape(l.root()), "[6 1 {3 5 4} 2]");
        assert!(!l.split(99, 7, Direction::Right));
        assert_eq!(l.groups(), vec![6, 1, 3, 5, 4, 2]);
    }

    #[test]
    fn splitting_halves_the_target_only() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Right);
        let Node::Split(s) = l.root() else { panic!() };
        assert_eq!(s.weights, vec![1., 0.5, 0.5]);
    }

    #[test]
    fn removing_collapses_and_merges() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Down);
        assert_eq!(shape(l.root()), "[1 {2 3}]");
        assert!(l.remove(3));
        // The column is left with one group, so it disappears into the row.
        assert_eq!(shape(l.root()), "[1 2]");
        assert!(l.remove(1));
        assert_eq!(shape(l.root()), "2");
        assert!(!l.remove(2), "the last group stays");
        assert!(!l.remove(9));
    }

    #[test]
    fn removing_merges_a_split_into_a_parent_of_the_same_axis() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Down);
        l.split(3, 4, Direction::Right);
        assert_eq!(shape(l.root()), "[1 {2 [3 4]}]");
        l.remove(2);
        assert_eq!(shape(l.root()), "[1 3 4]");
        let Node::Split(s) = l.root() else { panic!() };
        let total: f32 = s.weights.iter().sum();
        // Group 1 keeps its half; 3 and 4 share the other half.
        assert!((s.weights[0] / total - 0.5).abs() < 1e-6);
        assert!((s.weights[1] / total - 0.25).abs() < 1e-6);
    }

    #[test]
    fn rects_tile_the_area() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Down);
        let rects = l.rects();
        assert_eq!(
            rects[0],
            (
                1,
                Rect {
                    x: 0.,
                    y: 0.,
                    w: 0.5,
                    h: 1.
                }
            )
        );
        assert_eq!(
            rects[1],
            (
                2,
                Rect {
                    x: 0.5,
                    y: 0.,
                    w: 0.5,
                    h: 0.5
                }
            )
        );
        assert_eq!(
            rects[2],
            (
                3,
                Rect {
                    x: 0.5,
                    y: 0.5,
                    w: 0.5,
                    h: 0.5
                }
            )
        );
        let area: f32 = rects.iter().map(|(_, r)| r.w * r.h).sum();
        assert!((area - 1.).abs() < 1e-6);
    }

    #[test]
    fn neighbors_follow_the_geometry() {
        // [1 {2 3}]: 1 on the left, 2 above 3 on the right.
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Down);
        assert_eq!(
            l.neighbor(1, Direction::Right),
            Some(2),
            "ties go to the top one"
        );
        assert_eq!(l.neighbor(3, Direction::Left), Some(1));
        assert_eq!(l.neighbor(2, Direction::Down), Some(3));
        assert_eq!(l.neighbor(3, Direction::Up), Some(2));
        assert_eq!(l.neighbor(1, Direction::Left), None);
        assert_eq!(l.neighbor(2, Direction::Up), None);
        // A bigger share of the edge wins.
        l.resize(
            match l.root() {
                Node::Split(s) => match &s.children[1] {
                    Node::Split(inner) => inner.id,
                    _ => panic!(),
                },
                _ => panic!(),
            },
            0,
            0.2,
            0.05,
        );
        assert_eq!(l.neighbor(1, Direction::Right), Some(3));
    }

    #[test]
    fn resize_moves_one_border_and_keeps_minimums() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Right);
        let id = match l.root() {
            Node::Split(s) => s.id,
            _ => panic!(),
        };
        let fractions = |l: &Layout| -> Vec<f32> {
            l.rects()
                .iter()
                .map(|(_, r)| (r.w * 1000.).round() / 1000.)
                .collect()
        };
        assert_eq!(fractions(&l), vec![0.5, 0.25, 0.25]);
        l.resize(id, 0, 0.25, 0.1);
        assert_eq!(fractions(&l), vec![0.25, 0.5, 0.25]);
        // Past the neighbour's minimum: stops there.
        l.resize(id, 0, 0.7, 0.1);
        assert_eq!(fractions(&l), vec![0.65, 0.1, 0.25]);
        l.resize(id, 1, f32::NAN, 0.1);
        l.resize(id, 5, 0.5, 0.1);
        assert_eq!(fractions(&l), vec![0.65, 0.1, 0.25]);
        l.even(None);
        assert_eq!(fractions(&l), vec![0.333, 0.333, 0.333]);
    }

    #[test]
    fn flip_turns_rows_into_columns() {
        let mut l = Layout::new(1);
        l.split(1, 2, Direction::Right);
        l.split(2, 3, Direction::Down);
        l.flip();
        assert_eq!(shape(l.root()), "{1 [2 3]}");
        assert_eq!(l.neighbor(1, Direction::Down), Some(2));
    }
}
