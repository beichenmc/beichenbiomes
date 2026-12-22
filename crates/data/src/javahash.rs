//! `java.util.HashSet` iteration order for block positions.
//!
//! Vanilla worldgen and explosions collect positions in `HashSet`s (for example
//! `TreeFeature`, then copies them into a list at
//! `TreeDecorator` before a *stable* sort by Y; the blast list of
//! `ServerExplosion`). The list order is Java's `HashSet` iteration
//! order, not the insertion order. Reproduced here as a `HashMap` table simulation:
//!
//! * bucket index `(h ^ (h >>> 16)) & (cap - 1)` with `h` = `Vec3i.hashCode`
//!   (`(y + z * 31) * 31 + x`, `Vec3i`);
//! * capacity starts at 16 and doubles when `size > cap * 0.75`;
//! * a resize splits each bucket into a low list (`h & oldCap == 0`) and a
//!   high list, preserving each list's relative order (`HashMap.resize`);
//! * a new element is appended to its bucket; a bucket that reaches 9 nodes is
//!   treeified (`HashMap.treeifyBin`), or the table doubles first while it has
//!   fewer than 64 buckets. A treeified bucket is not in insertion order:
//!   `TreeNode.treeify` and `putTreeVal` place a node right after its tree parent,
//!   and `moveRootToFront` puts the red-black root first. A split side with 6 or
//!   fewer nodes untreeifies (`TreeNode.split`).
//!
//! Keys with equal `hashCode` are ordered by `TreeNode.tieBreakOrder`, which uses
//! `System.identityHashCode` and is not reproducible; they go left here. Distinct
//! positions only collide that way when they are 31 blocks apart on x.

use crate::math::BlockPos;

const NIL: usize = usize::MAX;
/// `HashMap.TREEIFY_THRESHOLD`: a bucket with more than this many nodes is treeified.
const TREEIFY_THRESHOLD: usize = 8;
/// `HashMap.UNTREEIFY_THRESHOLD`.
const UNTREEIFY_THRESHOLD: usize = 6;
/// `HashMap.MIN_TREEIFY_CAPACITY`: below this many buckets a crowded bucket resizes instead.
const MIN_TREEIFY_CAPACITY: usize = 64;

/// Java `HashMap.hash` spread: `h ^ (h >>> 16)`.
#[inline]
fn spread(h: i32) -> i32 {
    h ^ (((h as u32) >> 16) as i32)
}

/// `Vec3i.hashCode` (`Vec3i`) — `(y + z * 31) * 31 + x`.
#[inline]
fn vec3i_hash(pos: BlockPos) -> i32 {
    pos.y
        .wrapping_add(pos.z.wrapping_mul(31))
        .wrapping_mul(31)
        .wrapping_add(pos.x)
}

/// A `HashMap.Node`/`TreeNode`: the spread hash and the tree links (indices into `Table::nodes`).
#[derive(Clone, Copy)]
struct Node {
    pos: BlockPos,
    hash: i32,
    left: usize,
    right: usize,
    parent: usize,
    red: bool,
}

/// The `HashMap` table behind a `HashSet<BlockPos>`: per bucket its `next` chain in order,
/// and whether the bucket is a `TreeNode` bin.
struct Table {
    nodes: Vec<Node>,
    bins: Vec<Vec<usize>>,
    tree: Vec<bool>,
    size: usize,
    threshold: usize,
}

