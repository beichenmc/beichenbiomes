//! `NbtPathArgument` — the NBT path grammar and its five operations.
//!
//! Port of `NbtPathArgument` (26.3):
//! the node kinds (`CompoundChildNode`, `AllElementsNode`,
//! `IndexedElementNode`, `MatchElementNode`, `MatchObjectNode`,
//! `MatchRootObjectNode`), the parser (`NbtPathArgument.parse`,
//! ) and the operator set (`NbtPath.get`/`countMatching`/
//! `getOrCreate`/`set`/`insert`/`remove`).
//!
//! Collection tags: vanilla's `CollectionTag` covers `ListTag` **and** the
//! three primitive arrays (`CollectionTag`) — element access on an
//! array synthesises a numeric tag (`IntArrayTag.get`) and
//! writes coerce through `NumericTag`. [`Col`] mirrors that.
//!
//! Where vanilla carries a `List<Tag>` of live targets through the path and
//! mutates each, this port descends one child at a time (`ensure_children`
//! creates, `for_each_child_mut` visits), which is the same set in the same
//! order without aliasing the parent.
//!
//! Error messages are the vanilla translation keys rendered in English
//! (`arguments.nbtpath.node.invalid`, `arguments.nbtpath.nothing_found`,
//! `arguments.nbtpath.too_deep`, `commands.data.modify.expected_list`,
//! `commands.data.modify.invalid_index`), so `/data` prints exactly what
//! the oracle prints.

use crate::{Compound, List, Tag};

/// `NbtPathArgument.NbtPath.isTooDeep`'s limit. It also caps the path
/// (`estimatePathDepth` is the node count): `set` and `insert` take
/// at most `MAX_DEPTH - 1` nodes. Stack on the 16 MiB decode stack, debug
/// (release in brackets), measured with a bisected thread stack: `set` at 511
/// nodes 469 KiB (246), `insert` at 511 nodes 484 KiB (159), `remove` at 512
/// nodes 419 KiB (38), `get` at 512 nodes 842 KiB (254, the tree clone), a
/// 511-deep pattern parse or compare 1.09 MiB (432). Worst case about 15x margin.
pub const MAX_DEPTH: usize = 512;

/// `arguments.nbtpath.node.invalid` (`NbtPathArgument`).
pub const ERROR_INVALID_NODE: &str = "arguments.nbtpath.node.invalid";
/// `arguments.nbtpath.too_deep`.
pub const ERROR_DATA_TOO_DEEP: &str = "arguments.nbtpath.too_deep";
/// `arguments.nbtpath.nothing_found`.
pub const ERROR_NOTHING_FOUND: &str = "arguments.nbtpath.nothing_found";
/// `commands.data.modify.expected_list`.
pub const ERROR_EXPECTED_LIST: &str = "commands.data.modify.expected_list";
/// `commands.data.modify.invalid_index`.
pub const ERROR_INVALID_INDEX: &str = "commands.data.modify.invalid_index";

/// One `NbtPathArgument.Node`.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `AllElementsNode` — `[]`, every element of a collection.
    AllElements,
    /// `CompoundChildNode` — `foo`, a named child.
    CompoundChild(String),
    /// `IndexedElementNode` — `[i]`, one collection element.
    Indexed(i32),
    /// `MatchElementNode` — `[{…}]`, the list elements matching a pattern
    /// .
    MatchElement(Compound),
    /// `MatchObjectNode` — `foo{…}`, the named child if it matches
    /// .
    MatchObject(String, Compound),
    /// `MatchRootObjectNode` — `{…}`, the root itself if it matches
    /// .
    MatchRootObject(Compound),
}

/// `NbtPathArgument.NbtPath`.
#[derive(Clone, Debug, PartialEq)]
pub struct NbtPath {
    /// `original` — the parsed text, echoed in "Found no elements matching
    /// …" and in `data get … after scale factor of …`.
    original: String,
    nodes: Vec<Node>,
    /// `nodeToOriginalPosition` — the character cursor after each node, so a
    /// not-found error names the prefix that failed. These are
    /// Unicode scalar offsets, not UTF-8 byte offsets.
    positions: Vec<usize>,
}

impl NbtPath {
    /// `NbtPathArgument.NbtPath.of` — parse a path.
    pub fn of(text: &str) -> Result<NbtPath, String> {
        let mut r = Reader::new(text);
        let start = r.pos;
        let mut nodes: Vec<Node> = Vec::new();
        let mut positions: Vec<usize> = Vec::new();
        let mut first = true;
        // `NbtPathArgument.parse`.
        while r.can_read() && r.peek() != ' ' {
            let node = parse_node(&mut r, first)?;
            nodes.push(node);
            positions.push(r.pos - start);
            first = false;
            if r.can_read() {
                let next = r.peek();
                if next != ' ' && next != '[' && next != '{' {
                    // `reader.expect('.')`.
                    r.expect('.')?;
                }
            }
        }
        Ok(NbtPath { original: r.slice(start, r.pos), nodes, positions })
    }

    /// The parsed text (`NbtPath.getOriginal`).
    pub fn original(&self) -> &str {
        &self.original
    }

    /// `NbtPathArgument.NbtPath.get`: the tags the path
    /// selects, or `Found no elements matching <prefix>`.
    pub fn get(&self, root: &Tag) -> Result<Vec<Tag>, String> {
        let mut result = vec![root.clone()];
        for (i, node) in self.nodes.iter().enumerate() {
            let mut out = Vec::new();
            for t in &result {
                get_tag(node, t, &mut out);
            }
            result = out;
            if result.is_empty() {
                return Err(self.not_found(i));
            }
        }
        Ok(result)
    }

    /// `NbtPath.countMatching`: the match count, `0` when
    /// nothing matches (no error).
    pub fn count_matching(&self, root: &Tag) -> usize {
        let mut result = vec![root.clone()];
        for node in &self.nodes {
            let mut out = Vec::new();
            for t in &result {
                get_tag(node, t, &mut out);
            }
            result = out;
            if result.is_empty() {
                return 0;
            }
        }
        result.len()
    }

    /// `NbtPath.set`: write `to_add` at every target,
    /// creating intermediate tags; returns how many targets changed.
    pub fn set(&self, root: &mut Tag, to_add: &Tag) -> Result<usize, String> {
        // `isTooDeep(toAdd, this.estimatePathDepth())`.
        if is_too_deep(to_add, self.nodes.len()) {
            return Err(ERROR_DATA_TOO_DEEP.to_string());
        }
        let first_copy = to_add.clone();
        let mut used_first = false;
        // ` -> usedFirstCopy ? firstCopy.copy() : firstCopy`.
        let mut make = || {
            if !used_first {
                used_first = true;
                first_copy.clone()
            } else {
                first_copy.clone()
            }
        };
        let mut changed = 0usize;
        let n = self.nodes.len();
        if n == 0 {
            return Ok(0);
        }
        walk_parents(root, &self.nodes, 0, n, &mut |parent| {
            changed += set_tag(&self.nodes[n - 1], parent, &mut make);
        });
        Ok(changed)
    }