impl Table {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            bins: vec![Vec::new(); 16],
            tree: vec![false; 16],
            size: 0,
            threshold: 12,
        }
    }

    fn index(&self, hash: i32) -> usize {
        (hash as u32 as usize) & (self.bins.len() - 1)
    }

    fn new_node(&mut self, pos: BlockPos, hash: i32) -> usize {
        self.nodes.push(Node { pos, hash, left: NIL, right: NIL, parent: NIL, red: false });
        self.nodes.len() - 1
    }

    /// `HashMap.putVal` for a key not yet present (`HashSet.add`).
    fn insert(&mut self, pos: BlockPos) {
        let hash = spread(vec3i_hash(pos));
        let idx = self.index(hash);
        if self.bins[idx].iter().any(|&n| self.nodes[n].pos == pos) {
            return;
        }
        if self.bins[idx].is_empty() {
            let n = self.new_node(pos, hash);
            self.bins[idx].push(n);
        } else if self.tree[idx] {
            self.put_tree_val(idx, pos, hash);
        } else {
            let n = self.new_node(pos, hash);
            self.bins[idx].push(n);
            // `binCount >= TREEIFY_THRESHOLD - 1` after appending: the bucket now holds 9 nodes.
            if self.bins[idx].len() > TREEIFY_THRESHOLD {
                self.treeify_bin(idx);
            }
        }
        self.size += 1;
        if self.size > self.threshold {
            self.resize();
        }
    }

    /// `HashMap.treeifyBin`: below 64 buckets the table doubles instead.
    fn treeify_bin(&mut self, idx: usize) {
        if self.bins.len() < MIN_TREEIFY_CAPACITY {
            self.resize();
        } else {
            self.tree[idx] = true;
            self.treeify(idx);
        }
    }

    /// `HashMap.resize`: double the table and split every bucket into its low and high half.
    fn resize(&mut self) {
        let old_cap = self.bins.len();
        let old_bins = std::mem::replace(&mut self.bins, vec![Vec::new(); old_cap * 2]);
        let old_tree = std::mem::replace(&mut self.tree, vec![false; old_cap * 2]);
        self.threshold = old_cap * 2 / 4 * 3;
        for (j, chain) in old_bins.into_iter().enumerate() {
            let (mut lo, mut hi) = (Vec::new(), Vec::new());
            for n in chain {
                if ((self.nodes[n].hash as u32 as usize) & old_cap) == 0 {
                    lo.push(n);
                } else {
                    hi.push(n);
                }
            }
            if old_tree[j] {
                let lo_nonempty = !lo.is_empty();
                self.place_split_side(j, lo, !hi.is_empty());
                self.place_split_side(j + old_cap, hi, lo_nonempty);
            } else {
                self.bins[j] = lo;
                self.bins[j + old_cap] = hi;
            }
        }
    }

    /// One side of a split `TreeNode` bin (`TreeNode.split`): at most 6 nodes untreeify; a side
    /// that is the whole bin keeps its tree; a real split is treeified again.
    fn place_split_side(&mut self, idx: usize, chain: Vec<usize>, other_side_nonempty: bool) {
        if chain.is_empty() {
            return;
        }
        let long = chain.len() > UNTREEIFY_THRESHOLD;
        self.tree[idx] = long;
        self.bins[idx] = chain;
        if long && other_side_nonempty {
            self.treeify(idx);
        }
    }

    /// `TreeNode.treeify`: rebuild the red-black tree from the bucket's chain order, then move the root first.
    fn treeify(&mut self, idx: usize) {
        let chain = self.bins[idx].clone();
        let mut root = NIL;
        for x in chain {
            self.nodes[x].left = NIL;
            self.nodes[x].right = NIL;
            if root == NIL {
                self.nodes[x].parent = NIL;
                self.nodes[x].red = false;
                root = x;
                continue;
            }
            let mut p = root;
            loop {
                let go_left = self.goes_left(x, p);
                let xp = p;
                let next = if go_left { self.nodes[p].left } else { self.nodes[p].right };
                if next == NIL {
                    self.nodes[x].parent = xp;
                    if go_left {
                        self.nodes[xp].left = x;
                    } else {
                        self.nodes[xp].right = x;
                    }
                    root = self.balance_insertion(root, x);
                    break;
                }
                p = next;
            }
        }
        self.move_root_to_front(idx, root);
    }

    /// `TreeNode.putTreeVal`: insert a new key into a tree bin; its chain node follows the tree parent.
    fn put_tree_val(&mut self, idx: usize, pos: BlockPos, hash: i32) {
        let mut root = self.bins[idx][0];
        while self.nodes[root].parent != NIL {
            root = self.nodes[root].parent;
        }
        let new_node = self.nodes.len();
        self.nodes.push(Node { pos, hash, left: NIL, right: NIL, parent: NIL, red: false });
        let mut p = root;
        loop {
            let go_left = self.goes_left(new_node, p);
            let xp = p;
            let next = if go_left { self.nodes[p].left } else { self.nodes[p].right };
            if next == NIL {
                if go_left {
                    self.nodes[xp].left = new_node;
                } else {
                    self.nodes[xp].right = new_node;
                }
                self.nodes[new_node].parent = xp;
                let at = self.bins[idx].iter().position(|&n| n == xp).expect("tree parent is in its bin");
                self.bins[idx].insert(at + 1, new_node);
                let root = self.balance_insertion(root, new_node);
                self.move_root_to_front(idx, root);
                return;
            }
            p = next;
        }
    }

    /// `TreeNode` `dir <= 0`: the key goes left of `p` when `p`'s hash is larger or equal (ties: see the module doc).
    fn goes_left(&self, x: usize, p: usize) -> bool {
        self.nodes[p].hash >= self.nodes[x].hash
    }

    /// `TreeNode.balanceInsertion`: the red-black fix-up after inserting `x`; returns the root.
    fn balance_insertion(&mut self, mut root: usize, mut x: usize) -> usize {
        self.nodes[x].red = true;
        loop {
            let mut xp = self.nodes[x].parent;
            if xp == NIL {
                self.nodes[x].red = false;
                return x;
            }
            let mut xpp = self.nodes[xp].parent;
            if !self.nodes[xp].red || xpp == NIL {
                return root;
            }
            if xp == self.nodes[xpp].left {
                let xppr = self.nodes[xpp].right;
                if xppr != NIL && self.nodes[xppr].red {
                    self.nodes[xppr].red = false;
                    self.nodes[xp].red = false;
                    self.nodes[xpp].red = true;
                    x = xpp;
                } else {
                    if x == self.nodes[xp].right {
                        root = self.rotate_left(root, xp);
                        x = xp;
                        xp = self.nodes[x].parent;
                        xpp = if xp == NIL { NIL } else { self.nodes[xp].parent };
                    }
                    if xp != NIL {
                        self.nodes[xp].red = false;
                        if xpp != NIL {
                            self.nodes[xpp].red = true;
                            root = self.rotate_right(root, xpp);
                        }
                    }
                }
            } else {
                let xppl = self.nodes[xpp].left;
                if xppl != NIL && self.nodes[xppl].red {
                    self.nodes[xppl].red = false;
                    self.nodes[xp].red = false;
                    self.nodes[xpp].red = true;
                    x = xpp;
                } else {
                    if x == self.nodes[xp].left {
                        root = self.rotate_right(root, xp);
                        x = xp;
                        xp = self.nodes[x].parent;
                        xpp = if xp == NIL { NIL } else { self.nodes[xp].parent };
                    }
                    if xp != NIL {
                        self.nodes[xp].red = false;
                        if xpp != NIL {
                            self.nodes[xpp].red = true;
                            root = self.rotate_left(root, xpp);
                        }
                    }
                }
            }
        }
    }

    /// `TreeNode.rotateLeft`.
    fn rotate_left(&mut self, mut root: usize, p: usize) -> usize {
        let r = self.nodes[p].right;
        if r == NIL {
            return root;
        }
        let rl = self.nodes[r].left;
        self.nodes[p].right = rl;
        if rl != NIL {
            self.nodes[rl].parent = p;
        }
        let pp = self.nodes[p].parent;
        self.nodes[r].parent = pp;
        if pp == NIL {
            root = r;
            self.nodes[r].red = false;
        } else if self.nodes[pp].left == p {
            self.nodes[pp].left = r;
        } else {
            self.nodes[pp].right = r;
        }
        self.nodes[r].left = p;
        self.nodes[p].parent = r;
        root
    }

    /// `TreeNode.rotateRight`.
    fn rotate_right(&mut self, mut root: usize, p: usize) -> usize {
        let l = self.nodes[p].left;
        if l == NIL {
            return root;
        }
        let lr = self.nodes[l].right;
        self.nodes[p].left = lr;
        if lr != NIL {
            self.nodes[lr].parent = p;
        }
        let pp = self.nodes[p].parent;
        self.nodes[l].parent = pp;
        if pp == NIL {
            root = l;
            self.nodes[l].red = false;
        } else if self.nodes[pp].right == p {
            self.nodes[pp].right = l;
        } else {
            self.nodes[pp].left = l;
        }
        self.nodes[l].right = p;
        self.nodes[p].parent = l;
        root
    }

    /// `TreeNode.moveRootToFront`: the root becomes the first node of its bucket's chain.
    fn move_root_to_front(&mut self, idx: usize, root: usize) {
        if root == NIL {
            return;
        }
        let bin = &mut self.bins[idx];
        if let Some(at) = bin.iter().position(|&n| n == root) {
            if at != 0 {
                bin.remove(at);
                bin.insert(0, root);
            }
        }
    }
}

/// The iteration order of a `java.util.HashSet<BlockPos>` that received `positions` in this
/// order (`Sets.newHashSet()` + one `add` each). Duplicates are dropped, keeping the first insertion.
pub fn hash_set_order(positions: &[BlockPos]) -> Vec<BlockPos> {
    let mut table = Table::new();
    for &pos in positions {
        table.insert(pos);
    }
    table.bins.iter().flatten().map(|&n| table.nodes[n].pos).collect()
}

#[cfg(test)]
mod hash_set_order_tests {
    use super::*;

    fn p(x: i32, y: i32, z: i32) -> BlockPos {
        BlockPos::new(x, y, z)
    }

    fn order(input: &[(i32, i32, i32)]) -> Vec<(i32, i32, i32)> {
        let positions: Vec<BlockPos> = input.iter().map(|&(x, y, z)| p(x, y, z)).collect();
        hash_set_order(&positions)
            .into_iter()
            .map(|b| (b.x, b.y, b.z))
            .collect()
    }

    /// One tree's trunk set from the oracle trace (insertion order = the write
    /// order), plus its expected `HashSet` iteration order.
    #[test]
    fn matches_java_trunk_set() {
        let input = [
            (12, 63, 4),
            (12, 64, 4),
            (12, 65, 4),
            (12, 66, 4),
            (12, 67, 4),
            (6, 63, 2),
        ];
        let expected = [
            (12, 64, 4),
            (12, 63, 4),
            (6, 63, 2),
            (12, 67, 4),
            (12, 66, 4),
            (12, 65, 4),
        ];
        assert_eq!(order(&input), expected);
    }