    /// `NbtPath.getOrCreate`: the tags at the path, creating
    /// missing ones (`new_value` for the leaf, the next node's preferred
    /// tag for parents), handed to `f` one at a time.
    pub fn with_get_or_create<R>(
        &self,
        root: &mut Tag,
        new_value: &Tag,
        f: &mut impl FnMut(&mut Tag) -> R,
    ) -> Vec<R> {
        let n = self.nodes.len();
        if n == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        walk_get_or_create(root, &self.nodes, 0, n, new_value, &mut |leaf| {
            out.push(f(leaf));
        });
        out
    }

    /// `NbtPath.insert`: insert `to_insert` at `index` in the
    /// collection each target resolves to. `index < 0` counts from the end
    /// (`size + index + 1`).
    pub fn insert(&self, index: i32, root: &mut Tag, to_insert: &[Tag]) -> Result<usize, String> {
        let mut copies = Vec::with_capacity(to_insert.len());
        for tag in to_insert {
            let copy = tag.clone();
            // `isTooDeep(copy, this.estimatePathDepth())`.
            if is_too_deep(&copy, self.nodes.len()) {
                return Err(ERROR_DATA_TOO_DEEP.to_string());
            }
            copies.push(copy);
        }
        let empty = Tag::List(List::new());
        let mut modified_count = 0usize;
        let mut used_first = false;
        let mut first_error: Option<String> = None;
        {
            let mut op = |target: &mut Tag| {
                if first_error.is_some() {
                    return;
                }
                let Some(mut col) = Col::of(target) else {
                    // `ERROR_EXPECTED_LIST.create(targetTag)`.
                    first_error = Some(format!("{ERROR_EXPECTED_LIST}\u{0}{}", target.to_snbt()));
                    return;
                };
                let mut modified = false;
                let mut actual = if index < 0 { col.len() as i64 + index as i64 + 1 } else { index as i64 };
                for source in &copies {
                    // `addTag` throws `IndexOutOfBoundsException`, caught as
                    // `ERROR_INVALID_INDEX`.
                    if actual < 0 || actual > col.len() as i64 {
                        first_error = Some(format!("{ERROR_INVALID_INDEX}\u{0}{actual}"));
                        return;
                    }
                    if col.add_tag(actual as usize, source) {
                        actual += 1;
                        modified = true;
                    }
                }
                used_first = true;
                if modified {
                    modified_count += 1;
                }
            };
            self.with_get_or_create(root, &empty, &mut op);
        }
        let _ = used_first;
        match first_error {
            Some(e) => Err(e),
            None => Ok(modified_count),
        }
    }

    /// `NbtPath.remove`: delete every match; returns the count.
    /// The parent walk is `get` — it never creates.
    pub fn remove(&self, root: &mut Tag) -> usize {
        let n = self.nodes.len();
        if n == 0 {
            return 0;
        }
        let mut count = 0usize;
        walk_existing(root, &self.nodes, 0, n, &mut |parent| {
            count += remove_tag(&self.nodes[n - 1], parent);
        });
        count
    }

    /// `NbtPathArgument.NbtPath.createNotFoundException`: the
    /// original text up to the position of the node that matched nothing.
    fn not_found(&self, node_index: usize) -> String {
        let end = self
            .positions
            .get(node_index)
            .and_then(|cut| self.original.char_indices().nth(*cut))
            .map_or(self.original.len(), |(end, _)| end);
        format!("{ERROR_NOTHING_FOUND}\u{0}{}", &self.original[..end])
    }
}