    /// A 3×3×3 block of positions — exercises bucket collisions (no resize at
    /// 9 elements, cap stays 16).
    #[test]
    fn matches_java_3x3x3() {
        let input: Vec<(i32, i32, i32)> = (0..9)
            .map(|i| (1 + i % 3, 64 + i / 3, 1))
            .collect();
        let expected = [
            (1, 66, 1),
            (1, 65, 1),
            (2, 66, 1),
            (1, 64, 1),
            (2, 65, 1),
            (3, 66, 1),
            (2, 64, 1),
            (3, 65, 1),
            (3, 64, 1),
        ];
        assert_eq!(order(&input), expected);
    }

    /// 18 positions on one Y level: within a bucket the order is insertion
    /// order, across buckets it is bucket order (this is the case the tree
    /// decorator's stable Y-sort leaves untouched).
    #[test]
    fn matches_java_one_y_level() {
        let input: Vec<(i32, i32, i32)> = (0..18).map(|z| (0, 70, z)).collect();
        let expected = [
            (0, 70, 6),
            (0, 70, 7),
            (0, 70, 8),
            (0, 70, 9),
            (0, 70, 10),
            (0, 70, 11),
            (0, 70, 12),
            (0, 70, 13),
            (0, 70, 14),
            (0, 70, 15),
            (0, 70, 16),
            (0, 70, 17),
            (0, 70, 0),
            (0, 70, 1),
            (0, 70, 2),
            (0, 70, 3),
            (0, 70, 4),
            (0, 70, 5),
        ];
        assert_eq!(order(&input), expected);
    }

    /// 20 positions (four trunks) — crosses the 0.75 load factor, so the table
    /// doubles mid-insertion and the resize's split order shows up.
    #[test]
    fn matches_java_across_resize() {
        let input = [
            (12, 63, 4),
            (12, 64, 4),
            (12, 65, 4),
            (12, 66, 4),
            (12, 67, 4),
            (6, 63, 2),
            (6, 64, 2),
            (6, 65, 2),
            (6, 66, 2),
            (13, 63, 0),
            (13, 64, 0),
            (13, 65, 0),
            (13, 66, 0),
            (13, 67, 0),
            (6, 63, 7),
            (6, 64, 7),
            (6, 65, 7),
            (6, 66, 7),
            (6, 67, 7),
            (6, 68, 7),
        ];
        let expected = [
            (6, 66, 2),
            (6, 65, 2),
            (6, 64, 2),
            (6, 63, 2),
            (6, 68, 7),
            (13, 67, 0),
            (6, 67, 7),
            (13, 66, 0),
            (6, 66, 7),
            (13, 65, 0),
            (6, 65, 7),
            (12, 67, 4),
            (13, 64, 0),
            (6, 64, 7),
            (12, 66, 4),
            (13, 63, 0),
            (6, 63, 7),
            (12, 65, 4),
            (12, 64, 4),
            (12, 63, 4),
        ];
        assert_eq!(order(&input), expected);
    }

    /// Re-adding a present element does not move it (`HashSet.add` of an equal
    /// key leaves the table untouched).
    #[test]
    fn duplicates_keep_their_first_slot() {
        let input = [(12, 63, 4), (12, 64, 4), (12, 63, 4)];
        let expected = [(12, 64, 4), (12, 63, 4)];
        assert_eq!(order(&input), expected);
    }

    /// Crowded buckets are treeified (`HashMap.treeifyBin`) and rotated (`TreeNode.balanceInsertion`). Whatever
    /// the chain order becomes, the iteration must keep every element once and group the buckets in index order.
    #[test]
    fn treeified_buckets_keep_every_element_grouped_by_bucket() {
        // `x` steps by 64: the low six bits of the spread hash are equal, so every key starts in one bucket
        // until the table has more than 64 buckets; 300 keys end in a 512-bucket table.
        let input: Vec<BlockPos> = (0..300).map(|i| p(64 * i - 9600, 0, 0)).collect();
        let out = hash_set_order(&input);
        assert_eq!(out.len(), input.len());
        let mut sorted_out = out.clone();
        sorted_out.sort_by_key(|b| (b.x, b.y, b.z));
        let mut sorted_in = input.clone();
        sorted_in.sort_by_key(|b| (b.x, b.y, b.z));
        assert_eq!(sorted_out, sorted_in);
        let bucket = |b: &BlockPos| (spread(vec3i_hash(*b)) as u32 as usize) & 511;
        let buckets: Vec<usize> = out.iter().map(bucket).collect();
        assert!(buckets.windows(2).all(|w| w[0] <= w[1]), "buckets are listed in index order");
    }
}