/// `NbtPathArgument.NbtPath.isTooDeep`.
pub fn is_too_deep(tag: &Tag, depth: usize) -> bool {
    if depth >= MAX_DEPTH {
        return true;
    }
    match tag {
        Tag::Compound(c) => c.iter().any(|(_, v)| is_too_deep(v, depth + 1)),
        Tag::List(l) => l.0.iter().any(|v| is_too_deep(v, depth + 1)),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Node semantics (NbtPathArgument.Node)
// ---------------------------------------------------------------------------

/// `Node.getTag` (/////) on one parent.
fn get_tag(node: &Node, parent: &Tag, out: &mut Vec<Tag>) {
    match node {
        // `AllElementsNode.getTag`.
        Node::AllElements => {
            if let Some(col) = Col::ro(parent) {
                for i in 0..col.len() {
                    out.push(col.get(i));
                }
            }
        }
        // `CompoundChildNode.getTag`.
        Node::CompoundChild(name) => {
            if let Tag::Compound(c) = parent {
                if let Some(t) = c.get(name) {
                    out.push(t.clone());
                }
            }
        }
        // `IndexedElementNode.getTag` — negative counts back.
        Node::Indexed(index) => {
            if let Some(col) = Col::ro(parent) {
                let size = col.len() as i64;
                let actual = if *index < 0 { size + *index as i64 } else { *index as i64 };
                if actual >= 0 && actual < size {
                    out.push(col.get(actual as usize));
                }
            }
        }
        // `MatchElementNode.getTag` — `ListTag` only.
        Node::MatchElement(pattern) => {
            if let Tag::List(list) = parent {
                for el in &list.0 {
                    if pattern_matches(pattern, el) {
                        out.push(el.clone());
                    }
                }
            }
        }
        // `MatchObjectNode.getTag`.
        Node::MatchObject(name, pattern) => {
            if let Tag::Compound(c) = parent {
                if let Some(t) = c.get(name) {
                    if pattern_matches(pattern, t) {
                        out.push(t.clone());
                    }
                }
            }
        }
        // `MatchRootObjectNode.getTag`.
        Node::MatchRootObject(pattern) => {
            if pattern_matches(pattern, parent) {
                out.push(parent.clone());
            }
        }
    }
}

/// `Node.getOrCreateTag`'s creation half: add the children the
/// node has to have before it can be visited.
fn ensure_children(parent: &mut Tag, node: &Node, child: &Tag) {
    match node {
        // `AllElementsNode.getOrCreateTag`: an empty collection gets one
        // element.
        Node::AllElements => {
            if let Some(mut col) = Col::of(parent) {
                if col.len() == 0 {
                    col.add_tag(0, child);
                }
            }
        }
        // `CompoundChildNode.getOrCreateTag`.
        Node::CompoundChild(name) => {
            if let Tag::Compound(c) = parent {
                if !c.contains_key(name) {
                    c.insert(name.as_str(), child.clone());
                }
            }
        }
        // `IndexedElementNode.getOrCreateTag` — `getTag` only, no creation
        // .
        Node::Indexed(_) => {}
        // `MatchElementNode.getOrCreateTag`.
        Node::MatchElement(pattern) => {
            if let Tag::List(list) = parent {
                if !list.0.iter().any(|el| pattern_matches(pattern, el)) {
                    list.0.push(Tag::Compound(pattern.clone()));
                }
            }
        }
        // `MatchObjectNode.getOrCreateTag`.
        Node::MatchObject(name, pattern) => {
            if let Tag::Compound(c) = parent {
                match c.get(name) {
                    None => {
                        c.insert(name.as_str(), Tag::Compound(pattern.clone()));
                    }
                    // A non-matching child is left alone.
                    Some(existing) => {
                        let _ = pattern_matches(pattern, existing);
                    }
                }
            }
        }
        // `MatchRootObjectNode.getOrCreateTag` — `getTag`.
        Node::MatchRootObject(_) => {}
    }
}

/// `Node.getTag`'s selection half, mutable: visit each child `node`
/// selects, one at a time.
fn for_each_child_mut(parent: &mut Tag, node: &Node, f: &mut impl FnMut(&mut Tag)) {
    match node {
        Node::AllElements => match parent {
            Tag::List(l) => {
                for el in l.0.iter_mut() {
                    f(el);
                }
            }
            // Arrays have no stored `Tag` elements; materialise, run, write
            // the numeric values back (`IntArrayTag.setTag` coercion).
            Tag::ByteArray(v) => {
                let n = v.len();
                for i in 0..n {
                    let mut t = Tag::Byte(v[i]);
                    f(&mut t);
                    v[i] = numeric_as_i8(&t, v[i]);
                }
            }
            Tag::IntArray(v) => {
                let n = v.len();
                for i in 0..n {
                    let mut t = Tag::Int(v[i]);
                    f(&mut t);
                    v[i] = numeric_as_i32(&t, v[i]);
                }
            }
            Tag::LongArray(v) => {
                let n = v.len();
                for i in 0..n {
                    let mut t = Tag::Long(v[i]);
                    f(&mut t);
                    v[i] = numeric_as_i64(&t, v[i]);
                }
            }
            _ => {}
        },
        Node::CompoundChild(name) => {
            if let Tag::Compound(c) = parent {
                if let Some(t) = c.get_mut(name) {
                    f(t);
                }
            }
        }
        Node::Indexed(index) => {
            if let Some(mut col) = Col::of(parent) {
                let size = col.len() as i64;
                let actual = if *index < 0 { size + *index as i64 } else { *index as i64 };
                if actual >= 0 && actual < size {
                    col.with_element(actual as usize, f);
                }
            }
        }
        Node::MatchElement(pattern) => {
            if let Tag::List(list) = parent {
                for el in list.0.iter_mut() {
                    if pattern_matches(pattern, el) {
                        f(el);
                    }
                }
            }
        }
        Node::MatchObject(name, pattern) => {
            if let Tag::Compound(c) = parent {
                let hit = c.get(name).is_some_and(|t| pattern_matches(pattern, t));
                if hit {
                    if let Some(t) = c.get_mut(name) {
                        f(t);
                    }
                }
            }
        }
        Node::MatchRootObject(pattern) => {
            if pattern_matches(pattern, parent) {
                f(parent);
            }
        }
    }
}

/// `Mth.floor(double)` (`Mth`): `(int)Math.floor(v)`, a saturating cast (NaN is 0).
fn floor_i32(v: f64) -> i32 {
    v.floor() as i32
}

/// `NumericTag.byteValue` (`ByteTag`, `ShortTag`, `IntTag`, `LongTag`,
/// `FloatTag`, `DoubleTag`): integers keep their low 8 bits, a float or double is floored
/// through `Mth.floor` first and then keeps its low 8 bits. `None` for a tag that is not a `NumericTag`.
fn numeric_byte(t: &Tag) -> Option<i8> {
    Some(match t {
        Tag::Byte(v) => *v,
        Tag::Short(v) => *v as i8,
        Tag::Int(v) => *v as i8,
        Tag::Long(v) => *v as i8,
        Tag::Float(v) => floor_i32(*v as f64) as i8,
        Tag::Double(v) => floor_i32(*v) as i8,
        _ => return None,
    })
}

/// `NumericTag.intValue` (`LongTag` keeps the low 32 bits; `FloatTag`/`DoubleTag`
/// are `Mth.floor`).
fn numeric_int(t: &Tag) -> Option<i32> {
    Some(match t {
        Tag::Byte(v) => *v as i32,
        Tag::Short(v) => *v as i32,
        Tag::Int(v) => *v,
        Tag::Long(v) => *v as i32,
        Tag::Float(v) => floor_i32(*v as f64),
        Tag::Double(v) => floor_i32(*v),
        _ => return None,
    })
}

/// `NumericTag.longValue`: a float truncates (`FloatTag`, `(long)value`), a double floors
/// (`DoubleTag`, `(long)Math.floor(value)`); both casts saturate and NaN is 0.
fn numeric_long(t: &Tag) -> Option<i64> {
    Some(match t {
        Tag::Byte(v) => *v as i64,
        Tag::Short(v) => *v as i64,
        Tag::Int(v) => *v as i64,
        Tag::Long(v) => *v,
        Tag::Float(v) => *v as i64,
        Tag::Double(v) => v.floor() as i64,
        _ => return None,
    })
}

fn numeric_as_i8(t: &Tag, old: i8) -> i8 {
    numeric_byte(t).unwrap_or(old)
}
fn numeric_as_i32(t: &Tag, old: i32) -> i32 {
    numeric_int(t).unwrap_or(old)
}
fn numeric_as_i64(t: &Tag, old: i64) -> i64 {
    numeric_long(t).unwrap_or(old)
}

/// `Node.createPreferredParentTag` (/////
/// ): the tag an intermediate node creates for the next node.
fn preferred_parent(node: &Node) -> Tag {
    match node {
        // `AllElementsNode` / `IndexedElementNode` / `MatchElementNode`
        // create a `ListTag`.
        Node::AllElements | Node::Indexed(_) | Node::MatchElement(_) => Tag::List(List::new()),
        // `CompoundChildNode` / `MatchObjectNode` / `MatchRootObjectNode`
        // create a `CompoundTag`.
        Node::CompoundChild(_) | Node::MatchObject(..) | Node::MatchRootObject(_) => {
            Tag::Compound(Compound::new())
        }
    }
}

/// `Node.setTag` (/////).
fn set_tag(node: &Node, parent: &mut Tag, make: &mut impl FnMut() -> Tag) -> usize {
    match node {
        // `AllElementsNode.setTag`.
        Node::AllElements => {
            let Some(mut col) = Col::of(parent) else { return 0 };
            let size = col.len();
            if size == 0 {
                return usize::from(col.add_tag(0, &make()));
            }
            let new_value = make();
            // `changedCount = size - count(newValue::equals)`.
            let equal = (0..size).filter(|i| col.get(*i) == new_value).count();
            let changed = size - equal;
            if changed == 0 {
                return 0;
            }
            col.clear();
            if !col.add_tag(0, &new_value) {
                return 0;
            }
            for i in 1..size {
                col.add_tag(i, &make());
            }
            changed
        }
        // `CompoundChildNode.setTag`.
        Node::CompoundChild(name) => {
            if let Tag::Compound(c) = parent {
                let new_value = make();
                let previous = c.insert(name.as_str(), new_value.clone());
                if previous.as_ref() != Some(&new_value) {
                    return 1;
                }
            }
            0
        }
        // `IndexedElementNode.setTag`.
        Node::Indexed(index) => {
            let Some(mut col) = Col::of(parent) else { return 0 };
            let size = col.len() as i64;
            let actual = if *index < 0 { size + *index as i64 } else { *index as i64 };
            if actual >= 0 && actual < size {
                let previous = col.get(actual as usize);
                let new_value = make();
                if new_value != previous && col.set_tag(actual as usize, &new_value) {
                    return 1;
                }
            }
            0
        }
        // `MatchElementNode.setTag`.
        Node::MatchElement(pattern) => {
            let Tag::List(list) = parent else { return 0 };
            let mut changed = 0;
            let size = list.0.len();
            if size == 0 {
                list.0.push(make());
                changed += 1;
            } else {
                for i in 0..size {
                    if pattern_matches(pattern, &list.0[i]) {
                        let new_value = make();
                        if new_value != list.0[i] {
                            list.0[i] = new_value;
                            changed += 1;
                        }
                    }
                }
            }
            changed
        }
        // `MatchObjectNode.setTag`.
        Node::MatchObject(name, pattern) => {
            if let Tag::Compound(c) = parent {
                let Some(current) = c.get(name).cloned() else { return 0 };
                if pattern_matches(pattern, &current) {
                    let new_value = make();
                    if new_value != current {
                        c.insert(name.as_str(), new_value);
                        return 1;
                    }
                }
            }
            0
        }
        // `MatchRootObjectNode.setTag` — always 0.
        Node::MatchRootObject(_) => 0,
    }
}

/// `Node.removeTag` (/////).
fn remove_tag(node: &Node, parent: &mut Tag) -> usize {
    match node {
        // `AllElementsNode.removeTag`.
        Node::AllElements => {
            let Some(mut col) = Col::of(parent) else { return 0 };
            let size = col.len();
            if size > 0 {
                col.clear();
                return size;
            }
            0
        }
        // `CompoundChildNode.removeTag`.
        Node::CompoundChild(name) => {
            if let Tag::Compound(c) = parent {
                if c.contains_key(name) {
                    c.remove(name);
                    return 1;
                }
            }
            0
        }
        // `IndexedElementNode.removeTag`.
        Node::Indexed(index) => {
            let Some(mut col) = Col::of(parent) else { return 0 };
            let size = col.len() as i64;
            let actual = if *index < 0 { size + *index as i64 } else { *index as i64 };
            if actual >= 0 && actual < size {
                col.remove(actual as usize);
                return 1;
            }
            0
        }
        // `MatchElementNode.removeTag` — descending index.
        Node::MatchElement(pattern) => {
            let Tag::List(list) = parent else { return 0 };
            let mut changed = 0;
            for i in (0..list.0.len()).rev() {
                if pattern_matches(pattern, &list.0[i]) {
                    list.0.remove(i);
                    changed += 1;
                }
            }
            changed
        }
        // `MatchObjectNode.removeTag`.
        Node::MatchObject(name, pattern) => {
            if let Tag::Compound(c) = parent {
                let hit = c.get(name).is_some_and(|t| pattern_matches(pattern, t));
                if hit {
                    c.remove(name);
                    return 1;
                }
            }
            0
        }
        // `MatchRootObjectNode.removeTag` — always 0.
        Node::MatchRootObject(_) => 0,
    }
}

/// `createTagPredicate` — `NbtUtils.compareNbt(pattern, tag, true)`
/// (`NbtUtils`): a partial-compound,
/// partial-list match.
fn pattern_matches(pattern: &Compound, tag: &Tag) -> bool {
    let Tag::Compound(actual) = tag else { return false };
    actual.len() >= pattern.len()
        && pattern
            .iter()
            .all(|(key, expected)| crate::compare::compare_nbt(expected, actual.get(key)))
}

// ---------------------------------------------------------------------------
// Tree walks (NbtPath.getOrCreateParents / set / remove)
// ---------------------------------------------------------------------------

/// `NbtPath.getOrCreateParents` + `set`'s target walk (
/// ): reach every parent of the last node, creating what is
/// missing, and hand each to `f` once.
fn walk_parents(
    root: &mut Tag,
    nodes: &[Node],
    i: usize,
    n: usize,
    f: &mut impl FnMut(&mut Tag),
) {
    if i >= n {
        return;
    }
    if i + 1 >= n {
        f(root);
        return;
    }
    let child = preferred_parent(&nodes[i + 1]);
    ensure_children(root, &nodes[i], &child);
    for_each_child_mut(root, &nodes[i], &mut |next| walk_parents(next, nodes, i + 1, n, f));
}

/// `NbtPath.remove`'s parent walk: the existing children only.
fn walk_existing(
    root: &mut Tag,
    nodes: &[Node],
    i: usize,
    n: usize,
    f: &mut impl FnMut(&mut Tag),
) {
    if i >= n {
        return;
    }
    if i + 1 >= n {
        f(root);
        return;
    }
    for_each_child_mut(root, &nodes[i], &mut |next| walk_existing(next, nodes, i + 1, n, f));
}

/// `NbtPath.getOrCreate`: `getOrCreateParents`, then the last
/// node's `getOrCreate` with `new_value`.
fn walk_get_or_create(
    root: &mut Tag,
    nodes: &[Node],
    i: usize,
    n: usize,
    new_value: &Tag,
    f: &mut impl FnMut(&mut Tag),
) {
    if i >= n {
        return;
    }
    if i + 1 >= n {
        ensure_children(root, &nodes[i], new_value);
        for_each_child_mut(root, &nodes[i], f);
        return;
    }
    let child = preferred_parent(&nodes[i + 1]);
    ensure_children(root, &nodes[i], &child);
    for_each_child_mut(root, &nodes[i], &mut |next| {
        walk_get_or_create(next, nodes, i + 1, n, new_value, f)
    });
}

// ---------------------------------------------------------------------------
// CollectionTag (CollectionTag — ListTag | ByteArrayTag | IntArrayTag |
// LongArrayTag)
// ---------------------------------------------------------------------------

/// Vanilla's `CollectionTag` over the four implementations.
enum Col<'a> {
    List(&'a mut List),
    Bytes(&'a mut Vec<i8>),
    Ints(&'a mut Vec<i32>),
    Longs(&'a mut Vec<i64>),
}

impl<'a> Col<'a> {
    fn of(tag: &'a mut Tag) -> Option<Col<'a>> {
        match tag {
            Tag::List(l) => Some(Col::List(l)),
            Tag::ByteArray(v) => Some(Col::Bytes(v)),
            Tag::IntArray(v) => Some(Col::Ints(v)),
            Tag::LongArray(v) => Some(Col::Longs(v)),
            _ => None,
        }
    }

    /// Read-only view for element access (`CollectionTag.get`).
    fn ro(tag: &'a Tag) -> Option<ColRo<'a>> {
        match tag {
            Tag::List(l) => Some(ColRo::List(l)),
            Tag::ByteArray(v) => Some(ColRo::Bytes(v)),
            Tag::IntArray(v) => Some(ColRo::Ints(v)),
            Tag::LongArray(v) => Some(ColRo::Longs(v)),
            _ => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Col::List(l) => l.0.len(),
            Col::Bytes(v) => v.len(),
            Col::Ints(v) => v.len(),
            Col::Longs(v) => v.len(),
        }
    }

    fn get(&self, i: usize) -> Tag {
        match self {
            Col::List(l) => l.0[i].clone(),
            Col::Bytes(v) => Tag::Byte(v[i]),
            Col::Ints(v) => Tag::Int(v[i]),
            Col::Longs(v) => Tag::Long(v[i]),
        }
    }

    /// Visit one element mutably; arrays round-trip through their numeric
    /// element tag (`IntArrayTag.setTag` coercion).
    fn with_element(&mut self, i: usize, f: &mut impl FnMut(&mut Tag)) {
        match self {
            Col::List(l) => f(&mut l.0[i]),
            Col::Bytes(v) => {
                let mut t = Tag::Byte(v[i]);
                f(&mut t);
                v[i] = numeric_as_i8(&t, v[i]);
            }
            Col::Ints(v) => {
                let mut t = Tag::Int(v[i]);
                f(&mut t);
                v[i] = numeric_as_i32(&t, v[i]);
            }
            Col::Longs(v) => {
                let mut t = Tag::Long(v[i]);
                f(&mut t);
                v[i] = numeric_as_i64(&t, v[i]);
            }
        }
    }

    /// `CollectionTag.setTag` (`ListTag.setTag` / array `setTag`).
    fn set_tag(&mut self, i: usize, tag: &Tag) -> bool {
        match self {
            Col::List(l) => {
                if i < l.0.len() {
                    l.0[i] = tag.clone();
                    true
                } else {
                    false
                }
            }
            Col::Bytes(v) => match tag {
                Tag::Byte(b) => {
                    v[i] = *b;
                    true
                }
                t if t.is_numeric() => {
                    v[i] = numeric_byte(t).unwrap();
                    true
                }
                _ => false,
            },
            Col::Ints(v) => match tag {
                Tag::Int(n) => {
                    v[i] = *n;
                    true
                }
                t if t.is_numeric() => {
                    v[i] = numeric_int(t).unwrap();
                    true
                }
                _ => false,
            },
            Col::Longs(v) => match tag {
                Tag::Long(n) => {
                    v[i] = *n;
                    true
                }
                t if t.is_numeric() => {
                    v[i] = numeric_long(t).unwrap();
                    true
                }
                _ => false,
            },
        }
    }

    /// `CollectionTag.addTag` (`ListTag.addTag` / array `ArrayUtils.add`).
    fn add_tag(&mut self, i: usize, tag: &Tag) -> bool {
        match self {
            Col::List(l) => {
                if i > l.0.len() {
                    return false;
                }
                l.0.insert(i, tag.clone());
                true
            }
            Col::Bytes(v) => {
                if i > v.len() || !tag.is_numeric() {
                    return false;
                }
                v.insert(i, numeric_byte(tag).unwrap());
                true
            }
            Col::Ints(v) => {
                if i > v.len() || !tag.is_numeric() {
                    return false;
                }
                v.insert(i, numeric_int(tag).unwrap());
                true
            }
            Col::Longs(v) => {
                if i > v.len() || !tag.is_numeric() {
                    return false;
                }
                v.insert(i, numeric_long(tag).unwrap());
                true
            }
        }
    }

    fn remove(&mut self, i: usize) {
        match self {
            Col::List(l) => {
                l.0.remove(i);
            }
            Col::Bytes(v) => {
                v.remove(i);
            }
            Col::Ints(v) => {
                v.remove(i);
            }
            Col::Longs(v) => {
                v.remove(i);
            }
        }
    }

    fn clear(&mut self) {
        match self {
            Col::List(l) => l.0.clear(),
            Col::Bytes(v) => v.clear(),
            Col::Ints(v) => v.clear(),
            Col::Longs(v) => v.clear(),
        }
    }
}

/// Read-only `CollectionTag` (`Node.getTag` needs no mutation).
enum ColRo<'a> {
    List(&'a List),
    Bytes(&'a Vec<i8>),
    Ints(&'a Vec<i32>),
    Longs(&'a Vec<i64>),
}

impl ColRo<'_> {
    fn len(&self) -> usize {
        match self {
            ColRo::List(l) => l.0.len(),
            ColRo::Bytes(v) => v.len(),
            ColRo::Ints(v) => v.len(),
            ColRo::Longs(v) => v.len(),
        }
    }

    fn get(&self, i: usize) -> Tag {
        match self {
            ColRo::List(l) => l.0[i].clone(),
            ColRo::Bytes(v) => Tag::Byte(v[i]),
            ColRo::Ints(v) => Tag::Int(v[i]),
            ColRo::Longs(v) => Tag::Long(v[i]),
        }
    }
}

// ---------------------------------------------------------------------------
// Parser (`NbtPathArgument.parse`/`parseNode`/`readObjectNode`)
// ---------------------------------------------------------------------------

/// `com.mojang.brigadier.StringReader` subset the path grammar uses.
struct Reader {
    c: Vec<char>,
    pos: usize,
}

impl Reader {
    fn new(s: &str) -> Reader {
        Reader { c: s.chars().collect(), pos: 0 }
    }

    fn can_read(&self) -> bool {
        self.pos < self.c.len()
    }

    fn peek(&self) -> char {
        self.c[self.pos]
    }

    fn skip(&mut self) {
        self.pos += 1;
    }

    fn skip_ws(&mut self) {
        while self.can_read() && self.peek().is_whitespace() {
            self.skip();
        }
    }

    /// `StringReader.expect(c)` — skip whitespace, then require `c`.
    fn expect(&mut self, ch: char) -> Result<(), String> {
        self.skip_ws();
        if !self.can_read() || self.peek() != ch {
            return Err(ERROR_INVALID_NODE.to_string());
        }
        self.skip();
        Ok(())
    }

    /// `StringReader.readInt`.
    fn read_int(&mut self) -> Result<i32, String> {
        self.skip_ws();
        let start = self.pos;
        if self.can_read() && self.peek() == '-' {
            self.skip();
        }
        while self.can_read() && self.peek().is_ascii_digit() {
            self.skip();
        }
        if self.pos == start {
            return Err(ERROR_INVALID_NODE.to_string());
        }
        self.slice(start, self.pos)
            .parse::<i32>()
            .map_err(|_| ERROR_INVALID_NODE.to_string())
    }

    /// `StringReader.readString` — a quoted string with escapes, or an
    /// unquoted run up to whitespace.
    fn read_string(&mut self) -> Result<String, String> {
        if self.can_read() && (self.peek() == '"' || self.peek() == '\'') {
            let quote = self.peek();
            self.skip();
            let mut out = String::new();
            while self.can_read() {
                let ch = self.peek();
                self.skip();
                if ch == '\\' {
                    if !self.can_read() {
                        break;
                    }
                    let esc = self.peek();
                    self.skip();
                    match esc {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        's' => out.push(' '),
                        other => out.push(other),
                    }
                    continue;
                }
                if ch == quote {
                    return Ok(out);
                }
                out.push(ch);
            }
            return Err(ERROR_INVALID_NODE.to_string());
        }
        let start = self.pos;
        while self.can_read() && !self.peek().is_whitespace() {
            self.skip();
        }
        Ok(self.slice(start, self.pos))
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.c[start.min(self.c.len())..end.min(self.c.len())].iter().collect()
    }
}

/// `NbtPathArgument.parseNode`.
fn parse_node(r: &mut Reader, first: bool) -> Result<Node, String> {
    match r.peek() {
        // `case '"', '\'' -> readObjectNode(reader, reader.readString())`.
        '"' | '\'' => {
            let name = r.read_string()?;
            read_object_node(r, name)
        }
        // `case '[' -> { | ] | <int> (…']')`.
        '[' => {
            r.skip();
            if !r.can_read() {
                // A truncated `[` — vanilla's `reader.peek()` would throw
                // an unchecked `StringIndexOutOfBoundsException` here; the
                // argument error is the useful answer.
                return Err(ERROR_INVALID_NODE.to_string());
            }
            let next = r.peek();
            if next == '{' {
                let pattern = read_compound(r)?;
                r.expect(']')?;
                Ok(Node::MatchElement(pattern))
            } else if next == ']' {
                r.skip();
                Ok(Node::AllElements)
            } else {
                let index = r.read_int()?;
                r.expect(']')?;
                Ok(Node::Indexed(index))
            }
        }
        // `case '{' -> MatchRootObjectNode` — the first node only.
        '{' => {
            if !first {
                return Err(ERROR_INVALID_NODE.to_string());
            }
            let pattern = read_compound(r)?;
            Ok(Node::MatchRootObject(pattern))
        }
        // `default -> readObjectNode(reader, readUnquotedName(reader))`.
        _ => {
            let name = read_unquoted_name(r)?;
            read_object_node(r, name)
        }
    }
}

/// `NbtPathArgument.readObjectNode`.
fn read_object_node(r: &mut Reader, name: String) -> Result<Node, String> {
    if name.is_empty() {
        return Err(ERROR_INVALID_NODE.to_string());
    }
    if r.can_read() && r.peek() == '{' {
        let pattern = read_compound(r)?;
        Ok(Node::MatchObject(name, pattern))
    } else {
        Ok(Node::CompoundChild(name))
    }
}

/// `readUnquotedName` + `isAllowedInUnquotedName`.
fn read_unquoted_name(r: &mut Reader) -> Result<String, String> {
    let start = r.pos;
    while r.can_read() && is_allowed_in_unquoted_name(r.peek()) {
        r.skip();
    }
    if r.pos == start {
        return Err(ERROR_INVALID_NODE.to_string());
    }
    Ok(r.slice(start, r.pos))
}

fn is_allowed_in_unquoted_name(c: char) -> bool {
    !matches!(c, ' ' | '"' | '\'' | '[' | ']' | '.' | '{' | '}')
}

/// `TagParser.parseCompoundAsArgument(reader)` — consume one balanced
/// `{…}` span (quotes respected) and parse it as SNBT.
fn read_compound(r: &mut Reader) -> Result<Compound, String> {
    let start = r.pos;
    if !r.can_read() || r.peek() != '{' {
        return Err(ERROR_INVALID_NODE.to_string());
    }
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    while r.can_read() {
        let ch = r.peek();
        r.skip();
        match quote {
            Some(q) => {
                if ch == '\\' {
                    if r.can_read() {
                        r.skip();
                    }
                } else if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let text = r.slice(start, r.pos);
                        return crate::snbt::parse_compound(&text)
                            .map_err(|_| ERROR_INVALID_NODE.to_string());
                    }
                }
                _ => {}
            },
        }
    }
    Err(ERROR_INVALID_NODE.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snbt::parse_compound;

    fn c(s: &str) -> Compound {
        parse_compound(s).expect("snbt")
    }

    /// The grammar's own examples (`NbtPathArgument.EXAMPLES`).
    #[test]
    fn parses_the_vanilla_examples() {
        for text in ["foo", "foo.bar", "foo[0]", "[0]", "[]", "{foo:bar}"] {
            let p = NbtPath::of(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(p.original(), text);
        }
        assert_eq!(NbtPath::of("foo").unwrap().nodes, vec![Node::CompoundChild("foo".into())]);
        assert_eq!(
            NbtPath::of("foo.bar").unwrap().nodes,
            vec![Node::CompoundChild("foo".into()), Node::CompoundChild("bar".into())]
        );
        assert_eq!(NbtPath::of("foo[0]").unwrap().nodes[1], Node::Indexed(0));
        assert_eq!(NbtPath::of("[]").unwrap().nodes, vec![Node::AllElements]);
        assert!(matches!(NbtPath::of("{foo:bar}").unwrap().nodes[0], Node::MatchRootObject(_)));
    }

    /// `parseNode`: quoted names, `bar{…}` and `[{…}]` filters
    /// .
    #[test]
    fn parses_quoted_and_filter_forms() {
        assert_eq!(NbtPath::of("\"a b\"").unwrap().nodes, vec![Node::CompoundChild("a b".into())]);
        assert_eq!(NbtPath::of("'a.b'").unwrap().nodes, vec![Node::CompoundChild("a.b".into())]);
        assert!(matches!(
            &NbtPath::of("foo{bar:1}").unwrap().nodes[0],
            Node::MatchObject(n, _) if n == "foo"
        ));
        assert!(matches!(
            NbtPath::of("list[{id:\"x\"}]").unwrap().nodes[1],
            Node::MatchElement(_)
        ));
        // A root `{…}` filter is only legal as the first node.
        assert!(NbtPath::of("foo.{bar:1}").is_err());
        // The parser stops at a space: `foo bar` is the path `foo`.
        assert_eq!(NbtPath::of("foo bar").unwrap().nodes.len(), 1);
    }

    /// `get` on compound children, list indices, `[]` and arrays
    /// (//).
    #[test]
    fn get_selects_vanilla_targets() {
        let root = Tag::Compound(c("{a:{b:7},list:[10,20,30]}"));
        assert_eq!(NbtPath::of("a.b").unwrap().get(&root).unwrap(), vec![Tag::Int(7)]);
        assert_eq!(NbtPath::of("list[1]").unwrap().get(&root).unwrap(), vec![Tag::Int(20)]);
        // Negative index counts from the end.
        assert_eq!(NbtPath::of("list[-1]").unwrap().get(&root).unwrap(), vec![Tag::Int(30)]);
        assert_eq!(
            NbtPath::of("list[]").unwrap().get(&root).unwrap(),
            vec![Tag::Int(10), Tag::Int(20), Tag::Int(30)]
        );
        // Int arrays are collection tags too (`CollectionTag`).
        let arr = Tag::Compound(c("{v:[I;4,5,6]}"));
        assert_eq!(NbtPath::of("v[2]").unwrap().get(&arr).unwrap(), vec![Tag::Int(6)]);
        assert_eq!(
            NbtPath::of("v[]").unwrap().get(&arr).unwrap(),
            vec![Tag::Int(4), Tag::Int(5), Tag::Int(6)]
        );
        // Out-of-range index selects nothing → not-found error naming the
        // original text up to the failing node (`createNotFoundException`).
        let err = NbtPath::of("list[3]").unwrap().get(&root).unwrap_err();
        assert!(err.starts_with(ERROR_NOTHING_FOUND), "{err}");
        // `createNotFoundException` names the original text up to and
        // including the node that matched nothing.
        assert_eq!(err.split('\u{0}').nth(1), Some("list[3]"));
    }

    /// `createNotFoundException` echoes the failing prefix (`NbtPathArgument`).
    /// The parser cursor counts characters, so a multibyte prefix must not be used as a
    /// Rust byte index. Vanilla 26.3 reports `Found no elements matching é` for `é.nope`.
    #[test]
    fn unicode_not_found_prefixes_are_char_safe() {
        let cases = [
            ("{}", "é.nope", "é"),
            ("{a:{}}", "a.é[0]", "a.é"),
            ("{\"é\":{}}", "é.nope", "é.nope"),
            ("{a:{\"é\":[1]}}", "a.é[9]", "a.é[9]"),
            ("{}", "😀.nope", "😀"),
            ("{a:{}}", "a.\"é b\".nope", "a.\"é b\""),
        ];
        for (root, text, prefix) in cases {
            let err = NbtPath::of(text).unwrap().get(&Tag::Compound(c(root))).unwrap_err();
            assert_eq!(err, format!("{ERROR_NOTHING_FOUND}\u{0}{prefix}"), "{text}");
        }
    }

    #[test]
    fn empty_path_set_and_remove_do_not_panic() {
        let path = NbtPath::of("").unwrap();
        let mut root = Tag::Compound(Compound::new());
        assert_eq!(path.set(&mut root, &Tag::Int(1)).unwrap(), 0);
        assert_eq!(path.remove(&mut root), 0);
    }

    /// `countMatching` returns 0 instead of erroring.
    #[test]
    fn count_matching_never_errors() {
        let root = Tag::Compound(c("{list:[1,2,3]}"));
        assert_eq!(NbtPath::of("list[]").unwrap().count_matching(&root), 3);
        assert_eq!(NbtPath::of("nope").unwrap().count_matching(&root), 0);
        assert_eq!(NbtPath::of("list[9]").unwrap().count_matching(&root), 0);
    }

    /// `set` creates intermediate tags (`getOrCreateParents`)
    /// and writes the leaf (`CompoundChildNode.setTag`).
    #[test]
    fn set_creates_parents_and_counts_changes() {
        let mut root = Tag::Compound(Compound::new());
        assert_eq!(NbtPath::of("a.b.c").unwrap().set(&mut root, &Tag::Int(5)).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{a:{b:{c:5}}}");
        // Setting the same value changes nothing.
        assert_eq!(NbtPath::of("a.b.c").unwrap().set(&mut root, &Tag::Int(5)).unwrap(), 0);
        // `[]` creates an element in an empty list.
        let mut root = Tag::Compound(c("{list:[]}"));
        assert_eq!(NbtPath::of("list[]").unwrap().set(&mut root, &Tag::Int(1)).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{list:[1]}");
        // `size - count(equal)`: [1,1,2] → 7 changes 3.
        let mut root = Tag::Compound(c("{list:[1,1,2]}"));
        assert_eq!(NbtPath::of("list[]").unwrap().set(&mut root, &Tag::Int(7)).unwrap(), 3);
        assert_eq!(root.to_snbt(), "{list:[7,7,7]}");
        // Indexed set only rewrites an existing element.
        let mut root = Tag::Compound(c("{list:[1,2]}"));
        assert_eq!(NbtPath::of("list[5]").unwrap().set(&mut root, &Tag::Int(9)).unwrap(), 0);
        assert_eq!(root.to_snbt(), "{list:[1,2]}");
    }

    /// `set` refuses a value nested past 512 levels
    /// (`isTooDeep(toAdd, estimatePathDepth)`).
    #[test]
    fn set_rejects_too_deep_values() {
        let mut deep = Tag::Int(1);
        for _ in 0..MAX_DEPTH {
            let mut inner = Compound::new();
            inner.insert("x", deep);
            deep = Tag::Compound(inner);
        }
        let mut root = Tag::Compound(Compound::new());
        let err = NbtPath::of("a").unwrap().set(&mut root, &deep).unwrap_err();
        assert_eq!(err, ERROR_DATA_TOO_DEEP);
    }

    /// `insert` at the head, tail and an explicit index, plus both error
    /// cases.
    #[test]
    fn insert_matches_vanilla_indices() {
        let mut root = Tag::Compound(c("{list:[1,2]}"));
        assert_eq!(NbtPath::of("list").unwrap().insert(0, &mut root, &[Tag::Int(0)]).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{list:[0,1,2]}");
        // `append` = `insert(-1, …)` → `size + index + 1` = the end.
        assert_eq!(NbtPath::of("list").unwrap().insert(-1, &mut root, &[Tag::Int(3)]).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{list:[0,1,2,3]}");
        assert_eq!(NbtPath::of("list").unwrap().insert(2, &mut root, &[Tag::Int(9)]).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{list:[0,1,9,2,3]}");
        // A missing path creates a list first (`getOrCreate(target,
        // ListTag::new)`).
        let mut root = Tag::Compound(Compound::new());
        assert_eq!(NbtPath::of("new").unwrap().insert(0, &mut root, &[Tag::Int(1)]).unwrap(), 1);
        assert_eq!(root.to_snbt(), "{new:[1]}");
        // Target that is not a collection.
        let mut root = Tag::Compound(c("{v:5}"));
        let err = NbtPath::of("v").unwrap().insert(0, &mut root, &[Tag::Int(1)]).unwrap_err();
        assert!(err.starts_with(ERROR_EXPECTED_LIST), "{err}");
        // Index past the end.
        let mut root = Tag::Compound(c("{list:[]}"));
        let err = NbtPath::of("list").unwrap().insert(5, &mut root, &[Tag::Int(1)]).unwrap_err();
        assert!(err.starts_with(ERROR_INVALID_INDEX), "{err}");
    }

    /// `remove` deletes matches and counts them.
    #[test]
    fn remove_deletes_matches() {
        let mut root = Tag::Compound(c("{a:1,b:{c:2},list:[1,2,3]}"));
        assert_eq!(NbtPath::of("a").unwrap().remove(&mut root), 1);
        assert_eq!(NbtPath::of("b.c").unwrap().remove(&mut root), 1);
        assert_eq!(NbtPath::of("list[1]").unwrap().remove(&mut root), 1);
        // `remove` does not prune the emptied parent compound (`b` stays).
        assert_eq!(root.to_snbt(), "{b:{},list:[1,3]}");
        // `[]` clears the whole collection (`AllElementsNode.removeTag`).
        assert_eq!(NbtPath::of("list[]").unwrap().remove(&mut root), 2);
        // `CollectionTag.clear` empties the list in place, so the
        // key survives with an empty list.
        assert_eq!(root.to_snbt(), "{b:{},list:[]}");
        // Nothing left to remove.
        assert_eq!(NbtPath::of("zzz").unwrap().remove(&mut root), 0);
    }

    /// `[{…}]` filters select matching list elements
    /// (`MatchElementNode`); `{…}` filters the root.
    #[test]
    fn filters_match_partial_compounds() {
        let mut root = Tag::Compound(c("{list:[{id:\"a\",n:1},{id:\"b\",n:2}]}"));
        assert_eq!(NbtPath::of("list[{id:\"b\"}]").unwrap().count_matching(&root), 1);
        assert_eq!(
            NbtPath::of("list[{id:\"b\"}]").unwrap().get(&root).unwrap(),
            vec![Tag::Compound(c("{id:\"b\",n:2}"))]
        );
        assert_eq!(NbtPath::of("list[{id:\"a\"}]").unwrap().remove(&mut root), 1);
        assert_eq!(root.to_snbt(), "{list:[{id:\"b\",n:2}]}");
        assert_eq!(NbtPath::of("{id:\"b\"}").unwrap().count_matching(&root), 0);
        let obj = Tag::Compound(c("{id:\"b\"}"));
        assert_eq!(NbtPath::of("{id:\"b\"}").unwrap().count_matching(&obj), 1);
        // `foo{…}` keeps the child only when it matches.
        let root = Tag::Compound(c("{foo:{x:1}}"));
        assert_eq!(NbtPath::of("foo{x:1}").unwrap().count_matching(&root), 1);
        assert_eq!(NbtPath::of("foo{x:2}").unwrap().count_matching(&root), 0);
        // A non-matching filter target is not overwritten by set
        // (`MatchObjectNode.setTag`).
        let mut root = Tag::Compound(c("{foo:{x:1}}"));
        assert_eq!(NbtPath::of("foo{x:2}").unwrap().set(&mut root, &Tag::Int(9)).unwrap(), 0);
        assert_eq!(root.to_snbt(), "{foo:{x:1}}");
    }

    /// Invalid grammar is `arguments.nbtpath.node.invalid`; the forms
    /// vanilla accepts (an empty path, a trailing `.`) still parse.
    #[test]
    fn invalid_paths_report_the_vanilla_error() {
        for bad in ["[", "[0", "foo[abc]", "foo[]]", "{", "foo[[0]]"] {
            assert_eq!(NbtPath::of(bad).unwrap_err(), ERROR_INVALID_NODE, "{bad}");
        }
        // An empty path has no nodes and selects the root itself
        // (`NbtPathArgument.parse` returns immediately).
        assert!(NbtPath::of("").unwrap().nodes.is_empty());
        assert_eq!(NbtPath::of("foo.").unwrap().nodes.len(), 1);
    }

    /// The depth caps on the stack the server's decode threads get
    /// (`run_on_decode_stack`). 511 nodes is the most `set` and `insert`
    /// accept: `estimatePathDepth` is `nodes.length` and `isTooDeep` refuses
    /// depth 512 (`NbtPathArgument`). A pattern
    /// nested 511 compounds deep is the SNBT cap (`snbt::MAX_DEPTH`, 512
    /// literal frames with the leaf), and it parses and matches a tag of that
    /// depth under `remove`'s parent walk; one more compound is refused.
    #[test]
    fn depth_caps_hold_on_a_decode_stack() {
        crate::run_on_decode_stack(|| {
            let mut root = Tag::Compound(Compound::new());
            let at_cap = vec!["a"; MAX_DEPTH - 1].join(".");
            assert_eq!(NbtPath::of(&at_cap).unwrap().set(&mut root, &Tag::Byte(1)), Ok(1));

            let over = NbtPath::of(&vec!["a"; MAX_DEPTH].join(".")).unwrap();
            assert_eq!(over.set(&mut root, &Tag::Byte(1)), Err(ERROR_DATA_TOO_DEEP.to_string()));
            assert_eq!(
                over.insert(0, &mut root, &[Tag::Byte(1)]),
                Err(ERROR_DATA_TOO_DEEP.to_string())
            );

            let pattern = |d: usize| format!("{}1b{}", "{a:".repeat(d), "}".repeat(d));
            let mut target = Tag::Byte(1);
            for _ in 0..MAX_DEPTH - 1 {
                let mut c = Compound::new();
                c.insert("a", target);
                target = Tag::Compound(c);
            }
            let mut top = Compound::new();
            top.insert("a", target);
            let mut root = Tag::Compound(top);
            let text = format!("a{}", pattern(MAX_DEPTH - 1));
            assert_eq!(NbtPath::of(&text).unwrap().remove(&mut root), 1);
            assert_eq!(NbtPath::of(&format!("a{}", pattern(MAX_DEPTH))).unwrap_err(), ERROR_INVALID_NODE);
        });
    }

    /// R6-73: an array element is stored through `NumericTag.byteValue/intValue/longValue`
    /// (`ByteArrayTag`, `IntArrayTag`, `LongArrayTag`): integers wrap
    /// (`(byte)(v & 0xFF)`, `(int)(v & -1L)`), floats and doubles floor through `Mth.floor`
    /// (`DoubleTag`); a float stored as a long truncates, a double floors (`FloatTag`).
    #[test]
    fn array_element_coercion_wraps_integers_and_floors_floats() {
        let set = |snbt: &str, path: &str, v: Tag| {
            let mut root = Tag::Compound(c(snbt));
            NbtPath::of(path).unwrap().set(&mut root, &v).unwrap();
            root.to_snbt()
        };
        // 300 & 0xFF = 44, -129 & 0xFF = 127, the low 32 bits of 2^32 + 5.
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Int(300)), "{b:[B;44B]}");
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Int(-129)), "{b:[B;127B]}");
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Long(256 + 7)), "{b:[B;7B]}");
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Short(-1000)), "{b:[B;24B]}");
        assert_eq!(set("{i:[I;0]}", "i[0]", Tag::Long((1 << 32) + 5)), "{i:[I;5]}");
        assert_eq!(set("{i:[I;0]}", "i[0]", Tag::Long(i64::MAX)), "{i:[I;-1]}");
        // `Mth.floor`: toward negative infinity, saturating at the int range; NaN is 0.
        assert_eq!(set("{i:[I;0]}", "i[0]", Tag::Double(-3.7)), "{i:[I;-4]}");
        assert_eq!(set("{i:[I;0]}", "i[0]", Tag::Float(-3.7)), "{i:[I;-4]}");
        assert_eq!(set("{i:[I;0]}", "i[0]", Tag::Double(1e20)), "{i:[I;2147483647]}");
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Double(-3.7)), "{b:[B;-4B]}");
        assert_eq!(set("{b:[B;0B]}", "b[0]", Tag::Double(300.5)), "{b:[B;44B]}");
        // A long keeps all 64 bits of a long (not an f64 round trip), floors a double, truncates a float.
        assert_eq!(
            set("{l:[L;0L]}", "l[0]", Tag::Long(9_007_199_254_740_993)),
            "{l:[L;9007199254740993L]}"
        );
        assert_eq!(set("{l:[L;0L]}", "l[0]", Tag::Double(-3.7)), "{l:[L;-4L]}");
        assert_eq!(set("{l:[L;0L]}", "l[0]", Tag::Float(-3.7)), "{l:[L;-3L]}");
        // `addTag` (insert) and `[]` (`AllElements`) take the same conversions.
        let mut root = Tag::Compound(c("{b:[B;1B]}"));
        NbtPath::of("b").unwrap().insert(0, &mut root, &[Tag::Int(300)]).unwrap();
        assert_eq!(root.to_snbt(), "{b:[B;44B,1B]}");
        let mut root = Tag::Compound(c("{i:[I;1,2]}"));
        NbtPath::of("i[]").unwrap().set(&mut root, &Tag::Double(-0.5)).unwrap();
        assert_eq!(root.to_snbt(), "{i:[I;-1,-1]}");
    }
}
