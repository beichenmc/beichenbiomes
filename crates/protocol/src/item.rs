//! Item stacks and the 26.1 data-component patch format.
//!
//! Ports `net.minecraft.world.item.ItemStack.STREAM_CODEC` /
//! `OPTIONAL_STREAM_CODEC`, `net.minecraft.core.component.DataComponentPatch`
//! (added/removed maps of component id -> value), `net.minecraft.network.
//! HashedStack`/`HashedPatchMap` (container_click), and the component codecs
//! from `net.minecraft.core.component.DataComponents` needed by Meetups.
//!
//! Wire rules (`DataComponentPatch.STREAM_CODEC`, DataComponentPatch):
//!   VarInt positiveCount | VarInt negativeCount |
//!   (VarInt typeId | value)* | VarInt typeId*
//! Both counts lead, and values are written by each component's own
//! *self-delimiting* stream codec — there is NO length prefix
//! (`DELIMITED_STREAM_CODEC`, which wraps values in
//! `registryFriendlyLengthPrefixed`, is only used by the untrusted
//! `ItemStack.OPTIONAL_UNTRUSTED_STREAM_CODEC` path).
//!
//! `ItemStack` itself: `VarInt count` then, when count > 0, `VarInt itemId`
//! (the raw `minecraft:item` protocol id — oracle-verified on `set_slot`:
//! cobblestone travels as 0x23, not holder-style id+1) and the patch.
//! Count 0 = empty, nothing else follows (ItemStack.OPTIONAL_STREAM_CODEC).

use mc_data::item::Item;
use mc_nbt::{Compound, List, Tag};
use uuid::Uuid;

use crate::nbt_helpers;
use crate::text::Text;
use crate::types::{read_utf8, write_utf8, Identifier, VarInt};
use crate::{Decode, DecodeError, Encode, NestGuard, MAX_INITIAL_LIST_CAPACITY};

// ---------------------------------------------------------------------------
// ItemStack
// ---------------------------------------------------------------------------

/// `ItemStack` on the wire. `count == 0` serializes as a lone `VarInt 0`.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemStack {
    pub item: Item,
    pub count: i32,
    pub patch: DataComponentPatch,
}

/// An optional stack (`ItemStack.OPTIONAL_STREAM_CODEC`). Creative client
/// writes use [`Slot::decode_untrusted`] instead: their component values are
/// length-delimited (`ItemStack.OPTIONAL_UNTRUSTED_STREAM_CODEC`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Slot(pub Option<ItemStack>);

impl ItemStack {
    pub fn is_empty(&self) -> bool {
        self.count <= 0
    }
}

impl Encode for ItemStack {
    /// Non-optional stack: count, item, patch (`ItemStack.STREAM_CODEC`).
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.count).encode(out);
        if self.count > 0 {
            // 26.1 oracle wire: `VarInt` raw item protocol id — `give
            // minecraft:cobblestone` (id 35) serializes as 0x23, verified
            // against the vanilla `set_slot` bytes (id+1 gives the next
            // registry entry, oak_planks — the item-holder `+1` does not
            // apply to item stacks on the wire).
            VarInt(self.item.0 as i32).encode(out);
            self.patch.encode(out);
        }
    }
}

impl Decode<'_> for ItemStack {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0;
        if count <= 0 {
            // A bare ItemStack with count<=0 is an air stack; vanilla throws
            // in ItemStack constructor; surface a clear error.
            return Err(DecodeError::Other(format!("non-optional ItemStack with count {count}")));
        }
        let item = Item(decode_item_id(r)?);
        let patch = DataComponentPatch::decode(r)?;
        Ok(ItemStack { item, count, patch })
    }
}

impl Encode for Slot {
    fn encode(&self, out: &mut Vec<u8>) {
        match &self.0 {
            None => VarInt(0).encode(out),
            Some(stack) => stack.encode(out),
        }
    }
}

impl Decode<'_> for Slot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0;
        if count <= 0 {
            return Ok(Slot(None));
        }
        let item = Item(decode_item_id(r)?);
        let patch = DataComponentPatch::decode(r)?;
        Ok(Slot(Some(ItemStack { item, count, patch })))
    }
}

impl Slot {
    /// `ItemStack.createOptionalStreamCodec`
    /// (`ItemStack`), with the untrusted
    /// component codec selected, wrapped by
    /// `validatedStreamCodec`. Used only for creative slot writes.
    pub fn decode_untrusted(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0;
        if count <= 0 {
            return Ok(Slot(None));
        }
        // `validatedStreamCodec` re-encodes through the persistent
        // codec, whose count is restricted to 1..99, independently of
        // max stack size.
        if count > 99 {
            return Err(DecodeError::InvalidLength { len: count, max: 99 });
        }
        let id = decode_item_id(r)?;
        if id == 0 || id as usize >= Item::count() {
            return Err(DecodeError::Other(format!("bad creative item registry id {id}")));
        }
        let patch = DataComponentPatch::decode_delimited(r)?;
        // The same persistent re-encode validates component codecs
        // and every nested template count; the untrusted stream codec itself
        // does not (`ItemStackTemplate`).
        validate_persistent_components(&patch)?;
        Ok(Slot(Some(ItemStack { item: Item(id), count, patch })))
    }

    /// `ItemStack.createOptionalStreamCodec`
    /// (`ItemStack`), untrusted variant.
    pub fn encode_untrusted(&self, out: &mut Vec<u8>) {
        match self.0.as_ref().filter(|s| !s.is_empty()) {
            None => VarInt(0).encode(out),
            Some(stack) => {
                VarInt(stack.count).encode(out);
                VarInt(stack.item.0 as i32).encode(out);
                stack.patch.encode_delimited(out);
            }
        }
    }
}

/// 26.1 wire carries the raw item protocol id (`ItemStack.encode`), e.g.
/// cobblestone = 35. `u16::MAX` bound matches the registry id space.
fn decode_item_id(r: &mut &[u8]) -> Result<u16, DecodeError> {
    let id = VarInt::decode(r)?.0;
    if id < 0 || id > u16::MAX as i32 {
        return Err(DecodeError::Other(format!("bad item registry id {id}")));
    }
    Ok(id as u16)
}

// ---------------------------------------------------------------------------
// DataComponentPatch
// ---------------------------------------------------------------------------

/// `DataComponentPatch`: added components (id -> value, insertion ordered)
/// and removed component ids.
///
/// Representation: the two vectors live behind `Option<Box<PatchInner>>` so an
/// empty patch (well over 95 % of stacks) costs one pointer instead of 48
/// bytes inline and dropping an empty stack allocates nothing. `PartialEq`,
/// `Debug` and the wire codec treat `None` and an empty box identically —
/// `DataComponentPatch::default() == DataComponentPatch::from_parts(vec![], vec![])`
/// and both encode as `0x00 0x00`
/// (`DataComponentPatch`).
#[derive(Clone, Default)]
pub struct DataComponentPatch {
    inner: Option<Box<PatchInner>>,
}

/// The map payload of a [`DataComponentPatch`], allocated on first write.
#[derive(Debug, Clone, PartialEq, Default)]
struct PatchInner {
    /// `(component_id, value)` in wire order.
    added: Vec<(i32, DataComponent)>,
    removed: Vec<i32>,
    /// Persistent components the typed codecs could not read, as `(NBT key, raw value)`: `minecraft:foo`, or
    /// `!minecraft:foo` for a removal marker. The lossless carrier: a disk load fills it and a disk save writes it
    /// back unchanged. It never reaches the wire or the container-click hash (see [`DataComponentPatch::opaque`]).
    /// An empty `Vec` does not allocate.
    opaque: Vec<(String, Tag)>,
}

/// Bare registry name of an NBT component key (`!minecraft:foo`, `minecraft:foo` and `foo` are all `foo`).
fn opaque_bare_name(key: &str) -> &str {
    let key = key.strip_prefix('!').unwrap_or(key);
    key.strip_prefix("minecraft:").unwrap_or(key)
}

impl DataComponentPatch {
    /// The empty patch — no allocation, no box.
    pub const EMPTY: DataComponentPatch = DataComponentPatch { inner: None };

    /// Added entries in wire order.
    pub fn added(&self) -> &[(i32, DataComponent)] {
        self.inner.as_deref().map(|i| i.added.as_slice()).unwrap_or(&[])
    }
    /// Removed component ids in wire order.
    pub fn removed(&self) -> &[i32] {
        self.inner.as_deref().map(|i| i.removed.as_slice()).unwrap_or(&[])
    }
    /// Mutable added list; allocates the inner map on first write.
    pub fn added_mut(&mut self) -> &mut Vec<(i32, DataComponent)> {
        &mut self.inner.get_or_insert_default().added
    }
    /// Mutable removed list; allocates the inner map on first write.
    pub fn removed_mut(&mut self) -> &mut Vec<i32> {
        &mut self.inner.get_or_insert_default().removed
    }
    /// `DataComponentPatch.isEmpty` — an empty box and `None` are both empty. A patch that only carries opaque
    /// components is not empty: it still has something to save.
    pub fn is_empty(&self) -> bool {
        self.inner.as_deref().map_or(true, |i| i.added.is_empty() && i.removed.is_empty() && i.opaque.is_empty())
    }
    /// Persistent components this build could not decode, as `(NBT key, raw value)`.
    ///
    /// Vanilla has no such list: `ItemStack.CODEC` rejects the whole stack for one bad component. The port keeps
    /// the raw value so a load/save cycle (a chest, a player inventory, a mob's equipment) never silently deletes
    /// it. Opaque components stay off the wire because the server cannot encode a value it cannot decode, and the
    /// client cannot decode an id or value it does not know; the container-click hash covers only
    /// [`added`](Self::added) and [`removed`](Self::removed), the same set the client was sent.
    pub fn opaque(&self) -> &[(String, Tag)] {
        self.inner.as_deref().map(|i| i.opaque.as_slice()).unwrap_or(&[])
    }
    /// Keep a component this build cannot decode (`key` as it appeared in NBT, with its `!` marker if any). A
    /// repeated key replaces the earlier value.
    pub fn push_opaque(&mut self, key: String, value: Tag) {
        let opaque = &mut self.inner.get_or_insert_default().opaque;
        match opaque.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = value,
            None => opaque.push((key, value)),
        }
    }
    /// Forget opaque entries for `name` (a typed write for the same component supersedes them).
    fn drop_opaque_named(&mut self, name: &str) {
        if let Some(inner) = self.inner.as_deref_mut() {
            if !inner.opaque.is_empty() {
                let bare = opaque_bare_name(name);
                inner.opaque.retain(|(k, _)| opaque_bare_name(k) != bare);
            }
        }
    }
    /// [`drop_opaque_named`](Self::drop_opaque_named) for a registry id. The name is only looked up when there is
    /// an opaque entry to compare it with.
    fn drop_opaque_id(&mut self, id: i32) {
        if let Some(inner) = self.inner.as_deref_mut() {
            if !inner.opaque.is_empty() {
                if let Some(full) = mc_data::components::name(id) {
                    let bare = opaque_bare_name(full);
                    inner.opaque.retain(|(k, _)| opaque_bare_name(k) != bare);
                }
            }
        }
    }
    /// A copy without the opaque components: exactly what the wire carries and the client can hash.
    pub fn without_opaque(&self) -> Self {
        Self::from_parts(self.added().to_vec(), self.removed().to_vec())
    }
    /// Whether [`wire_view`](Self::wire_view) would differ from `self`: an opaque component, a component the wire
    /// leaves out, or either of those in a nested stack. Allocates nothing.
    pub fn needs_wire_view(&self) -> bool {
        !self.opaque().is_empty() || self.added().iter().any(|(_, v)| !v.is_network_synced() || v.needs_wire_view())
    }
    /// Exactly what the client holds and hashes: no opaque components, no component the wire leaves out
    /// ([`DataComponent::is_network_synced`]), and the same rule applied to every nested stack template. Borrowed
    /// (no clone) when there is nothing to strip, which is nearly always.
    pub fn wire_view(&self) -> std::borrow::Cow<'_, Self> {
        if !self.needs_wire_view() {
            return std::borrow::Cow::Borrowed(self);
        }
        let added = self
            .added()
            .iter()
            .filter(|(_, v)| v.is_network_synced())
            .map(|(id, v)| (*id, v.wire_view().unwrap_or_else(|| v.clone())))
            .collect();
        std::borrow::Cow::Owned(Self::from_parts(added, self.removed().to_vec()))
    }
    /// Same opaque components, in any order. `ItemStack.isSameItemSameComponents` compares the whole component
    /// map, so two stacks that differ only in an opaque component are different stacks.
    pub fn same_opaque(&self, other: &Self) -> bool {
        let (a, b) = (self.opaque(), other.opaque());
        a.len() == b.len() && a.iter().all(|entry| b.contains(entry))
    }
    /// Build from decoded parts; an empty pair keeps `None` (no box).
    pub fn from_parts(added: Vec<(i32, DataComponent)>, removed: Vec<i32>) -> Self {
        if added.is_empty() && removed.is_empty() {
            Self::EMPTY
        } else {
            Self { inner: Some(Box::new(PatchInner { added, removed, opaque: Vec::new() })) }
        }
    }
    /// Take the added entries out, keeping the removed list if non-empty.
    pub fn take_added(&mut self) -> Vec<(i32, DataComponent)> {
        self.inner.as_deref_mut().map(|i| std::mem::take(&mut i.added)).unwrap_or_default()
    }

    /// First added value for `id`, if present.
    pub fn get(&self, id: i32) -> Option<&DataComponent> {
        self.added().iter().find(|(i, _)| *i == id).map(|(_, v)| v)
    }
    /// Added value for a named component, resolved through mc-data. Hot call sites pass a
    /// `mc_data::components` constant to [`get`](Self::get) instead.
    pub fn get_named(&self, name: &str) -> Option<&DataComponent> {
        // Nearly every stack has an empty patch: answer without resolving the name at all.
        if self.added().is_empty() {
            return None;
        }
        let id = component_id(name)?;
        self.get(id)
    }
    /// Insert or replace an added component by registry id (`mc_data::components::*`). Same effect as
    /// [`set_named`](Self::set_named) for that component.
    pub fn set(&mut self, id: i32, value: DataComponent) {
        self.drop_opaque_id(id);
        self.put(id, value);
    }
    /// Mark a component removed by registry id (`mc_data::components::*`). Same effect as
    /// [`remove_named`](Self::remove_named) for that component: records a `!component` removal
    /// marker in [`removed`](Self::removed). Use [`clear`](Self::clear) instead to drop a patch
    /// override and revert to the item's prototype default.
    pub fn remove(&mut self, id: i32) {
        self.drop_opaque_id(id);
        self.take(id);
    }
    /// Drop any patch override (added, removed, or opaque) for `id`, reverting to the item's
    /// prototype default without recording a `!component` removal marker.
    pub fn clear(&mut self, id: i32) {
        self.drop_opaque_id(id);
        self.forget(id);
    }
    /// Insert or replace an added component by name.
    pub fn set_named(&mut self, name: &str, value: DataComponent) -> bool {
        let Some(id) = component_id(name) else {
            return false;
        };
        self.drop_opaque_named(name);
        self.put(id, value);
        true
    }
    /// The typed write behind [`set`](Self::set) and [`set_named`](Self::set_named), after opaque cleanup.
    fn put(&mut self, id: i32, value: DataComponent) {
        self.removed_mut().retain(|i| *i != id);
        match self.added_mut().iter_mut().find(|(i, _)| *i == id) {
            Some((_, v)) => *v = value,
            None => self.added_mut().push((id, value)),
        }
    }
    /// Mark a named component removed (`!component`). Use [`clear_named`](Self::clear_named) to
    /// drop a patch override and revert to the item's prototype default.
    pub fn remove_named(&mut self, name: &str) -> bool {
        let Some(id) = component_id(name) else {
            return false;
        };
        self.drop_opaque_named(name);
        self.take(id);
        true
    }
    /// Drop any patch override (added, removed, or opaque) for a named component, reverting to the
    /// item's prototype default. Returns `false` if `name` is unknown.
    pub fn clear_named(&mut self, name: &str) -> bool {
        let Some(id) = component_id(name) else {
            return false;
        };
        self.drop_opaque_named(name);
        self.forget(id);
        true
    }
    /// The override drop behind [`clear`](Self::clear) and [`clear_named`](Self::clear_named), after opaque cleanup.
    fn forget(&mut self, id: i32) {
        let Some(inner) = self.inner.as_deref_mut() else {
            return;
        };
        inner.added.retain(|(i, _)| *i != id);
        inner.removed.retain(|i| *i != id);
        if inner.added.is_empty() && inner.removed.is_empty() && inner.opaque.is_empty() {
            self.inner = None;
        }
    }
    /// The removal behind [`remove`](Self::remove) and [`remove_named`](Self::remove_named), after opaque cleanup.
    fn take(&mut self, id: i32) {
        let inner = match self.inner.as_deref_mut() {
            Some(inner) => inner,
            // An empty patch only gains a removal entry: `retain` on an
            // absent added list is a no-op, so skip it — still one box.
            None => {
                self.inner = Some(Box::new(PatchInner { added: Vec::new(), removed: vec![id], opaque: Vec::new() }));
                return;
            }
        };
        inner.added.retain(|(i, _)| *i != id);
        if !inner.removed.contains(&id) {
            inner.removed.push(id);
        }
    }
    /// Convenience for `custom_name`/`item_name`/`lore` builders.
    pub fn custom_name(&mut self, text: Text) {
        self.set(comp::CUSTOM_NAME, DataComponent::Component(Box::new(text)));
    }
    pub fn item_name(&mut self, text: Text) {
        self.set(comp::ITEM_NAME, DataComponent::Component(Box::new(text)));
    }
}

impl PartialEq for DataComponentPatch {
    /// Content equality: `None` (never allocated) equals an empty box, so a decoded `0x00 0x00` patch compares equal
    /// to `default()`. Order does not matter: vanilla compares the component maps
    /// (`PatchedDataComponentMap.equals`, `ItemStack.isSameItemSameComponents`), so two stacks whose components were
    /// added in a different order are the same stack.
    fn eq(&self, other: &Self) -> bool {
        fn same_set<T: PartialEq>(a: &[T], b: &[T]) -> bool {
            a.len() == b.len() && a.iter().all(|x| b.contains(x))
        }
        same_set(self.added(), other.added()) && same_set(self.removed(), other.removed()) && same_set(self.opaque(), other.opaque())
    }
}

impl std::fmt::Debug for DataComponentPatch {
    /// Same shape as the old flat struct's derive — `DataComponentPatch {
    /// added: [...], removed: [...] }` — so log output and test panics stay
    /// readable and unchanged.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("DataComponentPatch");
        s.field("added", &self.added()).field("removed", &self.removed());
        if !self.opaque().is_empty() {
            s.field("opaque", &self.opaque());
        }
        s.finish()
    }
}

impl DataComponentPatch {
    /// `DataComponentPatch.DELIMITED_STREAM_CODEC`
    /// (`DataComponentPatch`).
    pub fn encode_delimited(&self, out: &mut Vec<u8>) {
        self.encode_with_delimiters(out, true);
    }

    /// `DataComponentPatch.createStreamCodec`
    /// (`DataComponentPatch`), using
    /// `ByteBufCodecs.lengthPrefixed` (`ByteBufCodecs`).
    pub fn decode_delimited(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Self::decode_with_delimiters(r, true)
    }

    fn encode_with_delimiters(&self, out: &mut Vec<u8>, delimited: bool) {
        let synced = || self.added().iter().filter(|(_, v)| v.is_network_synced());
        VarInt(synced().count() as i32).encode(out);
        VarInt(self.removed().len() as i32).encode(out);
        for (id, value) in synced() {
            VarInt(*id).encode(out);
            if delimited {
                // Reserve one length byte. Small component values need neither
                // a scratch allocation nor a copy; grow the prefix only if needed.
                let prefix = out.len();
                out.push(0);
                value.encode_typed(*id, out);
                let size = out.len() - prefix - 1;
                let width = ((usize::BITS - size.leading_zeros()).max(1) as usize).div_ceil(7);
                if width > 1 {
                    let end = out.len();
                    out.resize(end + width - 1, 0);
                    out.copy_within(prefix + 1..end, prefix + width);
                }
                let mut length = size;
                for i in 0..width {
                    out[prefix + i] = ((length & 0x7f) as u8) | if i + 1 < width { 0x80 } else { 0 };
                    length >>= 7;
                }
            } else {
                value.encode_typed(*id, out);
            }
        }
        for id in self.removed() {
            VarInt(*id).encode(out);
        }
    }

    fn decode_with_delimiters(r: &mut &[u8], delimited: bool) -> Result<Self, DecodeError> {
        let added_count = VarInt::decode(r)?.0;
        let removed_count = VarInt::decode(r)?.0;
        if !(0..=65536).contains(&added_count) {
            return Err(DecodeError::InvalidLength { len: added_count, max: 65536 });
        }
        if !(0..=65536).contains(&removed_count) {
            return Err(DecodeError::InvalidLength { len: removed_count, max: 65536 });
        }
        let mut added = Vec::with_capacity((added_count as usize).min(r.len()));
        // Component ids are registry ids (`decode_typed` refuses an unknown one), so a bitmask finds a repeat
        // without a scan. A patch is a map: a repeated id keeps the last value (`DataComponentPatch.STREAM_CODEC`
        // builds a `Reference2ObjectMap`), so an untrusted patch of 65536 entries stays as small as the registry.
        let mut seen_added: u128 = 0;
        for _ in 0..added_count {
            let id = VarInt::decode(r)?.0;
            let value = if delimited {
                let size = VarInt::decode(r)?.0;
                if size < 0 {
                    return Err(DecodeError::InvalidLength { len: size, max: i32::MAX });
                }
                let mut payload = crate::take(r, size as usize)?;
                // Netty advances over the whole slice, even if a component's
                // own codec leaves extension bytes unread.
                match DataComponent::decode_typed(id, &mut payload) {
                    Ok(value) => value,
                    // A component this port cannot represent (an adventure predicate with component matchers) is
                    // dropped, the stack kept: the length prefix lets the decoder skip the rest of the value.
                    // Untrusted input can repeat one up to 65536 times, so this only counts.
                    Err(DecodeError::SkippedComponent(_) | DecodeError::UnsupportedComponent(_)) => {
                        UNSUPPORTED_COMPONENT_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            } else {
                match DataComponent::decode_typed(id, r) {
                    Ok(value) => value,
                    // Fully read (only exact matchers, which are parsed and discarded): the reader is already at
                    // the next component, so it is dropped and the rest, nested stacks included, is kept.
                    Err(DecodeError::SkippedComponent(_)) => {
                        UNSUPPORTED_COMPONENT_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };
            let repeat = match 1u128.checked_shl(id as u32) {
                Some(bit) if id >= 0 => {
                    let repeat = seen_added & bit != 0;
                    seen_added |= bit;
                    repeat
                }
                _ => added.iter().any(|(i, _)| *i == id),
            };
            if repeat {
                if let Some(slot) = added.iter_mut().find(|(i, _)| *i == id) {
                    slot.1 = value;
                }
            } else {
                added.push((id, value));
            }
        }
        let mut removed = Vec::with_capacity((removed_count as usize).min(r.len()));
        let mut seen_removed: u128 = 0;
        for _ in 0..removed_count {
            // `holderRegistry(DATA_COMPONENT_TYPE)`: an id the registry lacks is refused, a repeat is one entry.
            let id = check_registry_id("minecraft:data_component_type", VarInt::decode(r)?.0)?;
            let repeat = match 1u128.checked_shl(id as u32) {
                Some(bit) => {
                    let repeat = seen_removed & bit != 0;
                    seen_removed |= bit;
                    repeat
                }
                None => removed.contains(&id),
            };
            if !repeat {
                removed.push(id);
            }
        }
        // One map holds both sections: `Removed.INSTANCE` for each removed id is put after the added values, so an id
        // in both ends up removed (`DataComponentPatch`).
        if !removed.is_empty() {
            added.retain(|(id, _)| !removed.contains(id));
        }
        Ok(Self::from_parts(added, removed))
    }
}

impl Encode for DataComponentPatch {
    fn encode(&self, out: &mut Vec<u8>) {
        self.encode_with_delimiters(out, false);
    }
}

impl Decode<'_> for DataComponentPatch {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Self::decode_with_delimiters(r, false)
    }
}

/// `DyeColor.getTextureDiffuseColor` in enum order (`DyeColor`).
pub const DYE_TEXTURE_DIFFUSE: [i32; 16] = [
    16383998, 16351261, 13061821, 3847130, 16701501, 8439583, 15961002, 4673362,
    10329495, 1481884, 8991416, 3949738, 8606770, 6192150, 11546150, 1908001,
];

/// `DyeColor.getFireworkColor` in enum order (`DyeColor`, the sixth column).
/// Not the texture colour: firework stars and their fades use these.
pub const DYE_FIREWORK_COLOR: [i32; 16] = [
    15790320, 15435844, 12801229, 6719955, 14602026, 4312372, 14188952, 4408131,
    11250603, 2651799, 8073150, 2437522, 5320730, 3887386, 11743532, 1973019,
];

/// `DyedItemColor.applyDyes(currentDye, dyes)` (`DyedItemColor`):
/// the mean of the current colour and the dyes, rescaled so its largest
/// channel equals the mean per-dye intensity. `current` is the stack's
/// `dyed_color` RGB and `dyes` are diffuse RGBs. `None` when there is nothing
/// to blend.
pub fn apply_dyes(current: Option<i32>, dyes: &[i32]) -> Option<i32> {
    let (mut red_total, mut green_total, mut blue_total, mut intensity_total, mut count) =
        (0i64, 0i64, 0i64, 0i64, 0i64);
    for rgb in current.into_iter().chain(dyes.iter().copied()) {
        let (r, g, b) = ((rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255);
        intensity_total += r.max(g).max(b) as i64;
        red_total += r as i64;
        green_total += g as i64;
        blue_total += b as i64;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let mut red = red_total / count;
    let mut green = green_total / count;
    let mut blue = blue_total / count;
    let average_intensity = intensity_total as f64 / count as f64;
    let result_intensity = red.max(green).max(blue) as f64;
    if result_intensity > 0.0 {
        red = (red as f64 * average_intensity / result_intensity) as i64;
        green = (green as f64 * average_intensity / result_intensity) as i64;
        blue = (blue as f64 * average_intensity / result_intensity) as i64;
    }
    Some((red as i32 & 255) << 16 | (green as i32 & 255) << 8 | (blue as i32 & 255))
}

/// Compile-time component ids: `item::comp::DAMAGE` is `mc_data::components::DAMAGE`.
pub use mc_data::components as comp;

/// Component name -> registry id for the `minecraft:data_component_type` registry, under both spellings (the
/// namespaced registry key and the bare name). One hash probe, no allocation: the lookup this replaces tried the
/// bare name, missed, then built `format!("minecraft:{name}")` on the heap for a second probe — on every call.
static COMPONENT_IDS: std::sync::LazyLock<rustc_hash::FxHashMap<&'static str, i32>> =
    std::sync::LazyLock::new(|| {
        let table = mc_data::registry::registry_table("minecraft:data_component_type")
            .expect("data_component_type registry");
        let mut ids = rustc_hash::FxHashMap::default();
        for &(name, id) in table.entries_by_name {
            ids.insert(name, id);
            if let Some(bare) = name.strip_prefix("minecraft:") {
                ids.insert(bare, id);
            }
        }
        ids
    });

/// Component registry id <-> name via `mc_data::registry`.
/// Accepts both `"minecraft:<name>"` and bare `"<name>"` (vanilla component
/// keys are namespaced; most call sites use the short form — without the
/// fallback every `get_named("potion_contents")`-style read misses and patch
/// overrides (splash potion contents, food, weapon, enchantments…) vanish).
pub fn component_id(name: &str) -> Option<i32> {
    COMPONENT_IDS.get(name).copied()
}
fn component_name(id: i32) -> Option<String> {
    mc_data::registry::entry_name("minecraft:data_component_type", id).map(|s| s.to_string())
}
fn short_name(full: &str) -> &str {
    full.strip_prefix("minecraft:").unwrap_or(full)
}

// ---------------------------------------------------------------------------
// Shared value codecs used by components and play packets
// ---------------------------------------------------------------------------

/// Registry reference of vanilla `ByteBufCodecs.holder(registry, direct)`:
/// `VarInt registry_id + 1`, where 0 means an inline value follows.
/// NOT for `ByteBufCodecs.holderRegistry`, which writes the plain entry id
/// (`Registry.asHolderIdMap` → `Registry.getId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryHolder {
    /// The raw protocol value (registry id + 1).
    pub holder_id: i32,
}

impl RegistryHolder {
    pub fn entry_id(&self) -> i32 {
        self.holder_id - 1
    }
    pub fn for_entry(entry_id: i32) -> Self {
        RegistryHolder { holder_id: entry_id + 1 }
    }
    /// Named registry + entry -> holder, resolved via mc-data.
    pub fn named(registry: &str, entry: &str) -> Self {
        let id = mc_data::registry::protocol_id(registry, entry).unwrap_or(-1);
        RegistryHolder { holder_id: id + 1 }
    }
}

impl Encode for RegistryHolder {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.holder_id).encode(out);
    }
}
impl Decode<'_> for RegistryHolder {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(RegistryHolder { holder_id: VarInt::decode(r)?.0 })
    }
}

/// `ByteBufCodecs.holder`: `VarInt 0` = direct inline value, `VarInt n>0` =
/// registry reference to entry `n-1`.
#[derive(Debug, Clone, PartialEq)]
pub enum Holder<T> {
    Direct(T),
    Reference(i32),
}

impl<T> Holder<T> {
    pub fn reference_entry(entry_id: i32) -> Self {
        Holder::Reference(entry_id + 1)
    }
    /// Decode with `direct` as the inline codec.
    pub fn decode_with<'a>(r: &mut &'a [u8], direct: impl Fn(&mut &'a [u8]) -> Result<T, DecodeError>) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        if id == 0 {
            Ok(Holder::Direct(direct(r)?))
        } else {
            Ok(Holder::Reference(id))
        }
    }
    /// Encode with `direct` as the inline codec.
    pub fn encode_with(&self, out: &mut Vec<u8>, direct: impl Fn(&T, &mut Vec<u8>)) {
        match self {
            Holder::Direct(v) => {
                VarInt(0).encode(out);
                direct(v, out);
            }
            Holder::Reference(id) => VarInt(*id).encode(out),
        }
    }
}

/// `ByteBufCodecs.holderSet`: `VarInt 0` = named tag + Identifier,
/// `VarInt n>0` = `n-1` holder ids, each a `holderRegistry` plain entry id
/// (ByteBufCodecs — the element codec is `holderRegistry`,
/// NOT `holder()`; no +1, no 0=inline arm inside the list).
#[derive(Debug, Clone, PartialEq)]
pub enum HolderSet {
    NamedTag(Identifier),
    /// Plain registry entry ids as read.
    Direct(Vec<i32>),
}

impl HolderSet {
    /// Direct set from registry entry ids (stored verbatim — plain ids).
    pub fn of_entries(entries: &[i32]) -> Self {
        HolderSet::Direct(entries.to_vec())
    }
}

impl Encode for HolderSet {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            HolderSet::NamedTag(tag) => {
                VarInt(0).encode(out);
                tag.encode(out);
            }
            HolderSet::Direct(ids) => {
                VarInt(ids.len() as i32 + 1).encode(out);
                for id in ids {
                    VarInt(*id).encode(out);
                }
            }
        }
    }
}
impl Decode<'_> for HolderSet {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let raw = VarInt::decode(r)?.0;
        if raw == 0 {
            return Ok(HolderSet::NamedTag(Identifier::decode(r)?));
        }
        let n = raw
            .checked_sub(1)
            .filter(|n| (0..=65536).contains(n))
            .ok_or(DecodeError::InvalidLength { len: raw, max: 65536 })?;
        let mut ids = Vec::with_capacity((n as usize).min(r.len()).min(crate::MAX_INITIAL_LIST_CAPACITY));
        for _ in 0..n {
            ids.push(VarInt::decode(r)?.0);
        }
        Ok(HolderSet::Direct(ids))
    }
}

/// `SoundEvent.STREAM_CODEC` (`ByteBufCodecs.holder(SOUND_EVENT, DIRECT)`):
/// `VarInt 0` + Identifier + optional range float, or `VarInt n>0` reference.
#[derive(Debug, Clone, PartialEq)]
pub enum SoundEvent {
    /// Registry holder id (`entry_id + 1`).
    Reference(i32),
    Direct { name: Identifier, fixed_range: Option<f32> },
}

impl SoundEvent {
    /// Registry reference for a named sound, via mc-data.
    ///
    /// A name the client's `minecraft:sound_event` registry does not hold has
    /// no wire form: `ByteBufCodecs.holder` writes `id + 1` for a reference and
    /// `0` followed by an inline `SoundEvent` otherwise, so emitting `0` for an
    /// unknown name makes the client read the *following* bytes (the sound
    /// source, the position) as an inline Identifier — `failed to decode packet
    /// clientbound/minecraft:sound`, and the player is kicked. The old
    /// `unwrap_or(-1)` did exactly that, silently, for every typo.
    ///
    /// Falls back to the inline form instead, which is valid for any name a
    /// resource pack could add (`SoundEvent.DIRECT_STREAM_CODEC`), and which
    /// `tests/sound_registry.rs` pins: every name the server emits must be in
    /// the vanilla registry, so a typo fails that test instead of a player.
    pub fn named(name: &str) -> Self {
        match mc_data::registry::protocol_id("minecraft:sound_event", name) {
            Some(id) => SoundEvent::Reference(id + 1),
            None => {
                // No `tracing` in this crate (it is a pure codec layer), so the
                // signal a caller gets is the inline form itself: the packet
                // still decodes on the client (no kick), and
                // `tests/sound_registry.rs` fails on any name the vanilla
                // registry does not hold.
                SoundEvent::Direct {
                    name: name.parse().unwrap_or_else(|_| {
                        "minecraft:entity.generic.hurt".parse().expect("valid identifier")
                    }),
                    fixed_range: None,
                }
            }
        }
    }
}

impl Encode for SoundEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            SoundEvent::Reference(id) => VarInt(*id).encode(out),
            SoundEvent::Direct { name, fixed_range } => {
                VarInt(0).encode(out);
                name.encode(out);
                match fixed_range {
                    Some(v) => {
                        true.encode(out);
                        v.encode(out);
                    }
                    None => false.encode(out),
                }
            }
        }
    }
}
impl Decode<'_> for SoundEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        if id == 0 {
            let name = Identifier::decode(r)?;
            let fixed_range = if bool::decode(r)? { Some(f32::decode(r)?) } else { None };
            Ok(SoundEvent::Direct { name, fixed_range })
        } else {
            // `ByteBufCodecs.holder(SOUND_EVENT, ..)`: `byIdOrThrow` refuses an id the registry lacks.
            check_wire_holder("minecraft:sound_event", id)?;
            Ok(SoundEvent::Reference(id))
        }
    }
}

/// `ResolvableInt` / `ResolvableFloat` (`ResolvableInt`, `ResolvableFloat`): a constant,
/// or a key of a context number provider. The wire form is `ByteBufCodecs.either` (`true` = constant, then the
/// value; `false` = the key as an Identifier).
#[derive(Debug, Clone, PartialEq)]
pub enum Resolvable<T> {
    Constant(T),
    Reference(Identifier),
}

/// `SignText` (`SignText`): four raw lines, four filtered lines (equal to the raw lines when the
/// wire omits them, `SignText`), the `DyeColor` id and the glowing flag.
#[derive(Debug, Clone, PartialEq)]
pub struct SignTextContent {
    pub messages: Vec<Text>,
    pub filtered_messages: Vec<Text>,
    /// `DyeColor` idMapper id.
    pub color: i32,
    pub has_glowing_text: bool,
}

/// `JukeboxSong` (`JukeboxSong`): the sound holder, description, length and comparator output.
#[derive(Debug, Clone, PartialEq)]
pub struct JukeboxSong {
    pub sound_event: SoundEvent,
    pub description: Text,
    pub length_in_seconds: f32,
    pub comparator_output: i32,
}

/// `BeehiveBlockEntity.Occupant` (`BeehiveBlockEntity`).
#[derive(Debug, Clone, PartialEq)]
pub struct BeeOccupant {
    /// `EntityType` registry id.
    pub entity_type: i32,
    /// The `TypedEntityData` tag, without its `id`.
    pub entity_tag: Compound,
    pub ticks_in_hive: i32,
    pub min_ticks_in_hive: i32,
}

/// `TrimMaterial` (`TrimMaterial`): the direct form of a `provides_trim_material` holder.
#[derive(Debug, Clone, PartialEq)]
pub struct TrimMaterialValue {
    /// `palette_id` (`TrimMaterial`).
    pub palette_id: Identifier,
    /// `description` (`TrimMaterial`).
    pub description: Text,
}

/// `PaintingVariant` (`PaintingVariant`): the direct form of a `painting/variant` holder.
#[derive(Debug, Clone, PartialEq)]
pub struct PaintingVariantValue {
    pub width: i32,
    pub height: i32,
    pub asset_id: Identifier,
    pub title: Option<Text>,
    pub author: Option<Text>,
}

/// `EquipmentSlot` (`ClientboundSetEquipmentPacket` wire form: the slot byte
/// is `EquipmentSlot.ordinal()` with the `0x80` continuation bit OR'd on
/// every entry but the last — `ClientboundSetEquipmentPacket`.
/// Ordinals are declaration order: MAINHAND 0, OFFHAND 1, FEET 2, LEGS 3,
/// CHEST 4, HEAD 5, BODY 6, SADDLE 7 — NOT the explicit `id` fields
/// (MAINHAND 0, FEET 1, LEGS 2, CHEST 3, HEAD 4, OFFHAND 5, BODY 6,
/// SADDLE 7) used by `EquipmentSlot.STREAM_CODEC` (= `idMapper(BY_ID,
/// s -> s.id)`, `ByteBufCodecs`, VarInt) for components like
/// `equippable.slot` and `attribute_modifiers.slot` (`EquipmentSlot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipmentSlot {
    MainHand,
    OffHand,
    Feet,
    Legs,
    Chest,
    Head,
    Body,
    Saddle,
}

impl EquipmentSlot {
    /// Explicit `id` (`STREAM_CODEC` wire value — VarInt in components).
    pub fn to_id(self) -> i32 {
        match self {
            Self::MainHand => 0,
            Self::Feet => 1,
            Self::Legs => 2,
            Self::Chest => 3,
            Self::Head => 4,
            Self::OffHand => 5,
            Self::Body => 6,
            Self::Saddle => 7,
        }
    }
    pub fn from_id(id: i32) -> Option<Self> {
        Some(match id {
            0 => Self::MainHand,
            1 => Self::Feet,
            2 => Self::Legs,
            3 => Self::Chest,
            4 => Self::Head,
            5 => Self::OffHand,
            6 => Self::Body,
            7 => Self::Saddle,
            _ => return None,
        })
    }
    /// `ClientboundSetEquipmentPacket` slot byte: the enum ordinal
    /// (`write`: `slotType.ordinal()`, `read`: `EquipmentSlot.VALUES.get(..)`
    /// — `ClientboundSetEquipmentPacket`).
    pub fn to_ordinal(self) -> i32 {
        match self {
            Self::MainHand => 0,
            Self::OffHand => 1,
            Self::Feet => 2,
            Self::Legs => 3,
            Self::Chest => 4,
            Self::Head => 5,
            Self::Body => 6,
            Self::Saddle => 7,
        }
    }
    pub fn from_ordinal(id: i32) -> Option<Self> {
        Some(match id {
            0 => Self::MainHand,
            1 => Self::OffHand,
            2 => Self::Feet,
            3 => Self::Legs,
            4 => Self::Chest,
            5 => Self::Head,
            6 => Self::Body,
            7 => Self::Saddle,
            _ => return None,
        })
    }
}

impl Encode for EquipmentSlot {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.to_id()).encode(out);
    }
}
impl Decode<'_> for EquipmentSlot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Self::from_id(VarInt::decode(r)?.0)
            .ok_or_else(|| DecodeError::Other("bad equipment slot".into()))
    }
}

/// `EquipmentSlotGroup` (EquipmentSlotGroup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipmentSlotGroup {
    Any,
    MainHand,
    OffHand,
    Hand,
    Feet,
    Legs,
    Chest,
    Head,
    Armor,
    Body,
    Saddle,
}

impl EquipmentSlotGroup {
    pub fn to_id(self) -> i32 {
        match self {
            Self::Any => 0,
            Self::MainHand => 1,
            Self::OffHand => 2,
            Self::Hand => 3,
            Self::Feet => 4,
            Self::Legs => 5,
            Self::Chest => 6,
            Self::Head => 7,
            Self::Armor => 8,
            Self::Body => 9,
            Self::Saddle => 10,
        }
    }
    pub fn from_id(id: i32) -> Option<Self> {
        Some(match id {
            0 => Self::Any,
            1 => Self::MainHand,
            2 => Self::OffHand,
            3 => Self::Hand,
            4 => Self::Feet,
            5 => Self::Legs,
            6 => Self::Chest,
            7 => Self::Head,
            8 => Self::Armor,
            9 => Self::Body,
            10 => Self::Saddle,
            _ => return None,
        })
    }
    /// Vanilla `EquipmentSlotGroup` serialized name (`getSerializedName`,
    /// EquipmentSlotGroup — the `slot` string in
    /// `attribute_modifiers` entries).
    pub fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::MainHand => "mainhand",
            Self::OffHand => "offhand",
            Self::Hand => "hand",
            Self::Feet => "feet",
            Self::Legs => "legs",
            Self::Chest => "chest",
            Self::Head => "head",
            Self::Armor => "armor",
            Self::Body => "body",
            Self::Saddle => "saddle",
        }
    }
    /// Parse a vanilla `EquipmentSlotGroup` serialized name (as in
    /// `attribute_modifiers[].slot` SNBT — `CODEC` is name-keyed, only
    /// `STREAM_CODEC` uses the idMapper above).
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "any" => Self::Any,
            "mainhand" => Self::MainHand,
            "offhand" => Self::OffHand,
            "hand" => Self::Hand,
            "feet" => Self::Feet,
            "legs" => Self::Legs,
            "chest" => Self::Chest,
            "head" => Self::Head,
            "armor" => Self::Armor,
            "body" => Self::Body,
            "saddle" => Self::Saddle,
            _ => return None,
        })
    }
}
impl Encode for EquipmentSlotGroup {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.to_id()).encode(out);
    }
}
impl Decode<'_> for EquipmentSlotGroup {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Self::from_id(VarInt::decode(r)?.0)
            .ok_or_else(|| DecodeError::Other("bad equipment slot group".into()))
    }
}

/// `MobEffectInstance` (`MobEffectInstance.STREAM_CODEC`): plain
/// `minecraft:mob_effect` entry id (holderRegistry, NO +1) + recursive
/// Details {VarInt amplifier, VarInt duration, bool ambient,
/// bool showParticles, bool showIcon, optional hiddenEffect}.
#[derive(Debug, Clone, PartialEq)]
pub struct MobEffectInstance {
    /// Plain entry id into `minecraft:mob_effect`.
    pub effect: i32,
    pub amplifier: i32,
    pub duration: i32,
    pub ambient: bool,
    pub show_particles: bool,
    pub show_icon: bool,
    /// Details-only nested instance (`effect` == -1 inside nested boxes).
    pub hidden_effect: Option<Box<MobEffectInstance>>,
}

thread_local! {
    /// Open `MobEffectInstance.Details` decodes on this thread.
    static EFFECT_DETAIL_NEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Vanilla's Details stream codec is recursive but has no depth operation
/// (`MobEffectInstance`,
/// `StreamCodec`). Keep the same
/// defensive nesting policy as `ItemStackTemplate`: a client-controlled
/// `hiddenEffect` chain fails in bounded time instead of exhausting the stack.
const MAX_EFFECT_DETAIL_NEST: u32 = 64;

impl MobEffectInstance {
    /// Encode the `Details` portion (after the leading mob_effect holder).
    pub fn encode_details(&self, out: &mut Vec<u8>) {
        VarInt(self.amplifier).encode(out);
        VarInt(self.duration).encode(out);
        self.ambient.encode(out);
        self.show_particles.encode(out);
        self.show_icon.encode(out);
        match &self.hidden_effect {
            Some(e) => {
                true.encode(out);
                e.encode_details(out);
            }
            None => false.encode(out),
        }
    }
    /// Decode `Details` only (used for recursive `hiddenEffect`).
    ///
    /// The optional child is another Details value, not another effect id
    /// (`MobEffectInstance`).
    pub fn decode_details(r: &mut &[u8]) -> Result<MobEffectInstance, DecodeError> {
        let _nest = NestGuard::enter(&EFFECT_DETAIL_NEST, MAX_EFFECT_DETAIL_NEST, "mob effect details")?;
        // `MobEffectInstance` clamps the constructor argument to 0..=255
        // (`MobEffectInstance`), after
        // the untrusted stream codec has read its bare VarInt.
        let amplifier = VarInt::decode(r)?.0.clamp(0, 255);
        let duration = VarInt::decode(r)?.0;
        let ambient = bool::decode(r)?;
        let show_particles = bool::decode(r)?;
        let show_icon = bool::decode(r)?;
        let hidden_effect = if bool::decode(r)? {
            Some(Box::new(Self::decode_details(r)?))
        } else {
            None
        };
        Ok(MobEffectInstance {
            effect: -1,
            amplifier,
            duration,
            ambient,
            show_particles,
            show_icon,
            hidden_effect,
        })
    }
}

impl Encode for MobEffectInstance {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.effect).encode(out);
        self.encode_details(out);
    }
}
impl Decode<'_> for MobEffectInstance {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let effect = check_registry_id("minecraft:mob_effect", VarInt::decode(r)?.0)?;
        let mut this = Self::decode_details(r)?;
        this.effect = effect;
        Ok(this)
    }
}

// ---------------------------------------------------------------------------
// DataComponent — typed values for the components Meetups needs
// ---------------------------------------------------------------------------

/// `MapDecorations.Entry` (`MapDecorations`): the decoration type (its
/// `minecraft:map_decoration_type` registry id), the position and the rotation.
#[derive(Debug, Clone, PartialEq)]
pub struct MapDecorationEntry {
    pub type_id: i32,
    pub x: f64,
    pub z: f64,
    pub rotation: f32,
}

/// A decoded data-component value. Variants are keyed by *component name*
/// (`minecraft:`-stripped); `DataComponentPatch` stores them next to the
/// registry id. `Opaque` holds the raw (length-delimited) value bytes for
/// known-but-unimplemented components; truly unknown ids fail decode.
#[derive(Debug, Clone, PartialEq)]
pub enum DataComponent {
    /// VarInt (`max_stack_size`, `max_damage`, `damage`, `repair_cost`,
    /// `additional_trade_cost`, `ominous_bottle_amplifier`).
    Int(i32),
    /// Float (`minimum_attack_charge`, `potion_duration_scale`).
    Float(f32),
    /// Bool (`enchantment_glint_override`).
    Bool(bool),
    /// 0-byte unit (`unbreakable`, `creative_slot_lock`, `glider`).
    Unit,
    /// Text component (`custom_name`, `item_name`).
    Component(Box<Text>),
    /// Identifier (`item_model`, `tooltip_style`, `note_block_sound`).
    Identifier(Identifier),
    /// `lore`: list of components (max 256).
    Lore(Vec<Text>),
    /// `rarity` idMapper (0-3).
    Rarity(i32),
    /// `enchantments` / `stored_enchantments`: (plain `minecraft:enchantment`
    /// synced-registry id, level) — `ItemEnchantments.STREAM_CODEC` writes each
    /// id via `holderRegistry` (raw id, no +1).
    Enchantments(Vec<(i32, i32)>),
    /// `attribute_modifiers`.
    AttributeModifiers(Vec<AttributeModifierEntry>),
    /// `custom_model_data`.
    CustomModelData(CustomModelData),
    /// `tooltip_display` (26.4 added `split_lines`, default `true`).
    TooltipDisplay { split_lines: bool, hide_tooltip: bool, hidden_components: Vec<i32> },
    /// `food`.
    Food { nutrition: i32, saturation: f32, can_always_eat: bool },
    /// `consumable`.
    Consumable(Consumable),
    /// `use_cooldown`.
    UseCooldown { seconds: f32, cooldown_group: Option<Identifier> },
    /// `use_remainder`: one item stack template.
    UseRemainder(Box<ItemStackTemplate>),
    /// `sulfur_cube_content` (`item/component/SulfurCubeContent`):
    /// one item stack template (the absorbed block/item stack).
    SulfurCubeContent(Box<ItemStackTemplate>),
    /// `tool`.
    Tool(Tool),
    /// `weapon`.
    Weapon { item_damage_per_attack: i32, disable_blocking_for_seconds: f32 },
    /// `equippable`.
    Equippable(Equippable),
    /// `dyed_color` (RGB int).
    DyedColor(i32),
    /// `map_color`.
    MapColor(i32),
    /// `map_id` (VarInt).
    MapId(i32),
    /// `recipes` (`DataComponents.RECIPES`, `DataComponents`): the
    /// `resource_location` list of recipe keys a `minecraft:knowledge_book`
    /// unlocks. Persistent only (`b.persistent(...)` with no
    /// `networkSynchronized`), so it never appears on the wire — and a
    /// knowledge book is consumed by `KnowledgeBookItem.use`, which reads the
    /// component server-side.
    Recipes(Vec<String>),
    /// `map_decorations` (`MapDecorations`, `MapDecorations`): the icons a map
    /// item carries, e.g. the exploration map's target (`MapItemSavedData.addTargetDecoration`,
    /// `MapItemSavedData`). Persistent-only (`DataComponents.MAP_DECORATIONS` has
    /// no stream codec, `DataComponents`), so it is never written to the wire.
    MapDecorations(Vec<(String, MapDecorationEntry)>),
    /// `map_post_processing` (`MapPostProcessing`, `LOCK` 0 / `SCALE` 1, a VarInt id,
    /// `MapPostProcessing`), applied by the cartography table's result.
    MapPostProcessing(i32),
    /// `dye` (DyeColor idMapper id, 0-15).
    Dye(i32),
    /// `banner_patterns` (`BannerPatternLayers`: list of
    /// `(banner_pattern holder id, dye color id)`).
    BannerPatterns(Vec<(i32, i32)>),
    /// `base_color` (`DataComponents.BASE_COLOR`, a `DyeColor` idMapper id): the
    /// shield's base colour, set by `ShieldDecorationRecipe.assemble`.
    BaseColor(i32),
    /// `potion_contents`.
    PotionContents(PotionContents),
    /// `charged_projectiles` / `bundle_contents`: item stack templates.
    ItemStackTemplates(Vec<ItemStackTemplate>),
    /// `container` (ItemContainerContents): list(256) of optional templates.
    ContainerContents(Vec<Option<ItemStackTemplate>>),
    /// `lodestone_tracker` (`LodestoneTracker`).
    LodestoneTracker(LodestoneTracker),
    /// `profile` (player head).
    Profile(ResolvableProfile),
    /// `blocks_attacks` (shields).
    BlocksAttacks(BlocksAttacks),
    /// `entity_data`: plain `minecraft:entity_type` entry id
    /// (`ByteBufCodecs.registry`, NOT a holder) + entity compound.
    EntityData { entity_type: i32, tag: Compound },
    /// NBT-backed components whose vanilla network codec is NBT:
    /// `custom_data` (COMPOUND_TAG) and `bucket_entity_data`. `entity_data`
    /// carries its entity-type id as a plain `registry()` VarInt (NOT NBT);
    /// every other component has a structured `networkSynchronized` codec
    /// and MUST NOT be encoded here (see `tag_to_component` fallback).
    Nbt(Tag),
    /// `can_place_on` / `can_break` (`AdventureModePredicate`, `AdventureModePredicate`): the
    /// predicate list in its NBT form. Network-synchronized (`DataComponents`): the wire codec
    /// is [`crate::adventure_predicate`], which leaves a predicate it cannot write (component matchers) off
    /// the wire (see `is_network_synced`).
    AdventureModePredicate(Tag),
    /// `death_protection` — ConsumeEffect list.
    DeathProtection(Vec<ConsumeEffect>),
    /// `swing_animation` — SwingAnimation{type id, duration}.
    SwingAnimation { animation: i32, duration: i32 },
    /// `fireworks` (`Fireworks.STREAM_CODEC`): flight duration + explosions.
    Fireworks(Fireworks),
    /// `firework_explosion` — one explosion (the star component;
    /// `DataComponents`, `FireworkExplosion.STREAM_CODEC`).
    FireworkExplosion(FireworkExplosion),
    /// `written_book_content` (`DataComponents`).
    WrittenBookContent(WrittenBookContent),
    /// `writable_book_content` (`DataComponents`).
    WritableBookContent(WritableBookContent),
    /// `trim` (`DataComponents`).
    ArmorTrim(ArmorTrim),
    /// `pot_decorations` (`.vanilla-26.3/src/PotDecorations`):
    /// the back, left, right and front sides as optional `ItemStackTemplate`s
    /// (item id, count, patch); `None` is an absent sherd. 26.3 wires four
    /// `ByteBufCodecs.optional` templates; 26.2 wrote one `list(4)`
    /// of item ids.
    PotDecorations([Option<ItemStackTemplate>; 4]),
    /// `suspicious_stew_effects` (`SuspiciousStewEffects`, its
    /// `STREAM_CODEC` and entry codec): `(mob_effect registry id, duration
    /// ticks)` pairs.
    SuspiciousStewEffects(Vec<(i32, i32)>),
    /// `instrument` (`InstrumentComponent`, `InstrumentComponent`):
    /// `Instrument.STREAM_CODEC` is a holder over the synced
    /// `minecraft:instrument` registry, written as `VarInt(id + 1)` (0 =
    /// direct value). The field holds the plain registry id; the direct form
    /// is not produced by vanilla items and decodes to `-1`.
    Instrument(i32),
    /// `container_loot` (`SeededContainerLoot`): persistent-only, so it never reaches the wire.
    ContainerLoot { loot_table: Identifier, seed: i64 },
    /// `use_effects` (`UseEffects`).
    UseEffects { can_sprint: bool, interact_vibrations: bool, speed_multiplier: f32 },
    /// `attack_range` (`AttackRange`): six floats in record order.
    AttackRange {
        min_reach: f32,
        max_reach: f32,
        min_creative_reach: f32,
        max_creative_reach: f32,
        hitbox_margin: f32,
        mob_factor: f32,
    },
    /// `enchantable` (`Enchantable`): VarInt value.
    Enchantable(i32),
    /// `villager_food` (`VillagerFood`): VarInt nutrition.
    VillagerFood(i32),
    /// `damage_resistant` (`DamageResistant`): `holderSet(DAMAGE_TYPE)`.
    DamageResistant(HolderSet),
    /// `repairable` (`Repairable`): `holderSet(ITEM)`.
    Repairable(HolderSet),
    /// `provides_banner_patterns` (`DataComponents`): `holderSet(BANNER_PATTERN)`.
    ProvidesBannerPatterns(HolderSet),
    /// `mob_visibility` (`MobVisibility`): entity-type holder set and visibility.
    MobVisibility { targeting_entity_types: HolderSet, visibility: f32 },
    /// `piercing_weapon` (`PiercingWeapon`): two bools, then two optional sound holders.
    PiercingWeapon {
        deals_knockback: bool,
        dismounts: bool,
        sound: Option<SoundEvent>,
        hit_sound: Option<SoundEvent>,
    },
    /// `kinetic_weapon` (`KineticWeapon`): the spear's held-use charge.
    KineticWeapon(KineticWeaponComponent),
    /// `break_sound` (`DataComponents`): a `SoundEvent` holder.
    BreakSound(SoundEvent),
    /// `jukebox_playable` (`JukeboxPlayable`): a `JukeboxSong` holder.
    JukeboxPlayable(Holder<JukeboxSong>),
    /// `block_state` (`BlockItemStateProperties`): `(property, value)` pairs in wire order.
    BlockItemState(Vec<(String, String)>),
    /// `block_entity_data` (`DataComponents`): VarInt `BlockEntityType` id and network NBT.
    BlockEntityData { block_entity_type: i32, tag: Compound },
    /// `bees` (`Bees`).
    Bees(Vec<BeeOccupant>),
    /// `sign_text_front` / `sign_text_back` (`SignText`).
    SignText(SignTextContent),
    /// `compostable` (`Compostable`).
    Compostable(Resolvable<i32>),
    /// `cooking_fuel` (`CookingFuel`).
    CookingFuel { burn_time: Resolvable<i32>, speed_multiplier: Resolvable<f32> },
    /// `brewing_fuel` (`BrewingFuel`).
    BrewingFuel { uses: Resolvable<i32>, speed_multiplier: Resolvable<f32> },
    /// `DyeColor` idMapper VarInt: `wolf/collar`, `cat/collar`, `sheep/color`, `shulker/color`,
    /// `tropical_fish/base_color`, `tropical_fish/pattern_color`, `cushion/color` (`DataComponents`).
    DyeColorValue(i32),
    /// Animal variant enum idMapper VarInt: `fox/variant`, `salmon/size`, `parrot/variant`,
    /// `tropical_fish/pattern` (packed id), `mooshroom/variant`, `rabbit/variant`, `llama/variant`,
    /// `axolotl/variant`, `horse/variant` (`DataComponents`).
    VariantId(i32),
    /// `ByteBufCodecs.holderRegistry` plain VarInt entry id: `villager/variant`, `wolf/variant`,
    /// `wolf/sound_variant`, `pig/variant`, `pig/sound_variant`, `cow/variant`, `cow/sound_variant`,
    /// `chicken/variant`, `chicken/sound_variant`, `zombie_nautilus/variant`, `frog/variant`,
    /// `cat/variant`, `cat/sound_variant`, `damage_type` (`DataComponents`).
    RegistryEntry(i32),
    /// `lock` (`LockCode`, `DataComponents`): persistent-only, kept as its NBT form.
    Lock(Tag),
    /// `debug_stick_state` (`DebugStickState`, `DataComponents`): persistent-only, kept as NBT.
    DebugStickState(Tag),
    /// `intangible_projectile` (`DataComponents`): persistent-only unit.
    IntangibleProjectile,
    /// `provides_trim_material` (`DataComponents`): a `TrimMaterial` holder.
    ProvidesTrimMaterial(Holder<TrimMaterialValue>),
    /// `painting/variant` (`DataComponents`): a `PaintingVariant` holder.
    PaintingVariant(Holder<PaintingVariantValue>),
    /// Raw length-delimited bytes for a component id we don't implement.
    /// (Value bytes only — the VarInt length prefix is not included.)
    Opaque(Vec<u8>),
}

impl DataComponent {
    /// Whether vanilla gives the component a stream codec (`DataComponentType.networkCodec`).
    /// Persistent-only components are left out of every wire form of a patch, and so is an adventure
    /// predicate the wire codec cannot write.
    pub fn is_network_synced(&self) -> bool {
        match self {
            DataComponent::AdventureModePredicate(tag) => crate::adventure_predicate::is_encodable(tag),
            // A trim holder written as `0` needs its inline value to be written at all.
            DataComponent::ArmorTrim(trim) => trim.is_wire_complete(),
            _ => !matches!(
                self,
                DataComponent::Recipes(_)
                    | DataComponent::MapDecorations(_)
                    | DataComponent::ContainerLoot { .. }
                    | DataComponent::Lock(_)
                    | DataComponent::DebugStickState(_)
                    | DataComponent::IntangibleProjectile
            ),
        }
    }
    /// Whether a stack nested in this component needs its patch reduced to its wire view.
    fn needs_wire_view(&self) -> bool {
        let t = |t: &ItemStackTemplate| t.patch.needs_wire_view();
        match self {
            DataComponent::UseRemainder(x) | DataComponent::SulfurCubeContent(x) => t(x),
            DataComponent::ItemStackTemplates(list) => list.iter().any(t),
            DataComponent::ContainerContents(slots) => slots.iter().flatten().any(t),
            DataComponent::PotDecorations(sides) => sides.iter().flatten().any(t),
            _ => false,
        }
    }
    /// The value as the client holds it, for a component that nests stacks: every nested patch reduced to its
    /// [`DataComponentPatch::wire_view`]. `None` when nothing nested needs stripping (including a component with
    /// no nested stack), so a caller keeps the original without a clone.
    pub fn wire_view(&self) -> Option<DataComponent> {
        if !self.needs_wire_view() {
            return None;
        }
        let template = |t: &ItemStackTemplate| ItemStackTemplate {
            item: t.item,
            count: t.count,
            patch: t.patch.wire_view().into_owned(),
        };
        Some(match self {
            DataComponent::UseRemainder(t) => DataComponent::UseRemainder(Box::new(template(t))),
            DataComponent::SulfurCubeContent(t) => DataComponent::SulfurCubeContent(Box::new(template(t))),
            DataComponent::ItemStackTemplates(list) => DataComponent::ItemStackTemplates(list.iter().map(template).collect()),
            DataComponent::ContainerContents(slots) => {
                DataComponent::ContainerContents(slots.iter().map(|t| t.as_ref().map(template)).collect())
            }
            DataComponent::PotDecorations(sides) => {
                DataComponent::PotDecorations(std::array::from_fn(|i| sides[i].as_ref().map(template)))
            }
            _ => return None,
        })
    }
}

thread_local! {
    /// Open `ItemStackTemplate` decodes on this thread.
    static TEMPLATE_NEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Nesting cap for `ItemStackTemplate`: a template's patch can hold templates
/// again (`use_remainder`, `container`, `custom_name` Text, ...), so a recursive
/// packet would otherwise recurse without bound. Vanilla's stream codec has no
/// such cap (`ItemStackTemplate`); this is
/// the largest depth where the composed worst case (template > Text 255 >
/// JSON SNBT 511) keeps 2x margin inside the 16 MiB decode stack in debug:
/// 8128 KiB at 52 (2.02x); 56 needs 8303 KiB (1.97x).
const MAX_TEMPLATE_NEST: u32 = 52;

/// `ItemStackTemplate` (charged_projectiles etc.): item id + VarInt count +
/// DataComponentPatch — no count==0 short-circuit. Same id space as
/// `ItemStack`: the raw `minecraft:item` protocol id (holder-style +1 does
/// not appear on the item wire in 26.1 — air has no holder).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemStackTemplate {
    /// Raw `minecraft:item` protocol id.
    pub item: i32,
    pub count: i32,
    pub patch: DataComponentPatch,
}

impl Encode for ItemStackTemplate {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.item).encode(out);
        VarInt(self.count).encode(out);
        self.patch.encode(out);
    }
}
impl Decode<'_> for ItemStackTemplate {
    /// `ItemStackTemplate.STREAM_CODEC`
    /// (`ItemStackTemplate`): a registry id
    ///  and a raw `VAR_INT` count. The constructor rejects air
    /// and a zero count and `Item.STREAM_CODEC` rejects an absent
    /// registry id, but the stream codec itself accepts **any non-zero count** —
    /// the 1..99 range belongs to the persistent codec's
    /// `ExtraCodecs.intRange(1, 99)`, which only the untrusted
    /// creative path re-applies (`ItemStack`,
    /// `Slot::decode_untrusted`). Clientbound recipe, advancement and
    /// item-particle template decodes must not be narrowed by it.
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let _nest = NestGuard::enter(&TEMPLATE_NEST, MAX_TEMPLATE_NEST, "item stack template")?;
        let item = decode_item_id(r)?;
        if item as usize >= Item::count() {
            return Err(DecodeError::Other(format!("bad nested item registry id {item}")));
        }
        let count = VarInt::decode(r)?.0;
        // Constructor: `count != 0 && !item.is(AIR)`, else
        // `IllegalStateException("Item must be non-empty")`.
        if count == 0 || item == 0 {
            return Err(DecodeError::Other("Item must be non-empty".into()));
        }
        Ok(ItemStackTemplate { item: item as i32, count, patch: DataComponentPatch::decode(r)? })
    }
}

/// The persistent-codec half of `ItemStack.validatedStreamCodec`
/// (`ItemStack`): vanilla re-encodes the
/// decoded stack through `ItemStack.CODEC` and throws on any error. That walk
/// applies every component's `persistent(...)` codec ranges, while the
/// untrusted stream form writes bare primitives. The stack's own count is
/// checked by `Slot::decode_untrusted`; recursion follows only decoded
/// templates, whose depth the `TEMPLATE_NEST` decode cap already bounds.
///
/// Values whose persistent codec is an unconstrained `Codec.FLOAT`/`DOUBLE`
/// (food saturation, attribute-modifier amounts, `BlocksAttacks` base/factor)
/// stay accepted: vanilla accepts a non-finite value there, and downstream
/// arithmetic must stay panic-free instead of changing the wire contract.
fn validate_persistent_components(patch: &DataComponentPatch) -> Result<(), DecodeError> {
    /// `ExtraCodecs.NON_NEGATIVE_FLOAT` (`ExtraCodecs`):
    /// `Float.compare(value, 0) >= 0`, so `-0.0` is rejected too.
    fn non_negative(v: f32) -> bool {
        v.is_finite() && !v.is_sign_negative()
    }
    /// `ExtraCodecs.POSITIVE_FLOAT` (`ExtraCodecs`).
    fn positive(v: f32) -> bool {
        v.is_finite() && v > 0.0
    }
    /// `ExtraCodecs.floatRange(0, 1)` (`ExtraCodecs`).
    fn unit(v: f32) -> bool {
        non_negative(v) && v <= 1.0
    }
    fn fail(message: impl std::fmt::Display) -> DecodeError {
        DecodeError::Other(message.to_string())
    }
    fn validate_effect(effect: &ConsumeEffect) -> Result<(), DecodeError> {
        match effect {
            ConsumeEffect::ApplyEffects { probability, .. } => {
                // `ApplyStatusEffectsConsumeEffect`. Nested
                // instances already had every amplifier clamped by
                // `decode_details` (`MobEffectInstance`).
                if !unit(*probability) {
                    return Err(fail(format!("Value must be within range [0.0;1.0]: {probability}")));
                }
                Ok(())
            }
            ConsumeEffect::TeleportRandomly { diameter, .. } => {
                // `TeleportRandomlyConsumeEffect`.
                if !positive(*diameter) {
                    return Err(fail(format!("Value must be positive: {diameter}")));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    fn validate_effects(list: &[ConsumeEffect]) -> Result<(), DecodeError> {
        for effect in list {
            validate_effect(effect)?;
        }
        Ok(())
    }
    fn template(t: &ItemStackTemplate) -> Result<(), DecodeError> {
        if !(1..=99).contains(&t.count) {
            return Err(DecodeError::InvalidLength { len: t.count, max: 99 });
        }
        validate_persistent_components(&t.patch)
    }
    for (id, value) in patch.added() {
        match value {
            DataComponent::Int(v) => {
                let full = component_name(*id);
                let name = full.as_deref().map(short_name).unwrap_or("");
                match name {
                    // `ExtraCodecs.intRange(1, 99)` (`DataComponents`).
                    "max_stack_size" if !(1..=99).contains(v) => {
                        return Err(fail(format!("Value must be within range [1;99]: {v}")));
                    }
                    // `ExtraCodecs.POSITIVE_INT` (`DataComponents`).
                    "max_damage" if *v < 1 => {
                        return Err(fail(format!("Value must be positive: {v}")));
                    }
                    // `ExtraCodecs.NON_NEGATIVE_INT`
                    // (`DataComponents`).
                    "damage" | "repair_cost" if *v < 0 => {
                        return Err(fail(format!("Value must be non-negative: {v}")));
                    }
                    // `OminousBottleAmplifier.CODEC` (`OminousBottleAmplifier`).
                    "ominous_bottle_amplifier" if !(0..=4).contains(v) => {
                        return Err(fail(format!("Value must be within range [0;4]: {v}")));
                    }
                    _ => {}
                }
            }
            DataComponent::Float(v) => {
                let full = component_name(*id);
                let name = full.as_deref().map(short_name).unwrap_or("");
                match name {
                    // `ExtraCodecs.floatRange(0, 1)` (`DataComponents`).
                    "minimum_attack_charge" if !unit(*v) => {
                        return Err(fail(format!("Value must be within range [0.0;1.0]: {v}")));
                    }
                    // `ExtraCodecs.NON_NEGATIVE_FLOAT` (`DataComponents`).
                    "potion_duration_scale" if !non_negative(*v) => {
                        return Err(fail(format!("Value must be non-negative: {v}")));
                    }
                    _ => {}
                }
            }
            DataComponent::VillagerFood(nutrition) => {
                // `VillagerFood.CODEC` (`VillagerFood`).
                if *nutrition < 1 {
                    return Err(fail(format!("Value must be positive: {nutrition}")));
                }
            }
            DataComponent::Food { nutrition, .. } => {
                // `FoodProperties.DIRECT_CODEC` (`FoodProperties`).
                if *nutrition < 0 {
                    return Err(fail(format!("Value must be non-negative: {nutrition}")));
                }
            }
            DataComponent::Consumable(c) => {
                // `Consumable.CODEC` (`Consumable`).
                if !non_negative(c.consume_seconds) {
                    return Err(fail(format!("Value must be non-negative: {}", c.consume_seconds)));
                }
                validate_effects(&c.effects)?;
            }
            DataComponent::DeathProtection(list) => validate_effects(list)?,
            DataComponent::UseCooldown { seconds, .. } => {
                // `UseCooldown.CODEC` (`UseCooldown`).
                if !positive(*seconds) {
                    return Err(fail(format!("Value must be positive: {seconds}")));
                }
            }
            DataComponent::Weapon { item_damage_per_attack, disable_blocking_for_seconds } => {
                // `Weapon.CODEC` (`Weapon`).
                if *item_damage_per_attack < 0 {
                    return Err(fail(format!("Value must be non-negative: {item_damage_per_attack}")));
                }
                if !non_negative(*disable_blocking_for_seconds) {
                    return Err(fail(format!(
                        "Value must be non-negative: {disable_blocking_for_seconds}"
                    )));
                }
            }
            DataComponent::BlocksAttacks(attacks) => {
                // `BlocksAttacks.CODEC` and its inner records
                // (`BlocksAttacks`).
                if !non_negative(attacks.block_delay_seconds) {
                    return Err(fail(format!("Value must be non-negative: {}", attacks.block_delay_seconds)));
                }
                if !non_negative(attacks.disable_cooldown_scale) {
                    return Err(fail(format!(
                        "Value must be non-negative: {}",
                        attacks.disable_cooldown_scale
                    )));
                }
                for reduction in &attacks.damage_reductions {
                    if !positive(reduction.horizontal_blocking_angle) {
                        return Err(fail(format!(
                            "Value must be positive: {}",
                            reduction.horizontal_blocking_angle
                        )));
                    }
                }
                if !non_negative(attacks.item_damage.threshold) {
                    return Err(fail(format!(
                        "Value must be non-negative: {}",
                        attacks.item_damage.threshold
                    )));
                }
            }
            DataComponent::Tool(tool) => {
                // `Tool.CODEC` / `Tool.Rule.CODEC` (`Tool`).
                for rule in &tool.rules {
                    if let Some(speed) = rule.speed
                        && !positive(speed)
                    {
                        return Err(fail(format!("Value must be positive: {speed}")));
                    }
                }
                if tool.damage_per_block < 0 {
                    return Err(fail(format!("Value must be non-negative: {}", tool.damage_per_block)));
                }
            }
            DataComponent::KineticWeapon(k) => {
                // `KineticWeapon.CODEC` (`KineticWeapon`).
                if k.contact_cooldown_ticks < 0 || k.delay_ticks < 0 {
                    return Err(fail("Value must be non-negative"));
                }
                for condition in [&k.dismount_conditions, &k.knockback_conditions, &k.damage_conditions]
                    .into_iter()
                    .flatten()
                {
                    if condition.max_duration_ticks < 0 {
                        return Err(fail(format!(
                            "Value must be non-negative: {}",
                            condition.max_duration_ticks
                        )));
                    }
                }
            }
            DataComponent::SwingAnimation { duration, .. } => {
                // `SwingAnimation.CODEC` (`SwingAnimation`).
                if *duration < 0 {
                    return Err(fail(format!("Value must be non-negative: {duration}")));
                }
            }
            DataComponent::UseRemainder(t) | DataComponent::SulfurCubeContent(t) => template(t)?,
            DataComponent::ItemStackTemplates(list) => {
                for t in list {
                    template(t)?;
                }
            }
            DataComponent::ContainerContents(list) => {
                for t in list.iter().flatten() {
                    template(t)?;
                }
            }
            DataComponent::PotDecorations(sides) => {
                for t in sides.iter().flatten() {
                    template(t)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `CustomModelData` (CustomModelData): floats, flags, strings, colors.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CustomModelData {
    pub floats: Vec<f32>,
    pub flags: Vec<bool>,
    pub strings: Vec<String>,
    pub colors: Vec<i32>,
}

/// `ItemAttributeModifiers.Entry` (ItemAttributeModifiers:
/// `Attribute.STREAM_CODEC` = holderRegistry — plain id, no +1).
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifierEntry {
    /// Plain registry id for `minecraft:attribute`.
    pub attribute: i32,
    pub modifier_id: Identifier,
    pub amount: f64,
    /// `AttributeModifier.Operation` idMapper (0-2).
    pub operation: i32,
    pub slot: EquipmentSlotGroup,
    pub display: AttributeDisplay,
}

/// `ItemAttributeModifiers.Display` dispatch (Type idMapper: 0/1/2).
#[derive(Debug, Clone, PartialEq)]
pub enum AttributeDisplay {
    Default,
    Hidden,
    Override(Box<Text>),
}

/// `PotionContents` (PotionContents STREAM_CODEC).
#[derive(Debug, Clone, PartialEq)]
pub struct PotionContents {
    /// Optional plain `minecraft:potion` entry id (holderRegistry, NO +1).
    pub potion: Option<i32>,
    pub custom_color: Option<i32>,
    pub custom_effects: Vec<MobEffectInstance>,
    pub custom_name: Option<String>,
}

/// `GlobalPos` (`GlobalPos`): dimension key + block pos.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalPos {
    /// `GlobalPos.dimension()` — a dimension `ResourceKey` on the wire.
    pub dimension: Identifier,
    pub pos: mc_data::math::BlockPos,
}

/// `LodestoneTracker` (`LodestoneTracker`): the compass target +
/// `tracked` flag. `LODESTONE_TRACKER` component, both persistent (CODEC)
/// and network-synchronized (STREAM_CODEC: optional GlobalPos + bool).
#[derive(Debug, Clone, PartialEq)]
pub struct LodestoneTracker {
    /// `target` — `Optional<GlobalPos>`.
    pub target: Option<GlobalPos>,
    pub tracked: bool,
}

impl Encode for GlobalPos {
    /// `GlobalPos.STREAM_CODEC` (`GlobalPos`): dimension key
    /// (Identifier) + packed BlockPos long (`BlockPos`).
    fn encode(&self, out: &mut Vec<u8>) {
        self.dimension.encode(out);
        self.pos.encode(out);
    }
}

impl Decode<'_> for GlobalPos {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(GlobalPos {
            dimension: Identifier::decode(r)?,
            pos: mc_data::math::BlockPos::decode(r)?,
        })
    }
}

impl Encode for LodestoneTracker {
    /// `LodestoneTracker.STREAM_CODEC` (LodestoneTracker):
    /// `GlobalPos.STREAM_CODEC.apply(ByteBufCodecs::optional)` + bool.
    fn encode(&self, out: &mut Vec<u8>) {
        match &self.target {
            Some(t) => {
                true.encode(out);
                t.encode(out);
            }
            None => false.encode(out),
        }
        self.tracked.encode(out);
    }
}

impl Decode<'_> for LodestoneTracker {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let target = if bool::decode(r)? { Some(GlobalPos::decode(r)?) } else { None };
        Ok(LodestoneTracker { target, tracked: bool::decode(r)? })
    }
}

/// `Consumable` (Consumable).
#[derive(Debug, Clone, PartialEq)]
pub struct Consumable {
    pub consume_seconds: f32,
    /// `ItemUseAnimation` idMapper (0-11).
    pub animation: i32,
    pub sound: SoundEvent,
    pub has_consume_particles: bool,
    pub effects: Vec<ConsumeEffect>,
}

/// `ConsumeEffect` dispatch over `minecraft:consume_effect_type`
/// (ConsumeEffect). Unknown type ids fail decode.
#[derive(Debug, Clone, PartialEq)]
pub enum ConsumeEffect {
    /// `apply_effects`.
    ApplyEffects { effects: Vec<MobEffectInstance>, probability: f32 },
    /// `remove_effects`.
    RemoveEffects(HolderSet),
    /// `clear_all_effects`.
    ClearAll,
    /// `teleport_randomly` (`TeleportRandomlyConsumeEffect.STREAM_CODEC`: the float, then the bool).
    TeleportRandomly { diameter: f32, directional_particles: bool },
    /// `play_sound`.
    PlaySound(SoundEvent),
}

/// `Tool.Rule` (Tool+).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRule {
    pub blocks: HolderSet,
    pub speed: Option<f32>,
    pub correct_for_drops: Option<bool>,
}

/// `Tool` (Tool).
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub rules: Vec<ToolRule>,
    pub default_mining_speed: f32,
    pub damage_per_block: i32,
    pub can_destroy_blocks_in_creative: bool,
}

/// `Equippable` (Equippable STREAM_CODEC). Trailing fields after
/// `equip_on_interact` — `equip_sound` is already read above; see source for
/// `shearable`/`equipable_hat` order.
#[derive(Debug, Clone, PartialEq)]
pub struct Equippable {
    pub slot: EquipmentSlot,
    pub equip_sound: SoundEvent,
    /// `equipment_asset` key (Identifier).
    pub asset_id: Option<Identifier>,
    pub camera_overlay: Option<Identifier>,
    pub allowed_entities: Option<HolderSet>,
    pub dispensable: bool,
    pub swappable: bool,
    pub damage_on_hurt: bool,
    pub equip_on_interact: bool,
    pub can_be_sheared: bool,
    pub shearing_sound: SoundEvent,
}

/// `KineticWeapon` (`KineticWeapon`): the held-use charge of a spear
/// (`minecraft:kinetic_weapon`). The three conditions gate the dismount, the
/// knockback and the damage of a charged hit; the sounds are sound-event holders.
#[derive(Debug, Clone, PartialEq)]
pub struct KineticWeaponComponent {
    pub contact_cooldown_ticks: i32,
    pub delay_ticks: i32,
    pub dismount_conditions: Option<KineticWeaponCondition>,
    pub knockback_conditions: Option<KineticWeaponCondition>,
    pub damage_conditions: Option<KineticWeaponCondition>,
    pub forward_movement: f32,
    pub damage_multiplier: f32,
    pub sound: Option<SoundEvent>,
    pub hit_sound: Option<SoundEvent>,
}

/// `KineticWeapon.Condition` (`KineticWeapon`): the charge age and
/// the two closing-speed gates one kinetic effect runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KineticWeaponCondition {
    pub max_duration_ticks: i32,
    pub min_speed: f32,
    pub min_relative_speed: f32,
}

/// `BlocksAttacks` (BlocksAttacks).
#[derive(Debug, Clone, PartialEq)]
pub struct BlocksAttacks {
    pub block_delay_seconds: f32,
    pub disable_cooldown_scale: f32,
    pub damage_reductions: Vec<DamageReduction>,
    pub item_damage: ItemDamageFunction,
    pub bypassed_by: Option<HolderSet>,
    pub block_sound: Option<SoundEvent>,
    pub disable_sound: Option<SoundEvent>,
}

/// `BlocksAttacks.DamageReduction`.
#[derive(Debug, Clone, PartialEq)]
pub struct DamageReduction {
    pub horizontal_blocking_angle: f32,
    pub damage_type: Option<HolderSet>,
    pub base: f32,
    pub factor: f32,
}

/// `BlocksAttacks.ItemDamageFunction`.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemDamageFunction {
    pub threshold: f32,
    pub base: f32,
    pub factor: f32,
}

// ---------------------------------------------------------------------------
// GameProfile / ResolvableProfile (player heads)
// ---------------------------------------------------------------------------

/// `Property` of a game profile (`ByteBufCodecs.GAME_PROFILE_PROPERTIES`):
/// name(64) + value(32767) + optional signature(1024).
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileProperty {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

/// Wire cap on a `GameProfile`'s property entries:
/// `ByteBufCodecs.GAME_PROFILE_PROPERTIES` (`ByteBufCodecs`)
/// encodes `writeCount(output, properties.size(), 16)` and decodes
/// `readCount(input, 16)`, so a 17th entry is both unwritable by vanilla's
/// encoder (`EncoderException`) and rejected by every vanilla client's
/// decoder.
pub const MAX_PROFILE_PROPERTIES: usize = 16;

/// `GameProfile` (`ByteBufCodecs.GAME_PROFILE`):
/// uuid + name(16) + properties(<=16).
#[derive(Debug, Clone, PartialEq)]
pub struct GameProfile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
}

impl GameProfile {
    pub fn encode(&self, out: &mut Vec<u8>) {
        self.uuid.encode(out);
        let _ = write_utf8(out, &self.name, 16);
        encode_properties(&self.properties, out);
    }
    pub fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let uuid = Uuid::decode(r)?;
        let name = read_utf8(r, 16)?;
        let properties = decode_properties(r)?;
        Ok(GameProfile { uuid, name, properties })
    }
}

fn encode_properties(properties: &[ProfileProperty], out: &mut Vec<u8>) {
    // `writeCount(output, properties.size(), 16)` (`ByteBufCodecs`): vanilla
    // throws `EncoderException` above the cap and every client reads the count with
    // `readCount(input, 16)`, so a 17th entry kills the whole packet. Clamping keeps the
    // surrounding packet valid; the producers cap and warn at the source
    // (`velocity::verify_and_parse`, the NBT `minecraft:profile` decode).
    let count = properties.len().min(MAX_PROFILE_PROPERTIES);
    VarInt(count as i32).encode(out);
    for p in &properties[..count] {
        let _ = write_utf8(out, &p.name, 64);
        let _ = write_utf8(out, &p.value, 32767);
        match &p.signature {
            Some(s) => {
                true.encode(out);
                let _ = write_utf8(out, s, 1024);
            }
            None => false.encode(out),
        }
    }
}

fn decode_properties(r: &mut &[u8]) -> Result<Vec<ProfileProperty>, DecodeError> {
    let count = VarInt::decode(r)?.0;
    if !(0..=MAX_PROFILE_PROPERTIES as i32).contains(&count) {
        return Err(DecodeError::InvalidLength { len: count, max: MAX_PROFILE_PROPERTIES as i32 });
    }
    let mut props = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let name = read_utf8(r, 64)?;
        let value = read_utf8(r, 32767)?;
        let signature = if bool::decode(r)? { Some(read_utf8(r, 1024)?) } else { None };
        props.push(ProfileProperty { name, value, signature });
    }
    Ok(props)
}

/// `ResolvableProfile.Partial` (ResolvableProfile:Partial.STREAM_CODEC).
#[derive(Debug, Clone, PartialEq)]
pub struct PartialProfile {
    pub name: Option<String>,
    pub id: Option<Uuid>,
    pub properties: Vec<ProfileProperty>,
}

/// `PlayerSkin.Patch` (PlayerSkin:STREAM_CODEC): three optional
/// `ClientAsset.ResourceTexture` (Identifier on the wire) + optional model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerSkinPatch {
    pub body: Option<Identifier>,
    pub cape: Option<Identifier>,
    pub elytra: Option<Identifier>,
    /// `PlayerModelType`: bool, true = slim.
    pub model_slim: Option<bool>,
}

impl PlayerSkinPatch {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_opt_id(&self.body, out);
        encode_opt_id(&self.cape, out);
        encode_opt_id(&self.elytra, out);
        match self.model_slim {
            Some(slim) => {
                true.encode(out);
                slim.encode(out);
            }
            None => false.encode(out),
        }
    }
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerSkinPatch {
            body: decode_opt_id(r)?,
            cape: decode_opt_id(r)?,
            elytra: decode_opt_id(r)?,
            model_slim: if bool::decode(r)? { Some(bool::decode(r)?) } else { None },
        })
    }
}

fn encode_opt_id(v: &Option<Identifier>, out: &mut Vec<u8>) {
    match v {
        Some(id) => {
            true.encode(out);
            id.encode(out);
        }
        None => false.encode(out),
    }
}
fn decode_opt_id(r: &mut &[u8]) -> Result<Option<Identifier>, DecodeError> {
    Ok(if bool::decode(r)? { Some(Identifier::decode(r)?) } else { None })
}

/// `ResolvableProfile` (ResolvableProfile.STREAM_CODEC):
/// `either(GameProfile, Partial)` + `PlayerSkin.Patch`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvableProfile {
    pub profile: ProfileOrPartial,
    pub skin_patch: PlayerSkinPatch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProfileOrPartial {
    Full(GameProfile),
    Partial(PartialProfile),
}

impl ResolvableProfile {
    /// Head profile by name only (the common Meetups case).
    pub fn named(name: &str) -> Self {
        ResolvableProfile {
            profile: ProfileOrPartial::Partial(PartialProfile {
                name: Some(name.to_string()),
                id: None,
                properties: Vec::new(),
            }),
            skin_patch: PlayerSkinPatch::default(),
        }
    }

    /// Decode the NBT form (`ResolvableProfile.CODEC`, used by the `object`
    /// text content's `player` field).
    pub fn from_nbt_tag(tag: &Tag) -> Result<ResolvableProfile, DecodeError> {
        let c = match tag {
            Tag::Compound(c) => c,
            other => {
                return Err(DecodeError::BadNbtRoot {
                    expected: "resolvable profile compound",
                    found: format!("{other:?}"),
                })
            }
        };
        let name = c.get("name").and_then(|t| match t {
            Tag::String(s) => Some(s.clone()),
            _ => None,
        });
        let id = c.get("id").and_then(|t| crate::text::nbt_to_uuid(t));
        let mut properties = Vec::new();
        if let Some(Tag::List(l)) = c.get("properties") {
            for p in l.iter() {
                if let Tag::Compound(pc) = p {
                    let get = |k: &str| match pc.get(k) {
                        Some(Tag::String(s)) => Some(s.clone()),
                        _ => None,
                    };
                    properties.push(ProfileProperty {
                        name: get("name").unwrap_or_default(),
                        value: get("value").unwrap_or_default(),
                        signature: get("signature"),
                    });
                }
            }
        }
        // `ResolvableProfile.CODEC` reads the list without a bound, but the wire form it is
        // sent in (`GAME_PROFILE_PROPERTIES`, `ByteBufCodecs`) carries at most
        // [`MAX_PROFILE_PROPERTIES`]; a datapack item with 17 NBT properties would otherwise
        // hand every client a profile its decoder rejects.
        properties.truncate(MAX_PROFILE_PROPERTIES);
        Ok(ResolvableProfile {
            profile: ProfileOrPartial::Partial(PartialProfile { name, id, properties }),
            skin_patch: PlayerSkinPatch::default(),
        })
    }
}

impl ResolvableProfile {
    /// NBT form (`ResolvableProfile.CODEC`) for `object` text content:
    /// `{name?, id?, properties: [{name, value, signature?}]}`.
    pub fn to_nbt(&self) -> Tag {
        let mut c = Compound::new();
        let (name, id, properties) = match &self.profile {
            ProfileOrPartial::Full(gp) => (Some(gp.name.clone()), Some(gp.uuid), &gp.properties[..]),
            ProfileOrPartial::Partial(p) => (p.name.clone(), p.id, &p.properties[..]),
        };
        if let Some(n) = name {
            c.insert("name", Tag::String(n));
        }
        if let Some(u) = id {
            c.insert("id", crate::text::uuid_to_nbt(u));
        }
        if !properties.is_empty() {
            c.insert(
                "properties",
                Tag::List(List::from_vec(
                    properties
                        .iter()
                        .map(|p| {
                            let mut pc = Compound::new();
                            pc.insert("name", Tag::String(p.name.clone()));
                            pc.insert("value", Tag::String(p.value.clone()));
                            if let Some(s) = &p.signature {
                                pc.insert("signature", Tag::String(s.clone()));
                            }
                            Tag::Compound(pc)
                        })
                        .collect(),
                )),
            );
        }
        Tag::Compound(c)
    }
}

impl Encode for ResolvableProfile {
    fn encode(&self, out: &mut Vec<u8>) {
        match &self.profile {
            ProfileOrPartial::Full(gp) => {
                true.encode(out);
                gp.encode(out);
            }
            ProfileOrPartial::Partial(p) => {
                false.encode(out);
                encode_opt_str(&p.name, 16, out);
                match &p.id {
                    Some(u) => {
                        true.encode(out);
                        u.encode(out);
                    }
                    None => false.encode(out),
                }
                encode_properties(&p.properties, out);
            }
        }
        self.skin_patch.encode(out);
    }
}
impl Decode<'_> for ResolvableProfile {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let profile = if bool::decode(r)? {
            ProfileOrPartial::Full(GameProfile::decode(r)?)
        } else {
            let name = if bool::decode(r)? { Some(read_utf8(r, 16)?) } else { None };
            let id = if bool::decode(r)? { Some(Uuid::decode(r)?) } else { None };
            let properties = decode_properties(r)?;
            ProfileOrPartial::Partial(PartialProfile { name, id, properties })
        };
        let skin_patch = PlayerSkinPatch::decode(r)?;
        Ok(ResolvableProfile { profile, skin_patch })
    }
}

fn encode_opt_str(v: &Option<String>, max: usize, out: &mut Vec<u8>) {
    match v {
        Some(s) => {
            true.encode(out);
            let _ = write_utf8(out, s, max);
        }
        None => false.encode(out),
    }
}
/// `FireworkExplosion` (`FireworkExplosion.STREAM_CODEC`): shape idMapper
/// (0 small_ball, 1 large_ball, 2 star, 3 creeper, 4 burst), colors,
/// fade colors, trail, twinkle.
#[derive(Debug, Clone, PartialEq)]
pub struct FireworkExplosion {
    pub shape: i32,
    pub colors: Vec<i32>,
    pub fade_colors: Vec<i32>,
    pub has_trail: bool,
    pub has_twinkle: bool,
}

/// `Fireworks` component (`Fireworks.STREAM_CODEC`): VarInt flight duration
/// then VarInt-counted explosion list (cap 256, matching `ByteBufCodecs`
/// list bounds on the component).
#[derive(Debug, Clone, PartialEq)]
pub struct Fireworks {
    pub flight_duration: i32,
    pub explosions: Vec<FireworkExplosion>,
}

impl Encode for FireworkExplosion {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.shape).encode(out);
        write_list(&self.colors, out, |v, o| v.encode(o));
        write_list(&self.fade_colors, out, |v, o| v.encode(o));
        self.has_trail.encode(out);
        self.has_twinkle.encode(out);
    }
}
impl Decode<'_> for FireworkExplosion {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(FireworkExplosion {
            shape: VarInt::decode(r)?.0,
            colors: read_list(r, 256, |r| i32::decode(r))?,
            fade_colors: read_list(r, 256, |r| i32::decode(r))?,
            has_trail: bool::decode(r)?,
            has_twinkle: bool::decode(r)?,
        })
    }
}

impl Encode for Fireworks {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.flight_duration).encode(out);
        write_list(&self.explosions, out, |e, o| e.encode(o));
    }
}
impl Decode<'_> for Fireworks {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Fireworks {
            flight_duration: VarInt::decode(r)?.0,
            explosions: read_list(r, 256, |r| FireworkExplosion::decode(r))?,
        })
    }
}

/// `Filterable<T>` (`net.minecraft.server.network.Filterable`): the raw value
/// followed by `bool` + optional filtered value
/// (`Filterable.streamCodec` = `composite(valueCodec, valueCodec.optional())`,
/// Filterable).
#[derive(Debug, Clone, PartialEq)]
pub struct Filterable<T> {
    pub raw: T,
    pub filtered: Option<T>,
}

impl<T> Filterable<T> {
    /// `Filterable.passThrough` — raw value, no filtered copy.
    pub fn raw(value: T) -> Self {
        Filterable { raw: value, filtered: None }
    }
}

impl<T: Encode> Encode for Filterable<T> {
    fn encode(&self, out: &mut Vec<u8>) {
        self.raw.encode(out);
        write_opt(&self.filtered, out, |v, o| v.encode(o));
    }
}

fn read_filterable<T>(
    r: &mut &[u8],
    f: impl Fn(&mut &[u8]) -> Result<T, DecodeError>,
) -> Result<Filterable<T>, DecodeError> {
    Ok(Filterable { raw: f(r)?, filtered: read_opt(r, &f)? })
}
fn write_filterable<T>(v: &Filterable<T>, out: &mut Vec<u8>, f: impl Fn(&T, &mut Vec<u8>)) {
    f(&v.raw, out);
    write_opt(&v.filtered, out, f);
}
/// `Filterable.streamCodec(ByteBufCodecs.stringUtf8(max))` (book titles/pages).
fn read_filterable_string(r: &mut &[u8], max: usize) -> Result<Filterable<String>, DecodeError> {
    read_filterable(r, |r| read_utf8(r, max))
}
fn write_filterable_string(v: &Filterable<String>, max: usize, out: &mut Vec<u8>) {
    write_filterable(v, out, |s, o| write_utf8(o, s, max));
}
/// `Filterable.streamCodec(ComponentSerialization.STREAM_CODEC)` (book pages).
fn read_filterable_text(r: &mut &[u8]) -> Result<Filterable<Text>, DecodeError> {
    read_filterable(r, Text::decode_wire)
}
fn write_filterable_text(v: &Filterable<Text>, out: &mut Vec<u8>) {
    write_filterable(v, out, |t, o| t.encode_wire(o));
}

/// `WrittenBookContent` (WrittenBookContent):
/// `Filterable<String> title` (`stringUtf8(32)`) | `author` (`stringUtf8(32767)`)
/// | `VarInt generation` (0..=3) | `list` of `Filterable<Component>` pages
/// (`ByteBufCodecs.list()`, no size cap) | `bool resolved`.
#[derive(Debug, Clone, PartialEq)]
pub struct WrittenBookContent {
    pub title: Filterable<String>,
    pub author: String,
    pub generation: i32,
    pub pages: Vec<Filterable<Text>>,
    pub resolved: bool,
}

/// `WritableBookContent` (WritableBookContent): `list(100)` of
/// `Filterable<String>` (`stringUtf8(1024)`).
#[derive(Debug, Clone, PartialEq)]
pub struct WritableBookContent {
    pub pages: Vec<Filterable<String>>,
}

/// `TrimPattern.DIRECT_STREAM_CODEC` (`TrimPattern`): the direct form of a `TrimPattern` holder.
#[derive(Debug, Clone, PartialEq)]
pub struct TrimPatternValue {
    pub asset_id: Identifier,
    pub description: Text,
    pub decal: bool,
}

/// The inline (`VarInt 0`) values of an [`ArmorTrim`]'s holders; a reference holder has none.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InlineTrim {
    pub material: Option<TrimMaterialValue>,
    pub pattern: Option<TrimPatternValue>,
}

/// `ArmorTrim` (ArmorTrim): two `ByteBufCodecs.holder` references
/// (`TrimMaterial.STREAM_CODEC` / `TrimPattern.STREAM_CODEC`, TrimMaterial
///  Java = `ByteBufCodecs.holder(registry, DIRECT_STREAM_CODEC)`) —
/// `VarInt entry_id + 1`, or `0` followed by the inline value, which lives in `inline`.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmorTrim {
    pub material: RegistryHolder,
    pub pattern: RegistryHolder,
    /// The values of the holders written as `0`; `None` when both are references.
    pub inline: Option<Box<InlineTrim>>,
}

impl ArmorTrim {
    /// A trim of two registry references (`entry_id` of each, no `+ 1`).
    pub fn reference(material_entry: i32, pattern_entry: i32) -> Self {
        ArmorTrim {
            material: RegistryHolder::for_entry(material_entry),
            pattern: RegistryHolder::for_entry(pattern_entry),
            inline: None,
        }
    }
    /// Every holder written as `0` has its inline value, so the trim can be written to the wire.
    pub fn is_wire_complete(&self) -> bool {
        let inline = self.inline.as_deref();
        (self.material.holder_id != 0 || inline.is_some_and(|i| i.material.is_some()))
            && (self.pattern.holder_id != 0 || inline.is_some_and(|i| i.pattern.is_some()))
    }
}

/// `ByteBufCodecs.holder` / `holderRegistry` decode: `byIdOrThrow` (`ByteBufCodecs`,
/// `IdMap`) refuses an id the registry has no entry for, and a vanilla server disconnects
/// the sender. Without it a creative client could make the server hold, and broadcast, an id every
/// other client then fails to decode. A registry the mc-data tables do not know is not checked.
fn check_registry_id(registry: &str, entry_id: i32) -> Result<i32, DecodeError> {
    let len = match registry_len_override(registry) {
        Some(len) => len,
        None => match mc_data::synced::ALL.iter().find(|r| r.name == registry) {
            Some(table) => table.entries.len(),
            None => match mc_data::registry::registry_table(registry) {
                Some(table) => table.entries_by_id.len(),
                None => return Ok(entry_id),
            },
        },
    };
    if entry_id >= 0 && (entry_id as usize) < len {
        Ok(entry_id)
    } else {
        Err(DecodeError::Other(format!("unknown {registry} id {entry_id}")))
    }
}

/// The entry counts of the registries this server sends with something other than the static tables (a datapack
/// adds entries to `minecraft:enchantment`, and the worldgen overlay replaces biome and dimension type).
static REGISTRY_LEN_OVERRIDES: std::sync::RwLock<Vec<(String, usize)>> = std::sync::RwLock::new(Vec::new());

fn registry_len_override(registry: &str) -> Option<usize> {
    let overrides = REGISTRY_LEN_OVERRIDES.read().unwrap_or_else(|e| e.into_inner());
    overrides.iter().find(|(name, _)| name == registry).map(|(_, len)| *len)
}

/// Record that the server sends `len` entries of `registry` (`RegistryData`), so a wire id is range-checked against
/// the list the client actually holds and not the static table. Process-wide; the last call wins.
pub fn set_registry_len(registry: &str, len: usize) {
    let mut overrides = REGISTRY_LEN_OVERRIDES.write().unwrap_or_else(|e| e.into_inner());
    match overrides.iter_mut().find(|(name, _)| name == registry) {
        Some((_, current)) => *current = len,
        None => overrides.push((registry.to_string(), len)),
    }
}

/// Forget the override of `registry`: ids are checked against the static table again.
pub fn clear_registry_len(registry: &str) {
    REGISTRY_LEN_OVERRIDES.write().unwrap_or_else(|e| e.into_inner()).retain(|(name, _)| name != registry);
}

/// Components dropped from decoded patches because this server cannot represent them (an adventure predicate with
/// component matchers). A counter and no log: untrusted input can repeat one up to 65536 times per packet.
static UNSUPPORTED_COMPONENT_DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many unsupported components decoding has dropped so far.
pub fn unsupported_component_drops() -> u64 {
    UNSUPPORTED_COMPONENT_DROPS.load(std::sync::atomic::Ordering::Relaxed)
}
/// [`check_registry_id`] for a `ByteBufCodecs.holder` wire id (`n > 0` names entry `n - 1`). The subtraction is
/// checked: a VarInt of `i32::MIN` is refused, not wrapped or panicked on.
fn check_wire_holder(registry: &str, wire_id: i32) -> Result<i32, DecodeError> {
    let entry = wire_id.checked_sub(1).ok_or_else(|| DecodeError::Other(format!("bad {registry} holder id {wire_id}")))?;
    check_registry_id(registry, entry)
}

/// [`check_wire_holder`] for a `ByteBufCodecs.holder` read: a reference (`n > 0`) names entry `n - 1`.
fn check_holder<T>(holder: Holder<T>, registry: &str) -> Result<Holder<T>, DecodeError> {
    if let Holder::Reference(id) = &holder {
        check_wire_holder(registry, *id)?;
    }
    Ok(holder)
}

/// The registry a `holderRegistry` data component reads its plain entry id from.
fn registry_entry_registry(component: &str) -> &'static str {
    match component {
        "villager/variant" => "minecraft:villager_type",
        "wolf/variant" => "minecraft:wolf_variant",
        "wolf/sound_variant" => "minecraft:wolf_sound_variant",
        "pig/variant" => "minecraft:pig_variant",
        "pig/sound_variant" => "minecraft:pig_sound_variant",
        "cow/variant" => "minecraft:cow_variant",
        "cow/sound_variant" => "minecraft:cow_sound_variant",
        "chicken/variant" => "minecraft:chicken_variant",
        "chicken/sound_variant" => "minecraft:chicken_sound_variant",
        "zombie_nautilus/variant" => "minecraft:zombie_nautilus_variant",
        "frog/variant" => "minecraft:frog_variant",
        "cat/variant" => "minecraft:cat_variant",
        "cat/sound_variant" => "minecraft:cat_sound_variant",
        "damage_type" => "minecraft:damage_type",
        "provides_pottery_pattern" => "minecraft:decorated_pot_pattern",
        "block_transformer" => "minecraft:block_transformer",
        _ => "",
    }
}

fn decode_trim_pattern(r: &mut &[u8]) -> Result<TrimPatternValue, DecodeError> {
    Ok(TrimPatternValue {
        asset_id: Identifier::decode(r)?,
        description: Text::decode_wire(r)?,
        decal: bool::decode(r)?,
    })
}

impl Encode for ArmorTrim {
    fn encode(&self, out: &mut Vec<u8>) {
        let inline = self.inline.as_deref();
        self.material.encode(out);
        if self.material.holder_id == 0 {
            if let Some(material) = inline.and_then(|i| i.material.as_ref()) {
                material.palette_id.encode(out);
                material.description.encode_wire(out);
            }
        }
        self.pattern.encode(out);
        if self.pattern.holder_id == 0 {
            if let Some(pattern) = inline.and_then(|i| i.pattern.as_ref()) {
                pattern.asset_id.encode(out);
                pattern.description.encode_wire(out);
                pattern.decal.encode(out);
            }
        }
    }
}
impl Decode<'_> for ArmorTrim {
    /// `ArmorTrim.STREAM_CODEC` (`ArmorTrim`): each holder is `VarInt entry_id + 1`, or `0` and the
    /// inline `TrimMaterial` / `TrimPattern`. A reference to an entry the registry lacks is refused.
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let material = RegistryHolder::decode(r)?;
        let mut inline = InlineTrim::default();
        if material.holder_id == 0 {
            inline.material = Some(decode_trim_material(r)?);
        } else {
            check_wire_holder("minecraft:trim_material", material.holder_id)?;
        }
        let pattern = RegistryHolder::decode(r)?;
        if pattern.holder_id == 0 {
            inline.pattern = Some(decode_trim_pattern(r)?);
        } else {
            check_wire_holder("minecraft:trim_pattern", pattern.holder_id)?;
        }
        let inline = (inline.material.is_some() || inline.pattern.is_some()).then(|| Box::new(inline));
        Ok(ArmorTrim { material, pattern, inline })
    }
}

// ---------------------------------------------------------------------------
// Typed component value encode/decode
// ---------------------------------------------------------------------------

fn read_opt<T>(r: &mut &[u8], f: impl Fn(&mut &[u8]) -> Result<T, DecodeError>) -> Result<Option<T>, DecodeError> {
    Ok(if bool::decode(r)? { Some(f(r)?) } else { None })
}
/// `KineticWeapon.Condition.STREAM_CODEC` (`KineticWeapon`): VarInt, float, float.
fn read_kinetic_condition(r: &mut &[u8]) -> Result<KineticWeaponCondition, DecodeError> {
    Ok(KineticWeaponCondition {
        max_duration_ticks: VarInt::decode(r)?.0,
        min_speed: f32::decode(r)?,
        min_relative_speed: f32::decode(r)?,
    })
}
fn write_kinetic_condition(c: &KineticWeaponCondition, out: &mut Vec<u8>) {
    VarInt(c.max_duration_ticks).encode(out);
    c.min_speed.encode(out);
    c.min_relative_speed.encode(out);
}
fn write_opt<T>(v: &Option<T>, out: &mut Vec<u8>, f: impl Fn(&T, &mut Vec<u8>)) {
    match v {
        Some(x) => {
            true.encode(out);
            f(x, out);
        }
        None => false.encode(out),
    }
}
fn read_list<T>(r: &mut &[u8], max: i32, f: impl Fn(&mut &[u8]) -> Result<T, DecodeError>) -> Result<Vec<T>, DecodeError> {
    let n = VarInt::decode(r)?.0;
    if !(0..=max).contains(&n) {
        return Err(DecodeError::InvalidLength { len: n, max });
    }
    let mut v = Vec::with_capacity((n as usize).min(r.len()).min(MAX_INITIAL_LIST_CAPACITY));
    for _ in 0..n {
        v.push(f(r)?);
    }
    Ok(v)
}
fn write_list<T>(v: &[T], out: &mut Vec<u8>, f: impl Fn(&T, &mut Vec<u8>)) {
    VarInt(v.len() as i32).encode(out);
    for x in v {
        f(x, out);
    }
}

/// `ByteBufCodecs.either(Constant, Reference)` (`ResolvableInt`): `true` + constant, or `false` + key.
fn read_resolvable<T>(
    r: &mut &[u8],
    constant: impl Fn(&mut &[u8]) -> Result<T, DecodeError>,
) -> Result<Resolvable<T>, DecodeError> {
    Ok(if bool::decode(r)? { Resolvable::Constant(constant(r)?) } else { Resolvable::Reference(Identifier::decode(r)?) })
}
fn write_resolvable<T>(v: &Resolvable<T>, out: &mut Vec<u8>, constant: impl Fn(&T, &mut Vec<u8>)) {
    match v {
        Resolvable::Constant(x) => {
            true.encode(out);
            constant(x, out);
        }
        Resolvable::Reference(key) => {
            false.encode(out);
            key.encode(out);
        }
    }
}

/// `ComponentSerialization.STREAM_CODEC.apply(fixedSizeList(4))` (`SignText`): four components, no count.
fn read_sign_lines(r: &mut &[u8]) -> Result<Vec<Text>, DecodeError> {
    let mut lines = Vec::with_capacity(4);
    for _ in 0..4 {
        lines.push(Text::decode_wire(r)?);
    }
    Ok(lines)
}
fn write_sign_lines(lines: &[Text], out: &mut Vec<u8>) {
    for line in lines {
        line.encode_wire(out);
    }
}

/// `JukeboxSong.DIRECT_STREAM_CODEC` (`JukeboxSong`): sound holder, component, float, VarInt.
fn decode_jukebox_song(r: &mut &[u8]) -> Result<JukeboxSong, DecodeError> {
    Ok(JukeboxSong {
        sound_event: SoundEvent::decode(r)?,
        description: Text::decode_wire(r)?,
        length_in_seconds: f32::decode(r)?,
        comparator_output: VarInt::decode(r)?.0,
    })
}

/// `TrimMaterial.DIRECT_STREAM_CODEC` (`TrimMaterial`): palette id, then the description component.
fn decode_trim_material(r: &mut &[u8]) -> Result<TrimMaterialValue, DecodeError> {
    Ok(TrimMaterialValue { palette_id: Identifier::decode(r)?, description: Text::decode_wire(r)? })
}

/// `PaintingVariant.DIRECT_STREAM_CODEC` (`PaintingVariant`): width and height (VarInts), asset id,
/// then optional title and author components (`TRUSTED_OPTIONAL_STREAM_CODEC`).
fn decode_painting_variant(r: &mut &[u8]) -> Result<PaintingVariantValue, DecodeError> {
    Ok(PaintingVariantValue {
        width: VarInt::decode(r)?.0,
        height: VarInt::decode(r)?.0,
        asset_id: Identifier::decode(r)?,
        title: read_opt(r, Text::decode_wire)?,
        author: read_opt(r, Text::decode_wire)?,
    })
}

impl Encode for ConsumeEffect {
    fn encode(&self, out: &mut Vec<u8>) {
        let name: &str = match self {
            ConsumeEffect::ApplyEffects { .. } => "apply_effects",
            ConsumeEffect::RemoveEffects(_) => "remove_effects",
            ConsumeEffect::ClearAll => "clear_all_effects",
            ConsumeEffect::TeleportRandomly { .. } => "teleport_randomly",
            ConsumeEffect::PlaySound(_) => "play_sound",
        };
        // Registry entries are stored namespaced (`minecraft:apply_effects`),
        // and the decoder maps them back through `short_name`; the encode side
        // has to put the namespace back or every consumable item loses its
        // `consumable` component on a round trip (id -1 is not decodable).
        let id = mc_data::registry::with_minecraft_prefix(name, |full| {
            mc_data::registry::protocol_id("minecraft:consume_effect_type", full)
        })
        .unwrap_or(-1);
        VarInt(id).encode(out);
        match self {
            ConsumeEffect::ApplyEffects { effects, probability } => {
                write_list(effects, out, |e, o| e.encode(o));
                probability.encode(out);
            }
            ConsumeEffect::RemoveEffects(set) => set.encode(out),
            ConsumeEffect::ClearAll => {}
            ConsumeEffect::TeleportRandomly { diameter, directional_particles } => {
                diameter.encode(out);
                directional_particles.encode(out);
            }
            ConsumeEffect::PlaySound(s) => s.encode(out),
        }
    }
}

impl Decode<'_> for ConsumeEffect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        let name = mc_data::registry::entry_name("minecraft:consume_effect_type", id)
            .map(short_name)
            .map(str::to_string)
            .ok_or(DecodeError::UnknownComponent(id))?;
        Ok(match name.as_str() {
            "apply_effects" => ConsumeEffect::ApplyEffects {
                effects: read_list(r, 1024, |r| MobEffectInstance::decode(r))?,
                probability: f32::decode(r)?,
            },
            "remove_effects" => ConsumeEffect::RemoveEffects(HolderSet::decode(r)?),
            "clear_all_effects" => ConsumeEffect::ClearAll,
            "teleport_randomly" => ConsumeEffect::TeleportRandomly {
                diameter: f32::decode(r)?,
                directional_particles: bool::decode(r)?,
            },
            "play_sound" => ConsumeEffect::PlaySound(SoundEvent::decode(r)?),
            _ => return Err(DecodeError::UnknownComponent(id)),
        })
    }
}

impl Encode for Equippable {
    fn encode(&self, out: &mut Vec<u8>) {
        self.slot.encode(out);
        self.equip_sound.encode(out);
        encode_opt_id(&self.asset_id, out);
        encode_opt_id(&self.camera_overlay, out);
        write_opt(&self.allowed_entities, out, |s, o| s.encode(o));
        self.dispensable.encode(out);
        self.swappable.encode(out);
        self.damage_on_hurt.encode(out);
        self.equip_on_interact.encode(out);
        self.can_be_sheared.encode(out);
        self.shearing_sound.encode(out);
    }
}
impl Decode<'_> for Equippable {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Equippable {
            slot: EquipmentSlot::decode(r)?,
            equip_sound: SoundEvent::decode(r)?,
            asset_id: decode_opt_id(r)?,
            camera_overlay: decode_opt_id(r)?,
            allowed_entities: read_opt(r, |r| HolderSet::decode(r))?,
            dispensable: bool::decode(r)?,
            swappable: bool::decode(r)?,
            damage_on_hurt: bool::decode(r)?,
            equip_on_interact: bool::decode(r)?,
            can_be_sheared: bool::decode(r)?,
            shearing_sound: SoundEvent::decode(r)?,
        })
    }
}

impl Encode for BlocksAttacks {
    fn encode(&self, out: &mut Vec<u8>) {
        self.block_delay_seconds.encode(out);
        self.disable_cooldown_scale.encode(out);
        write_list(&self.damage_reductions, out, |d, o| {
            d.horizontal_blocking_angle.encode(o);
            write_opt(&d.damage_type, o, |s, o2| s.encode(o2));
            d.base.encode(o);
            d.factor.encode(o);
        });
        self.item_damage.threshold.encode(out);
        self.item_damage.base.encode(out);
        self.item_damage.factor.encode(out);
        write_opt(&self.bypassed_by, out, |s, o| s.encode(o));
        write_opt(&self.block_sound, out, |s, o| s.encode(o));
        write_opt(&self.disable_sound, out, |s, o| s.encode(o));
    }
}
impl Decode<'_> for BlocksAttacks {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(BlocksAttacks {
            block_delay_seconds: f32::decode(r)?,
            disable_cooldown_scale: f32::decode(r)?,
            damage_reductions: read_list(r, 1024, |r| {
                Ok(DamageReduction {
                    horizontal_blocking_angle: f32::decode(r)?,
                    damage_type: read_opt(r, |r| HolderSet::decode(r))?,
                    base: f32::decode(r)?,
                    factor: f32::decode(r)?,
                })
            })?,
            item_damage: ItemDamageFunction {
                threshold: f32::decode(r)?,
                base: f32::decode(r)?,
                factor: f32::decode(r)?,
            },
            bypassed_by: read_opt(r, |r| HolderSet::decode(r))?,
            block_sound: read_opt(r, |r| SoundEvent::decode(r))?,
            disable_sound: read_opt(r, |r| SoundEvent::decode(r))?,
        })
    }
}

impl DataComponent {
    /// Decode one component value of registry id `id` (name resolved via
    /// mc-data). `r` must be exactly the delimited value bytes.
    pub fn decode_typed(id: i32, r: &mut &[u8]) -> Result<Self, DecodeError> {
        let Some(full) = component_name(id) else {
            return Err(DecodeError::UnknownComponent(id));
        };
        let name = short_name(&full);
        Ok(match name {
            "max_stack_size" | "max_damage" | "damage" | "repair_cost"
            | "additional_trade_cost" | "ominous_bottle_amplifier" => {
                DataComponent::Int(VarInt::decode(r)?.0)
            }
            // `MapId.STREAM_CODEC` (`MapId`) wraps the same VarInt in MapId.
            "map_id" => DataComponent::MapId(VarInt::decode(r)?.0),
            "minimum_attack_charge" | "potion_duration_scale" => {
                DataComponent::Float(f32::decode(r)?)
            }
            "enchantment_glint_override" => DataComponent::Bool(bool::decode(r)?),
            "unbreakable" | "creative_slot_lock" | "glider" | "waxed" => DataComponent::Unit,
            "custom_name" | "item_name" => DataComponent::Component(Box::new(Text::decode_wire(r)?)),
            // `InstrumentComponent.STREAM_CODEC` (`InstrumentComponent`) is
            // `ByteBufCodecs.holder(INSTRUMENT, DIRECT)`: id + 1, or 0 and an inline `Instrument`. The port has no
            // inline instrument, so `0` is refused (reading it as an id would leave its payload unread), and an
            // id the registry lacks is refused as `byIdOrThrow` does.
            "instrument" => DataComponent::Instrument(match VarInt::decode(r)?.0 {
                0 => return Err(DecodeError::Other("inline instrument holders are not supported".into())),
                id => check_wire_holder("minecraft:instrument", id)?,
            }),
            "item_model" | "tooltip_style" | "note_block_sound" => {
                DataComponent::Identifier(Identifier::decode(r)?)
            }
            "lore" => DataComponent::Lore(read_list(r, 256, |r| Text::decode_wire(r))?),
            "rarity" => DataComponent::Rarity(VarInt::decode(r)?.0),
            "enchantments" | "stored_enchantments" => {
                let n = VarInt::decode(r)?.0;
                if !(0..=1024).contains(&n) {
                    return Err(DecodeError::InvalidLength { len: n, max: 1024 });
                }
                let mut v = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let enchantment = check_registry_id("minecraft:enchantment", VarInt::decode(r)?.0)?;
                    v.push((enchantment, VarInt::decode(r)?.0));
                }
                DataComponent::Enchantments(v)
            }
            "attribute_modifiers" => {
                DataComponent::AttributeModifiers(read_list(r, 256, |r| {
                    Ok(AttributeModifierEntry {
                        attribute: check_registry_id("minecraft:attribute", VarInt::decode(r)?.0)?,
                        modifier_id: Identifier::decode(r)?,
                        amount: f64::decode(r)?,
                        operation: VarInt::decode(r)?.0,
                        slot: EquipmentSlotGroup::decode(r)?,
                        display: match VarInt::decode(r)?.0 {
                            0 => AttributeDisplay::Default,
                            1 => AttributeDisplay::Hidden,
                            2 => AttributeDisplay::Override(Box::new(Text::decode_wire(r)?)),
                            other => {
                                return Err(DecodeError::Other(format!(
                                    "bad attribute display type {other}"
                                )))
                            }
                        },
                    })
                })?)
            }
            "custom_model_data" => DataComponent::CustomModelData(CustomModelData {
                floats: read_list(r, 1024, |r| f32::decode(r))?,
                flags: read_list(r, 1024, |r| bool::decode(r))?,
                strings: read_list(r, 1024, |r| read_utf8(r, 32767))?,
                colors: read_list(r, 1024, |r| i32::decode(r))?,
            }),
            "tooltip_display" => {
                let split_lines = bool::decode(r)?;
                let hide_tooltip = bool::decode(r)?;
                let hidden_components = read_list(r, 1024, |r| Ok(VarInt::decode(r)?.0))?;
                DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components }
            }
            "food" => DataComponent::Food {
                nutrition: VarInt::decode(r)?.0,
                saturation: f32::decode(r)?,
                can_always_eat: bool::decode(r)?,
            },
            "consumable" => DataComponent::Consumable(Consumable {
                consume_seconds: f32::decode(r)?,
                animation: VarInt::decode(r)?.0,
                sound: SoundEvent::decode(r)?,
                has_consume_particles: bool::decode(r)?,
                effects: read_list(r, 1024, |r| ConsumeEffect::decode(r))?,
            }),
            "use_cooldown" => DataComponent::UseCooldown {
                seconds: f32::decode(r)?,
                cooldown_group: read_opt(r, |r| Identifier::decode(r))?,
            },
            "use_remainder" => DataComponent::UseRemainder(Box::new(ItemStackTemplate::decode(r)?)),
            "tool" => DataComponent::Tool(Tool {
                rules: read_list(r, 1024, |r| {
                    Ok(ToolRule {
                        blocks: HolderSet::decode(r)?,
                        speed: read_opt(r, |r| f32::decode(r))?,
                        correct_for_drops: read_opt(r, |r| bool::decode(r))?,
                    })
                })?,
                default_mining_speed: f32::decode(r)?,
                damage_per_block: VarInt::decode(r)?.0,
                can_destroy_blocks_in_creative: bool::decode(r)?,
            }),
            "weapon" => DataComponent::Weapon {
                item_damage_per_attack: VarInt::decode(r)?.0,
                disable_blocking_for_seconds: f32::decode(r)?,
            },
            "equippable" => DataComponent::Equippable(Equippable::decode(r)?),
            "dyed_color" => DataComponent::DyedColor(i32::decode(r)?),
            "map_color" => DataComponent::MapColor(i32::decode(r)?),
            "map_post_processing" => DataComponent::MapPostProcessing(VarInt::decode(r)?.0),
            // `DataComponents.DYE` = `DyeColor.STREAM_CODEC` (idMapper VarInt);
            // `banner_patterns` = `BannerPatternLayers.STREAM_CODEC`
            // (list of holderRegistry(BANNER_PATTERN) + DyeColor idMapper).
            "dye" => DataComponent::Dye(VarInt::decode(r)?.0),
            // `BASE_COLOR` = `DyeColor.STREAM_CODEC` (idMapper VarInt), like `dye`.
            "base_color" => DataComponent::BaseColor(VarInt::decode(r)?.0),
            "banner_patterns" => DataComponent::BannerPatterns(read_list(r, 256, |r| {
                let raw = VarInt::decode(r)?.0;
                let pattern = if raw > 0 {
                    check_registry_id("minecraft:banner_pattern", raw - 1)?
                } else {
                    let asset_id = Identifier::decode(r)?;
                    let _translation_key = read_utf8(r, 32767)?;
                    mc_data::registry::protocol_id("minecraft:banner_pattern", &asset_id.to_string())
                        .ok_or_else(|| DecodeError::Other(format!("unknown inline banner_pattern {asset_id}")))?
                };
                Ok((pattern, VarInt::decode(r)?.0))
            })?),
            "potion_contents" => DataComponent::PotionContents(PotionContents {
                potion: read_opt(r, |r| check_registry_id("minecraft:potion", VarInt::decode(r)?.0))?,
                custom_color: read_opt(r, |r| i32::decode(r))?,
                custom_effects: read_list(r, 1024, |r| MobEffectInstance::decode(r))?,
                custom_name: read_opt(r, |r| read_utf8(r, 32767))?,
            }),
            "charged_projectiles" | "bundle_contents" => {
                DataComponent::ItemStackTemplates(read_list(r, 256, |r| ItemStackTemplate::decode(r))?)
            }
            "container" => DataComponent::ContainerContents(read_list(r, 256, |r| {
                read_opt(r, |r| ItemStackTemplate::decode(r))
            })?),
            "lodestone_tracker" => DataComponent::LodestoneTracker(LodestoneTracker::decode(r)?),
            "profile" => DataComponent::Profile(ResolvableProfile::decode(r)?),
            "blocks_attacks" => DataComponent::BlocksAttacks(BlocksAttacks::decode(r)?),
            "entity_data" => DataComponent::EntityData {
                entity_type: check_registry_id("minecraft:entity_type", VarInt::decode(r)?.0)?,
                tag: nbt_helpers::read_compound(r)?,
            },
            "custom_data" | "bucket_entity_data" => {
                DataComponent::Nbt(nbt_helpers::read_tag(r)?)
            }
            "death_protection" => {
                DataComponent::DeathProtection(read_list(r, 256, |r| ConsumeEffect::decode(r))?)
            }
            // `SwingAnimation.STREAM_CODEC` (`SwingAnimation`): `attack_animation` and
            // `interact_animation` share it (`DataComponents`).
            "attack_animation" | "interact_animation" | "swing_animation" => DataComponent::SwingAnimation {
                animation: VarInt::decode(r)?.0,
                duration: VarInt::decode(r)?.0,
            },
            "fireworks" => DataComponent::Fireworks(Fireworks::decode(r)?),
            "firework_explosion" => DataComponent::FireworkExplosion(FireworkExplosion::decode(r)?),
            "pot_decorations" => {
                // `PotDecorations.STREAM_CODEC` (26.3) = four
                // `ItemStackTemplate.STREAM_CODEC.apply(ByteBufCodecs::optional)`
                // in back/left/right/front order (`PotDecorations`).
                let mut sides: [Option<ItemStackTemplate>; 4] = std::array::from_fn(|_| None);
                for side in sides.iter_mut() {
                    if bool::decode(r)? {
                        *side = Some(ItemStackTemplate::decode(r)?);
                    }
                }
                DataComponent::PotDecorations(sides)
            }
            "written_book_content" => DataComponent::WrittenBookContent(WrittenBookContent {
                title: read_filterable_string(r, 32)?,
                author: read_utf8(r, 32767)?,
                generation: VarInt::decode(r)?.0,
                // `ByteBufCodecs.list()` = unbounded (2147483647), matching the
                // `list()` applied to `Filterable.streamCodec(COMPONENT)`
                // (WrittenBookContent).
                pages: read_list(r, i32::MAX, read_filterable_text)?,
                resolved: bool::decode(r)?,
            }),
            "writable_book_content" => DataComponent::WritableBookContent(WritableBookContent {
                pages: read_list(r, 100, |r| read_filterable_string(r, 1024))?,
            }),
            "trim" => DataComponent::ArmorTrim(ArmorTrim::decode(r)?),
            // `SuspiciousStewEffects.STREAM_CODEC` = `Entry.STREAM_CODEC
            // .apply(list())`, Entry = (`MobEffect.STREAM_CODEC` VarInt id,
            // `VAR_INT` duration) (`SuspiciousStewEffects`).
            // Parsed so the value self-delimits inside multi-slot packets,
            // then kept as its exact value bytes.
            "suspicious_stew_effects" => {
                DataComponent::SuspiciousStewEffects(read_list(r, i32::MAX, |r| {
                    Ok((check_registry_id("minecraft:mob_effect", VarInt::decode(r)?.0)?, VarInt::decode(r)?.0))
                })?)
            }
            // `SulfurCubeContent.STREAM_CODEC` = `ItemStackTemplate.STREAM_CODEC
            // .map(...)` (`SulfurCubeContent`): one item stack
            // template. Parsed so the value self-delimits inside multi-slot
            // packets.
            "sulfur_cube_content" => {
                DataComponent::SulfurCubeContent(Box::new(ItemStackTemplate::decode(r)?))
            }
            // `UseEffects.STREAM_CODEC` (`UseEffects`): bool, bool, float.
            "use_effects" => DataComponent::UseEffects {
                can_sprint: bool::decode(r)?,
                interact_vibrations: bool::decode(r)?,
                speed_multiplier: f32::decode(r)?,
            },
            // `AttackRange.STREAM_CODEC` (`AttackRange`): six floats in record order.
            "attack_range" => DataComponent::AttackRange {
                min_reach: f32::decode(r)?,
                max_reach: f32::decode(r)?,
                min_creative_reach: f32::decode(r)?,
                max_creative_reach: f32::decode(r)?,
                hitbox_margin: f32::decode(r)?,
                mob_factor: f32::decode(r)?,
            },
            // `Enchantable.STREAM_CODEC` / `VillagerFood.STREAM_CODEC` (`VAR_INT`).
            "enchantable" => DataComponent::Enchantable(VarInt::decode(r)?.0),
            "villager_food" => DataComponent::VillagerFood(VarInt::decode(r)?.0),
            // `ByteBufCodecs.holderSet(...)` (`DamageResistant`, `Repairable`,
            // `DataComponents`).
            "damage_resistant" => DataComponent::DamageResistant(HolderSet::decode(r)?),
            "repairable" => DataComponent::Repairable(HolderSet::decode(r)?),
            "provides_banner_patterns" => DataComponent::ProvidesBannerPatterns(HolderSet::decode(r)?),
            // `MobVisibility.STREAM_CODEC` (`MobVisibility`): holder set, float.
            "mob_visibility" => DataComponent::MobVisibility {
                targeting_entity_types: HolderSet::decode(r)?,
                visibility: f32::decode(r)?,
            },
            // `PiercingWeapon.STREAM_CODEC` (`PiercingWeapon`): bool, bool, two `optional` sound holders.
            "piercing_weapon" => DataComponent::PiercingWeapon {
                deals_knockback: bool::decode(r)?,
                dismounts: bool::decode(r)?,
                sound: read_opt(r, |r| SoundEvent::decode(r))?,
                hit_sound: read_opt(r, |r| SoundEvent::decode(r))?,
            },
            // `KineticWeapon.STREAM_CODEC` (`KineticWeapon`): two VarInts, three optional
            // conditions, two floats, two optional sound holders.
            "kinetic_weapon" => DataComponent::KineticWeapon(KineticWeaponComponent {
                contact_cooldown_ticks: VarInt::decode(r)?.0,
                delay_ticks: VarInt::decode(r)?.0,
                dismount_conditions: read_opt(r, read_kinetic_condition)?,
                knockback_conditions: read_opt(r, read_kinetic_condition)?,
                damage_conditions: read_opt(r, read_kinetic_condition)?,
                forward_movement: f32::decode(r)?,
                damage_multiplier: f32::decode(r)?,
                sound: read_opt(r, |r| SoundEvent::decode(r))?,
                hit_sound: read_opt(r, |r| SoundEvent::decode(r))?,
            }),
            // `DataComponents`: `SoundEvent.STREAM_CODEC`, a holder.
            "break_sound" => DataComponent::BreakSound(SoundEvent::decode(r)?),
            // `JukeboxPlayable.STREAM_CODEC` (`JukeboxPlayable`): `JukeboxSong.STREAM_CODEC`, a holder.
            "jukebox_playable" => DataComponent::JukeboxPlayable(check_holder(
                Holder::decode_with(r, |r| decode_jukebox_song(r))?,
                "minecraft:jukebox_song",
            )?),
            // `BlockItemStateProperties.STREAM_CODEC` (`BlockItemStateProperties`): `ByteBufCodecs.map`,
            // a VarInt count then string pairs.
            "block_state" => DataComponent::BlockItemState(read_list(r, i32::MAX, |r| {
                Ok((read_utf8(r, 32767)?, read_utf8(r, 32767)?))
            })?),
            // `TypedEntityData.streamCodec(ByteBufCodecs.registry(BLOCK_ENTITY_TYPE))` (`DataComponents`).
            "block_entity_data" => DataComponent::BlockEntityData {
                block_entity_type: VarInt::decode(r)?.0,
                tag: nbt_helpers::read_compound(r)?,
            },
            // `Bees.STREAM_CODEC` = `Occupant.STREAM_CODEC.apply(list())` (`Bees`,
            // `BeehiveBlockEntity`).
            "bees" => DataComponent::Bees(read_list(r, i32::MAX, |r| {
                Ok(BeeOccupant {
                    entity_type: VarInt::decode(r)?.0,
                    entity_tag: nbt_helpers::read_compound(r)?,
                    ticks_in_hive: VarInt::decode(r)?.0,
                    min_ticks_in_hive: VarInt::decode(r)?.0,
                })
            })?),
            // `SignText.STREAM_CODEC` (`SignText`): four components, optional four filtered
            // components, DyeColor VarInt, glowing bool.
            "sign_text_front" | "sign_text_back" => {
                let messages = read_sign_lines(r)?;
                let filtered_messages = read_opt(r, read_sign_lines)?.unwrap_or_else(|| messages.clone());
                DataComponent::SignText(SignTextContent {
                    messages,
                    filtered_messages,
                    color: VarInt::decode(r)?.0,
                    has_glowing_text: bool::decode(r)?,
                })
            }
            // `ResolvableInt/ResolvableFloat.STREAM_CODEC` (`ByteBufCodecs.either`, true = constant).
            "compostable" => DataComponent::Compostable(read_resolvable(r, |r| i32::decode(r))?),
            "cooking_fuel" => DataComponent::CookingFuel {
                burn_time: read_resolvable(r, |r| i32::decode(r))?,
                speed_multiplier: read_resolvable(r, |r| f32::decode(r))?,
            },
            "brewing_fuel" => DataComponent::BrewingFuel {
                uses: read_resolvable(r, |r| i32::decode(r))?,
                speed_multiplier: read_resolvable(r, |r| f32::decode(r))?,
            },
            // `DyeColor.STREAM_CODEC` (idMapper VarInt) on the components named in `DataComponents`.
            "wolf/collar" | "cat/collar" | "sheep/color" | "shulker/color" | "tropical_fish/base_color"
            | "tropical_fish/pattern_color" | "cushion/color" => {
                DataComponent::DyeColorValue(VarInt::decode(r)?.0)
            }
            // Animal variant enums: `ByteBufCodecs.idMapper` (VarInt), `DataComponents`.
            "fox/variant" | "salmon/size" | "parrot/variant" | "tropical_fish/pattern" | "mooshroom/variant"
            | "rabbit/variant" | "llama/variant" | "axolotl/variant" | "horse/variant" => {
                DataComponent::VariantId(VarInt::decode(r)?.0)
            }
            // `ByteBufCodecs.holderRegistry` (plain VarInt entry id, no +1): `DataComponents`
            // registry holders and `DamageType.STREAM_CODEC` (`DamageType`).
            "villager/variant" | "wolf/variant" | "wolf/sound_variant" | "pig/variant" | "pig/sound_variant"
            | "cow/variant" | "cow/sound_variant" | "chicken/variant" | "chicken/sound_variant"
            | "zombie_nautilus/variant" | "frog/variant" | "cat/variant" | "cat/sound_variant"
            | "damage_type" => {
                DataComponent::RegistryEntry(check_registry_id(registry_entry_registry(name), VarInt::decode(r)?.0)?)
            }
            // `provides_trim_material` = `ByteBufCodecs.holder(TRIM_MATERIAL, DIRECT_STREAM_CODEC)` (`TrimMaterial`).
            "provides_trim_material" => DataComponent::ProvidesTrimMaterial(check_holder(
                Holder::decode_with(r, decode_trim_material)?,
                "minecraft:trim_material",
            )?),
            // `painting/variant` = `ByteBufCodecs.holder(PAINTING_VARIANT, DIRECT_STREAM_CODEC)` (`PaintingVariant`).
            "painting/variant" => DataComponent::PaintingVariant(check_holder(
                Holder::decode_with(r, decode_painting_variant)?,
                "minecraft:painting_variant",
            )?),
            // `holderRegistry` plain entry ids: `provides_pottery_pattern` (`DecoratedPotPatterns`),
            // `block_transformer` (`BlockTransformer`).
            "provides_pottery_pattern" | "block_transformer" => {
                DataComponent::RegistryEntry(check_registry_id(registry_entry_registry(name), VarInt::decode(r)?.0)?)
            }
            // `AdventureModePredicate.STREAM_CODEC` (`AdventureModePredicate`). A predicate with
            // component matchers is `UnsupportedComponent`, which the delimited patch decode drops.
            "can_place_on" | "can_break" => DataComponent::AdventureModePredicate(
                crate::adventure_predicate::decode(r).map_err(|e| match e {
                    DecodeError::UnsupportedComponent(_) => DecodeError::UnsupportedComponent(id),
                    DecodeError::SkippedComponent(_) => DecodeError::SkippedComponent(id),
                    other => other,
                })?,
            ),
            // Known component id, unimplemented codec: preserve the raw bytes, consuming them.
            _ => {
                let bytes = r.to_vec();
                *r = &r[r.len()..];
                DataComponent::Opaque(bytes)
            }
        })
    }

    /// Encode one component value. `id` must resolve to the name matching this
    /// variant's component kind (mismatched pairs still encode — the value
    /// codec is what matters on the wire).
    pub fn encode_typed(&self, id: i32, out: &mut Vec<u8>) {
        let name = component_name(id).map(|s| short_name(&s).to_string());
        match self {
            DataComponent::Int(v) => VarInt(*v).encode(out),
            DataComponent::Float(v) => v.encode(out),
            DataComponent::Bool(v) => v.encode(out),
            DataComponent::Unit => {}
            DataComponent::Component(t) => t.encode_wire(out),
            DataComponent::Identifier(id2) => id2.encode(out),
            DataComponent::Lore(lines) => write_list(lines, out, |t, o| t.encode_wire(o)),
            DataComponent::Rarity(v) => VarInt(*v).encode(out),
            DataComponent::Enchantments(m) => {
                VarInt(m.len() as i32).encode(out);
                for (e, l) in m {
                    VarInt(*e).encode(out);
                    VarInt(*l).encode(out);
                }
            }
            DataComponent::AttributeModifiers(mods) => {
                write_list(mods, out, |e, o| {
                    VarInt(e.attribute).encode(o);
                    e.modifier_id.encode(o);
                    e.amount.encode(o);
                    VarInt(e.operation).encode(o);
                    e.slot.encode(o);
                    match &e.display {
                        AttributeDisplay::Default => VarInt(0).encode(o),
                        AttributeDisplay::Hidden => VarInt(1).encode(o),
                        AttributeDisplay::Override(t) => {
                            VarInt(2).encode(o);
                            t.encode_wire(o);
                        }
                    }
                });
            }
            DataComponent::CustomModelData(d) => {
                write_list(&d.floats, out, |v, o| v.encode(o));
                write_list(&d.flags, out, |v, o| v.encode(o));
                write_list(&d.strings, out, |v, o| {
                    let _ = write_utf8(o, v, 32767);
                });
                write_list(&d.colors, out, |v, o| v.encode(o));
            }
            DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components } => {
                split_lines.encode(out);
                hide_tooltip.encode(out);
                write_list(hidden_components, out, |v, o| VarInt(*v).encode(o));
            }
            DataComponent::Food { nutrition, saturation, can_always_eat } => {
                VarInt(*nutrition).encode(out);
                saturation.encode(out);
                can_always_eat.encode(out);
            }
            DataComponent::Consumable(c) => {
                c.consume_seconds.encode(out);
                VarInt(c.animation).encode(out);
                c.sound.encode(out);
                c.has_consume_particles.encode(out);
                write_list(&c.effects, out, |e, o| e.encode(o));
            }
            DataComponent::UseCooldown { seconds, cooldown_group } => {
                seconds.encode(out);
                write_opt(cooldown_group, out, |v, o| v.encode(o));
            }
            DataComponent::UseRemainder(t) => t.encode(out),
            DataComponent::SulfurCubeContent(t) => t.encode(out),
            DataComponent::Tool(t) => {
                write_list(&t.rules, out, |rule, o| {
                    rule.blocks.encode(o);
                    write_opt(&rule.speed, o, |v, o2| v.encode(o2));
                    write_opt(&rule.correct_for_drops, o, |v, o2| v.encode(o2));
                });
                t.default_mining_speed.encode(out);
                VarInt(t.damage_per_block).encode(out);
                t.can_destroy_blocks_in_creative.encode(out);
            }
            DataComponent::Weapon { item_damage_per_attack, disable_blocking_for_seconds } => {
                VarInt(*item_damage_per_attack).encode(out);
                disable_blocking_for_seconds.encode(out);
            }
            DataComponent::Equippable(e) => e.encode(out),
            DataComponent::DyedColor(v) | DataComponent::MapColor(v) => v.encode(out),
            DataComponent::MapId(v) => VarInt(*v).encode(out),
            DataComponent::MapPostProcessing(v) => VarInt(*v).encode(out),
            DataComponent::AdventureModePredicate(tag) => {
                crate::adventure_predicate::encode(tag, out);
            }
            // Persistent-only (`is_network_synced`): `DataComponentPatch::encode` never reaches it.
            DataComponent::Recipes(_)
            | DataComponent::MapDecorations(_)
            | DataComponent::ContainerLoot { .. }
            | DataComponent::Lock(_)
            | DataComponent::DebugStickState(_)
            | DataComponent::IntangibleProjectile => {}
            DataComponent::UseEffects { can_sprint, interact_vibrations, speed_multiplier } => {
                can_sprint.encode(out);
                interact_vibrations.encode(out);
                speed_multiplier.encode(out);
            }
            DataComponent::AttackRange {
                min_reach,
                max_reach,
                min_creative_reach,
                max_creative_reach,
                hitbox_margin,
                mob_factor,
            } => {
                min_reach.encode(out);
                max_reach.encode(out);
                min_creative_reach.encode(out);
                max_creative_reach.encode(out);
                hitbox_margin.encode(out);
                mob_factor.encode(out);
            }
            DataComponent::Enchantable(v)
            | DataComponent::VillagerFood(v)
            | DataComponent::VariantId(v)
            | DataComponent::DyeColorValue(v)
            | DataComponent::RegistryEntry(v) => VarInt(*v).encode(out),
            DataComponent::DamageResistant(set)
            | DataComponent::Repairable(set)
            | DataComponent::ProvidesBannerPatterns(set) => set.encode(out),
            DataComponent::MobVisibility { targeting_entity_types, visibility } => {
                targeting_entity_types.encode(out);
                visibility.encode(out);
            }
            DataComponent::PiercingWeapon { deals_knockback, dismounts, sound, hit_sound } => {
                deals_knockback.encode(out);
                dismounts.encode(out);
                write_opt(sound, out, |s, o| s.encode(o));
                write_opt(hit_sound, out, |s, o| s.encode(o));
            }
            DataComponent::KineticWeapon(k) => {
                VarInt(k.contact_cooldown_ticks).encode(out);
                VarInt(k.delay_ticks).encode(out);
                write_opt(&k.dismount_conditions, out, write_kinetic_condition);
                write_opt(&k.knockback_conditions, out, write_kinetic_condition);
                write_opt(&k.damage_conditions, out, write_kinetic_condition);
                k.forward_movement.encode(out);
                k.damage_multiplier.encode(out);
                write_opt(&k.sound, out, |s, o| s.encode(o));
                write_opt(&k.hit_sound, out, |s, o| s.encode(o));
            }
            DataComponent::BreakSound(sound) => sound.encode(out),
            DataComponent::JukeboxPlayable(holder) => holder.encode_with(out, |song, o| {
                song.sound_event.encode(o);
                song.description.encode_wire(o);
                song.length_in_seconds.encode(o);
                VarInt(song.comparator_output).encode(o);
            }),
            DataComponent::BlockItemState(pairs) => write_list(pairs, out, |(k, v), o| {
                write_utf8(o, k, 32767);
                write_utf8(o, v, 32767);
            }),
            DataComponent::BlockEntityData { block_entity_type, tag } => {
                VarInt(*block_entity_type).encode(out);
                nbt_helpers::write_compound(tag, out);
            }
            DataComponent::Bees(bees) => write_list(bees, out, |b, o| {
                VarInt(b.entity_type).encode(o);
                nbt_helpers::write_compound(&b.entity_tag, o);
                VarInt(b.ticks_in_hive).encode(o);
                VarInt(b.min_ticks_in_hive).encode(o);
            }),
            DataComponent::SignText(text) => {
                write_sign_lines(&text.messages, out);
                if text.filtered_messages == text.messages {
                    false.encode(out);
                } else {
                    true.encode(out);
                    write_sign_lines(&text.filtered_messages, out);
                }
                VarInt(text.color).encode(out);
                text.has_glowing_text.encode(out);
            }
            DataComponent::Compostable(v) => write_resolvable(v, out, |x, o| x.encode(o)),
            DataComponent::CookingFuel { burn_time, speed_multiplier } => {
                write_resolvable(burn_time, out, |x, o| x.encode(o));
                write_resolvable(speed_multiplier, out, |x, o| x.encode(o));
            }
            DataComponent::BrewingFuel { uses, speed_multiplier } => {
                write_resolvable(uses, out, |x, o| x.encode(o));
                write_resolvable(speed_multiplier, out, |x, o| x.encode(o));
            }
            DataComponent::ProvidesTrimMaterial(holder) => holder.encode_with(out, |material, o| {
                material.palette_id.encode(o);
                material.description.encode_wire(o);
            }),
            DataComponent::PaintingVariant(holder) => holder.encode_with(out, |variant, o| {
                VarInt(variant.width).encode(o);
                VarInt(variant.height).encode(o);
                variant.asset_id.encode(o);
                write_opt(&variant.title, o, |t, o| t.encode_wire(o));
                write_opt(&variant.author, o, |t, o| t.encode_wire(o));
            }),
            DataComponent::Dye(v) => VarInt(*v).encode(out),
            DataComponent::BaseColor(v) => VarInt(*v).encode(out),
            DataComponent::BannerPatterns(layers) => {
                write_list(layers, out, |(pattern, color), o| {
                    VarInt(*pattern + 1).encode(o);
                    VarInt(*color).encode(o);
                });
            }
            DataComponent::PotionContents(p) => {
                write_opt(&p.potion, out, |v, o| VarInt(*v).encode(o));
                write_opt(&p.custom_color, out, |v, o| v.encode(o));
                write_list(&p.custom_effects, out, |e, o| e.encode(o));
                encode_opt_str(&p.custom_name, 32767, out);
            }
            DataComponent::ItemStackTemplates(v) => {
                write_list(v, out, |t, o| t.encode(o));
            }
            DataComponent::ContainerContents(v) => {
                write_list(v, out, |t, o| write_opt(t, o, |x, o2| x.encode(o2)));
            }
            DataComponent::LodestoneTracker(t) => t.encode(out),
            DataComponent::Profile(p) => p.encode(out),
            DataComponent::BlocksAttacks(b) => b.encode(out),
            DataComponent::EntityData { entity_type, tag } => {
                VarInt(*entity_type).encode(out);
                nbt_helpers::write_compound(tag, out);
            }
            DataComponent::Nbt(tag) => nbt_helpers::write_tag(tag, out),
            DataComponent::DeathProtection(effects) => {
                write_list(effects, out, |e, o| e.encode(o));
            }
            DataComponent::SwingAnimation { animation, duration } => {
                VarInt(*animation).encode(out);
                VarInt(*duration).encode(out);
            }
            DataComponent::Fireworks(f) => f.encode(out),
            DataComponent::FireworkExplosion(e) => e.encode(out),
            DataComponent::WrittenBookContent(w) => {
                write_filterable_string(&w.title, 32, out);
                let _ = write_utf8(out, &w.author, 32767);
                VarInt(w.generation).encode(out);
                write_list(&w.pages, out, write_filterable_text);
                w.resolved.encode(out);
            }
            DataComponent::WritableBookContent(w) => {
                write_list(&w.pages, out, |p, o| write_filterable_string(p, 1024, o));
            }
            DataComponent::ArmorTrim(t) => t.encode(out),
            DataComponent::PotDecorations(sides) => {
                // `PotDecorations.STREAM_CODEC` (26.3): back/left/right/front, each a
                // `ByteBufCodecs.optional`-wrapped `ItemStackTemplate` = present bool
                // + item id + count + patch (`PotDecorations`).
                for side in sides {
                    match side {
                        Some(template) => {
                            true.encode(out);
                            template.encode(out);
                        }
                        None => false.encode(out),
                    }
                }
            }
            DataComponent::SuspiciousStewEffects(effects) => {
                VarInt(effects.len() as i32).encode(out);
                for (effect, duration) in effects {
                    VarInt(*effect).encode(out);
                    VarInt(*duration).encode(out);
                }
            }
            DataComponent::Instrument(id) => VarInt(*id + 1).encode(out),
            DataComponent::Opaque(bytes) => out.extend_from_slice(bytes),
        }
        let _ = name;
    }
}

// ---------------------------------------------------------------------------
// HashedStack (serverbound container_click)
// ---------------------------------------------------------------------------

/// `HashedStack` (net.minecraft.network.HashedStack): optional Item with
/// count + `HashedPatchMap` of hashed component values. We can't invert the
/// hashes; the server re-resolves them against its own item palette.
#[derive(Debug, Clone, PartialEq)]
pub enum HashedStack {
    Empty,
    Item(ActualHashedStack),
}

/// `HashedStack.ActualItem`: the item id travels as the raw `minecraft:item`
/// registry id (`holderRegistry`, NOT id+1 — same id space as `ItemStack`,
/// which the oracle verifies as e.g. cobblestone = 0x23).
#[derive(Debug, Clone, PartialEq)]
pub struct ActualHashedStack {
    /// Raw `minecraft:item` registry id.
    pub item: i32,
    pub count: i32,
    pub patch: HashedPatchMap,
}

/// `HashedPatchMap`: added components map component id -> i32 hash
/// (`ByteBufCodecs.map(... INT, 256)`), removed is a set of component ids
/// (`collection(HashSet, registry codec, 256)`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HashedPatchMap {
    /// `(component_id, hash)` pairs.
    pub added: Vec<(i32, i32)>,
    pub removed: Vec<i32>,
}

impl Decode<'_> for HashedPatchMap {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        if !(0..=256).contains(&n) {
            return Err(DecodeError::InvalidLength { len: n, max: 256 });
        }
        let mut added = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let id = VarInt::decode(r)?.0;
            let hash = i32::decode(r)?;
            added.push((id, hash));
        }
        let m = VarInt::decode(r)?.0;
        if !(0..=256).contains(&m) {
            return Err(DecodeError::InvalidLength { len: m, max: 256 });
        }
        let mut removed = Vec::with_capacity(m as usize);
        for _ in 0..m {
            removed.push(VarInt::decode(r)?.0);
        }
        Ok(HashedPatchMap { added, removed })
    }
}

impl Encode for HashedPatchMap {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.added.len() as i32).encode(out);
        for (id, hash) in &self.added {
            VarInt(*id).encode(out);
            hash.encode(out);
        }
        VarInt(self.removed.len() as i32).encode(out);
        for id in &self.removed {
            VarInt(*id).encode(out);
        }
    }
}

impl Encode for HashedStack {
    /// `optional(ActualItem)` — mirror of [`Decode`] above (client-side
    /// `changed_slots`/`carried_item` in `container_click`).
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            HashedStack::Empty => false.encode(out),
            HashedStack::Item(a) => {
                true.encode(out);
                VarInt(a.item).encode(out);
                VarInt(a.count).encode(out);
                a.patch.encode(out);
            }
        }
    }
}

impl Decode<'_> for HashedStack {
    /// `HashedStack.STREAM_CODEC` = `optional(ActualItem)`: bool present +
    /// (item VarInt in the same raw-registry-id space as `ItemStack` + count
    /// VarInt + HashedPatchMap).
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        if !bool::decode(r)? {
            return Ok(HashedStack::Empty);
        }
        Ok(HashedStack::Item(ActualHashedStack {
            item: VarInt::decode(r)?.0,
            count: VarInt::decode(r)?.0,
            patch: HashedPatchMap::decode(r)?,
        }))
    }
}

impl HashedStack {
    /// Compare against a real stack: matches item id, count, and every hashed
    /// component (`HashedPatchMap.matches`, HashedPatchMap).
    /// `hash_of(component_id, value)` hashes a decoded component value; the
    /// server supplies its own hash generator (vanilla uses
    /// `HashGenerator`/`HashedPatchMap.HashGenerator` over the patched NBT).
    pub fn matches(
        &self,
        stack: &ItemStack,
        hash_of: &dyn Fn(i32, &DataComponent) -> i32,
    ) -> bool {
        match self {
            HashedStack::Empty => stack.is_empty(),
            HashedStack::Item(a) => {
                // `holderRegistry(minecraft:item)` writes the raw registry id
                // (same space as `ItemStack.encode`: cobblestone = 0x23).
                let item_id = stack.item.0 as i32;
                if a.item != item_id || a.count != stack.count {
                    return false;
                }
                // `HashedPatchMap.matches` (HashedPatchMap): the
                // removed set must EQUAL the patch's removed set — a
                // one-sided subset check lets a server-removed component the
                // client never removed compare as a match, so the resend the
                // client needs is skipped and the ghost persists.
                if a.patch.removed.len() != stack.patch.removed().len() {
                    return false;
                }
                for (i, rid) in a.patch.removed.iter().enumerate() {
                    if a.patch.removed[..i].contains(rid) || !stack.patch.removed().contains(rid) {
                        return false;
                    }
                }
                // Sizes of the *effective* added map must match, and added component
                // IDs must be unique so duplicate entries cannot mask omitted components.
                let synced = stack.patch.added().iter().filter(|(_, v)| v.is_network_synced()).count();
                if a.patch.added.len() != synced {
                    return false;
                }
                for (i, (id, expected)) in a.patch.added.iter().enumerate() {
                    if a.patch.added[..i].iter().any(|(prev, _)| prev == id) {
                        return false;
                    }
                    let Some(v) = stack.patch.get(*id) else {
                        return false;
                    };
                    if !v.is_network_synced() || hash_of(*id, v) != *expected {
                        return false;
                    }
                }
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ItemCost / MerchantOffer / MerchantOffers
// (`trading*`)
// ---------------------------------------------------------------------------

/// `DataComponentExactPredicate` — an exact-match component set used by
/// `ItemCost`. Wire form: `VarInt len` then `(VarInt typeId, full value)*`
/// (vanilla's predicate values use each component's own codec, the same bytes
/// [`DataComponentPatch`] writes). Trade data pins one component, the
/// `potion_contents` of `wandering_trader/water_bottle_emerald`; the empty
/// predicate is the common case, and the non-empty form round-trips.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DataComponentExactPredicate {
    pub entries: Vec<(i32, DataComponent)>,
}

impl DataComponentExactPredicate {
    pub const EMPTY: DataComponentExactPredicate = DataComponentExactPredicate { entries: Vec::new() };

    /// `DataComponentExactPredicate.asPatch` — the predicate's values as a
    /// component patch (used to build the cost's display stack).
    pub fn as_patch(&self) -> DataComponentPatch {
        DataComponentPatch::from_parts(self.entries.clone(), Vec::new())
    }

    /// `DataComponentExactPredicate.test`.
    pub fn test(&self, stack: &ItemStack) -> bool {
        self.entries
            .iter()
            .all(|(id, expected)| stack.patch.get(*id) == Some(expected))
    }
}

impl Encode for DataComponentExactPredicate {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entries.len() as i32).encode(out);
        for (id, value) in &self.entries {
            VarInt(*id).encode(out);
            value.encode_typed(*id, out);
        }
    }
}

impl Decode<'_> for DataComponentExactPredicate {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0;
        if !(0..=65536).contains(&count) {
            return Err(DecodeError::InvalidLength { len: count, max: 65536 });
        }
        let mut entries = Vec::with_capacity((count as usize).min(r.len()));
        for _ in 0..count {
            let id = VarInt::decode(r)?.0;
            let value = DataComponent::decode_typed(id, r)?;
            entries.push((id, value));
        }
        Ok(DataComponentExactPredicate { entries })
    }
}

/// `ItemCost` — one side of a trade (`ItemCost`).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemCost {
    pub item: Item,
    pub count: i32,
    pub components: DataComponentExactPredicate,
}

impl ItemCost {
    pub fn new(item: Item, count: i32) -> Self {
        Self { item, count, components: DataComponentExactPredicate::EMPTY }
    }

    /// `ItemCost.itemStack` — the cost as an item stack (the components
    /// predicate becomes its patch, `ItemCost`).
    pub fn item_stack(&self) -> ItemStack {
        ItemStack { item: self.item, count: self.count, patch: self.components.as_patch() }
    }

    /// `ItemCost.test` (`ItemCost`).
    pub fn test(&self, stack: &ItemStack) -> bool {
        stack.item == self.item && self.components.test(stack)
    }
}

impl Encode for ItemCost {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.item.0 as i32).encode(out);
        VarInt(self.count).encode(out);
        self.components.encode(out);
    }
}

impl Decode<'_> for ItemCost {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        if id < 0 || id > u16::MAX as i32 {
            return Err(DecodeError::Other(format!("bad item registry id {id}")));
        }
        let count = VarInt::decode(r)?.0;
        let components = DataComponentExactPredicate::decode(r)?;
        Ok(ItemCost { item: Item(id as u16), count, components })
    }
}

fn encode_optional_cost(out: &mut Vec<u8>, cost: &Option<ItemCost>) {
    match cost {
        None => false.encode(out),
        Some(c) => {
            true.encode(out);
            c.encode(out);
        }
    }
}
fn decode_optional_cost(r: &mut &[u8]) -> Result<Option<ItemCost>, DecodeError> {
    // `ByteBufCodecs::optional` — a leading bool, not a length prefix.
    let present = bool::decode(r)?;
    if present { Ok(Some(ItemCost::decode(r)?)) } else { Ok(None) }
}

/// `MerchantOffer` (`MerchantOffer`) — one trade.
#[derive(Debug, Clone, PartialEq)]
pub struct MerchantOffer {
    pub base_cost_a: ItemCost,
    pub cost_b: Option<ItemCost>,
    pub result: ItemStack,
    pub uses: i32,
    pub max_uses: i32,
    pub reward_exp: bool,
    pub special_price_diff: i32,
    pub demand: i32,
    pub price_multiplier: f32,
    pub xp: i32,
}

impl MerchantOffer {
    /// `MerchantOffer(ItemCost, Optional<ItemCost>, ItemStack, int maxUses,
    /// int xp, float priceMultiplier)` (`MerchantOffer`).
    pub fn new(
        base_cost_a: ItemCost,
        cost_b: Option<ItemCost>,
        result: ItemStack,
        max_uses: i32,
        xp: i32,
        price_multiplier: f32,
    ) -> Self {
        Self {
            base_cost_a,
            cost_b,
            result,
            uses: 0,
            max_uses,
            reward_exp: true,
            special_price_diff: 0,
            demand: 0,
            price_multiplier,
            xp,
        }
    }

    /// `getModifiedCostCount` (`MerchantOffer`).
    pub fn modified_cost_count(&self, cost: &ItemCost) -> i32 {
        let base_price = cost.count;
        // `Mth.floor(basePrice * this.demand * this.priceMultiplier)` — the
        // count × demand product is 32-bit integer math first, then the
        // float multiply (`MerchantOffer`).
        let demand_diff = ((base_price.wrapping_mul(self.demand)) as f32 * self.price_multiplier)
            .floor() as i32;
        // `Mth.clamp(…, 1, cost.itemStack().getMaxStackSize())`.
        let max_stack = cost.item.max_stack_size() as i32;
        (base_price + demand_diff.max(0) + self.special_price_diff).clamp(1, max_stack.max(1))
    }

    /// `getCostA`.
    pub fn get_cost_a(&self) -> ItemStack {
        let mut stack = self.base_cost_a.item_stack();
        stack.count = self.modified_cost_count(&self.base_cost_a);
        stack
    }

    /// `getCostB`.
    pub fn get_cost_b(&self) -> ItemStack {
        self.cost_b.as_ref().map(|c| c.item_stack()).unwrap_or_else(|| ItemStack {
            item: Item::AIR,
            count: 0,
            patch: DataComponentPatch::default(),
        })
    }

    /// `getResult`.
    pub fn get_result(&self) -> &ItemStack {
        &self.result
    }

    /// `updateDemand` (`MerchantOffer`).
    pub fn update_demand(&mut self) {
        self.demand += self.uses - (self.max_uses - self.uses);
    }

    /// `assemble`.
    pub fn assemble(&self) -> ItemStack {
        self.result.clone()
    }

    /// `isOutOfStock`.
    pub fn is_out_of_stock(&self) -> bool {
        self.uses >= self.max_uses
    }

    /// `needsRestock`.
    pub fn needs_restock(&self) -> bool {
        self.uses > 0
    }

    /// `satisfiedBy` (`MerchantOffer`).
    pub fn satisfied_by(&self, buy_a: &ItemStack, buy_b: &ItemStack) -> bool {
        if !self.base_cost_a.test(buy_a) || buy_a.count < self.modified_cost_count(&self.base_cost_a) {
            return false;
        }
        match &self.cost_b {
            None => buy_b.is_empty(),
            Some(cost) => cost.test(buy_b) && buy_b.count >= cost.count,
        }
    }

    /// `take` (`MerchantOffer`).
    pub fn take(&self, buy_a: &mut ItemStack, buy_b: &mut ItemStack) -> bool {
        if !self.satisfied_by(buy_a, buy_b) {
            return false;
        }
        buy_a.count -= self.get_cost_a().count;
        let cost_b = self.get_cost_b();
        if !cost_b.is_empty() {
            buy_b.count -= cost_b.count;
        }
        true
    }

    /// `MerchantOffer(offer)` copy ctor (`MerchantOffer`).
    pub fn copy_offer(&self) -> Self {
        self.clone()
    }
}

impl Encode for MerchantOffer {
    /// `MerchantOffer.writeToStream` (`MerchantOffer`).
    fn encode(&self, out: &mut Vec<u8>) {
        self.base_cost_a.encode(out);
        self.result.encode(out);
        encode_optional_cost(out, &self.cost_b);
        out.push(self.is_out_of_stock() as u8);
        out.extend_from_slice(&self.uses.to_be_bytes());
        out.extend_from_slice(&self.max_uses.to_be_bytes());
        out.extend_from_slice(&self.xp.to_be_bytes());
        out.extend_from_slice(&self.special_price_diff.to_be_bytes());
        out.extend_from_slice(&self.price_multiplier.to_be_bytes());
        out.extend_from_slice(&self.demand.to_be_bytes());
    }
}

impl Decode<'_> for MerchantOffer {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let base_cost_a = ItemCost::decode(r)?;
        let result = ItemStack::decode(r)?;
        let cost_b = decode_optional_cost(r)?;
        let exhausted = u8::decode(r)? != 0;
        let uses = i32::from_be_bytes(crate::take(r, 4)?.try_into().map_err(|_| DecodeError::Other("i32".into()))?);
        let max_uses = i32::from_be_bytes(crate::take(r, 4)?.try_into().map_err(|_| DecodeError::Other("i32".into()))?);
        let xp = i32::from_be_bytes(crate::take(r, 4)?.try_into().map_err(|_| DecodeError::Other("i32".into()))?);
        let special_price_diff = i32::from_be_bytes(crate::take(r, 4)?.try_into().map_err(|_| DecodeError::Other("i32".into()))?);
        let bytes: [u8; 4] = crate::take(r, 4)?
            .try_into()
            .map_err(|_| DecodeError::Other("f32 read".into()))?;
        let price_multiplier = f32::from_be_bytes(bytes);
        let demand = i32::from_be_bytes(crate::take(r, 4)?.try_into().map_err(|_| DecodeError::Other("i32".into()))?);
        Ok(MerchantOffer {
            base_cost_a,
            cost_b,
            result,
            uses: if exhausted { max_uses } else { uses },
            max_uses,
            reward_exp: true,
            special_price_diff,
            demand,
            price_multiplier,
            xp,
        })
    }
}

/// `MerchantOffers` (`MerchantOffers`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MerchantOffers(pub Vec<MerchantOffer>);

impl MerchantOffers {
    pub fn new() -> Self {
        Self(Vec::new())
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn get(&self, i: usize) -> Option<&MerchantOffer> {
        self.0.get(i)
    }
    pub fn get_mut(&mut self, i: usize) -> Option<&mut MerchantOffer> {
        self.0.get_mut(i)
    }
    pub fn iter(&self) -> impl Iterator<Item = &MerchantOffer> {
        self.0.iter()
    }
    pub fn push(&mut self, offer: MerchantOffer) {
        self.0.push(offer);
    }

    /// `getRecipeFor` (`MerchantOffers`).
    pub fn get_recipe_for(
        &self,
        buy_a: &ItemStack,
        buy_b: &ItemStack,
        selection_hint: i32,
    ) -> Option<&MerchantOffer> {
        if selection_hint > 0 && (selection_hint as usize) < self.0.len() {
            let offer = &self.0[selection_hint as usize];
            return if offer.satisfied_by(buy_a, buy_b) { Some(offer) } else { None };
        }
        self.0.iter().find(|o| o.satisfied_by(buy_a, buy_b))
    }

    /// `copy`.
    pub fn copy(&self) -> MerchantOffers {
        MerchantOffers(self.0.iter().map(|o| o.copy_offer()).collect())
    }
}

impl Encode for MerchantOffers {
    /// `ByteBufCodecs.collection` — a `VarInt` count then each offer.
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0.len() as i32).encode(out);
        for offer in &self.0 {
            offer.encode(out);
        }
    }
}

impl Decode<'_> for MerchantOffers {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0;
        if !(0..=65536).contains(&count) {
            return Err(DecodeError::InvalidLength { len: count, max: 65536 });
        }
        let mut offers = Vec::with_capacity((count as usize).min(r.len()));
        for _ in 0..count {
            offers.push(MerchantOffer::decode(r)?);
        }
        Ok(MerchantOffers(offers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component_id(name: &str) -> i32 {
        mc_data::registry::protocol_id(
            "minecraft:data_component_type",
            &format!("minecraft:{name}"),
        )
        .unwrap_or_else(|| panic!("unknown component {name}"))
    }

    /// Encode one component value exactly as `TypedDataComponent.encodeCap`
    /// does (value bytes only — the length prefix belongs to the patch).
    fn enc(name: &str, c: &DataComponent) -> Vec<u8> {
        let mut out = Vec::new();
        c.encode_typed(component_id(name), &mut out);
        out
    }

    /// `ByteBufCodecs.GAME_PROFILE_PROPERTIES` (`ByteBufCodecs`) writes
    /// `writeCount(output, properties.size(), 16)` and every client decodes it with
    /// `readCount(input, 16)`, so a 17th entry must never reach the wire: vanilla throws
    /// `EncoderException`, a client throws on decode. Fail-before: the writer emitted the raw
    /// count (`debug_assert!` fired in a debug build, 17 went out in a release build).
    #[test]
    fn game_profile_encode_caps_properties_at_the_wire_limit() {
        let props: Vec<ProfileProperty> = (0..MAX_PROFILE_PROPERTIES + 1)
            .map(|i| ProfileProperty { name: format!("p{i}"), value: "v".into(), signature: None })
            .collect();
        let mut out = Vec::new();
        encode_properties(&props, &mut out);
        let mut r: &[u8] = &out;
        assert_eq!(VarInt::decode(&mut r).expect("count").0 as usize, MAX_PROFILE_PROPERTIES);
        assert_eq!(
            decode_properties(&mut &out[..]).expect("a client decodes the capped list").len(),
            MAX_PROFILE_PROPERTIES
        );
        // At or below the cap the count is the list's own.
        let exact = &props[..MAX_PROFILE_PROPERTIES];
        let mut out = Vec::new();
        encode_properties(exact, &mut out);
        assert_eq!(
            decode_properties(&mut &out[..]).expect("decode").len(),
            MAX_PROFILE_PROPERTIES
        );
    }

    /// `ResolvableProfile.CODEC` reads an unbounded `properties` list from NBT, but the profile
    /// is later sent as `GAME_PROFILE_PROPERTIES` (`ByteBufCodecs`), whose
    /// `writeCount(output, properties.size(), 16)` throws above 16, so `from_nbt_tag` cuts the
    /// list. A datapack item (`item_name`/`profile` component, `text` `object` player field) with
    /// 17 hand-written properties therefore keeps the first 16 instead of handing every client a
    /// profile its decoder rejects. Fail-before: all 17 entries were kept and `encode_properties`
    /// had to drop the 17th at the wire form.
    #[test]
    fn nbt_profile_truncates_properties_to_the_wire_limit() {
        let properties: Vec<Tag> = (0..MAX_PROFILE_PROPERTIES + 1)
            .map(|i| {
                let mut pc = Compound::new();
                pc.insert("name", Tag::String(format!("p{i}")));
                pc.insert("value", Tag::String(format!("v{i}")));
                Tag::Compound(pc)
            })
            .collect();
        let mut c = Compound::new();
        c.insert("name", Tag::String("Head".to_string()));
        c.insert("properties", Tag::List(List::from_vec(properties)));
        let profile = ResolvableProfile::from_nbt_tag(&Tag::Compound(c)).expect("nbt profile");
        let ProfileOrPartial::Partial(p) = &profile.profile else {
            panic!("a name+properties compound decodes as Partial")
        };
        assert_eq!(p.name.as_deref(), Some("Head"));
        let names: Vec<&str> = p.properties.iter().map(|prop| prop.name.as_str()).collect();
        let expected: Vec<String> = (0..MAX_PROFILE_PROPERTIES).map(|i| format!("p{i}")).collect();
        assert_eq!(
            names,
            expected.iter().map(String::as_str).collect::<Vec<_>>(),
            "17 NBT properties are cut to 16, keeping the first 16 in order"
        );
        assert_eq!(p.properties[MAX_PROFILE_PROPERTIES - 1].value, "v15");
    }

    /// Decode the value bytes and assert it round-trips to the same value.
    fn roundtrip(name: &str, c: &DataComponent) -> Vec<u8> {
        let bytes = enc(name, c);
        let mut r: &[u8] = &bytes;
        let back = DataComponent::decode_typed(component_id(name), &mut r).expect("decode");
        assert_eq!(&back, c, "{name} did not round-trip");
        assert!(r.is_empty(), "{name} left {} trailing bytes", r.len());
        bytes
    }

    /// `MapId.STREAM_CODEC` is a VarInt wrapped in `MapId` (`MapId`),
    /// not the generic integer component used by durability and stack limits.
    #[test]
    fn map_id_round_trips_as_its_typed_variant() {
        assert_eq!(roundtrip("map_id", &DataComponent::MapId(7)), [0x07]);
        assert_eq!(roundtrip("map_id", &DataComponent::MapId(0)), [0x00]);
    }

    /// `DyedItemColor.STREAM_CODEC` = `ByteBufCodecs.INT`
    /// (DyedItemColor) — plain big-endian i32.
    #[test]
    fn dyed_color_vanilla_bytes() {
        // 16711680 = 0x00FF0000 -> 00 FF 00 00.
        assert_eq!(roundtrip("dyed_color", &DataComponent::DyedColor(16711680)), [0x00, 0xff, 0x00, 0x00]);
        // Negative colours travel as the same bits (0xFFFFFFFF).
        assert_eq!(roundtrip("dyed_color", &DataComponent::DyedColor(-1)), [0xff, 0xff, 0xff, 0xff]);
    }

    /// `BASE_COLOR` = `DyeColor.STREAM_CODEC` (idMapper VarInt), like `dye`: red
    /// (14) is one byte, and the shield decoration recipe writes it.
    #[test]
    fn base_color_vanilla_bytes() {
        assert_eq!(roundtrip("base_color", &DataComponent::BaseColor(14)), [0x0e]);
        assert_eq!(roundtrip("base_color", &DataComponent::BaseColor(15)), [0x0f]);
    }

    /// `ItemLore.STREAM_CODEC` = `ComponentSerialization.STREAM_CODEC
    /// .apply(ByteBufCodecs.list(256))` (ItemLore): VarInt count,
    /// then each component as network NBT (a plain literal collapses to a
    /// string tag: `08 | u16 len | bytes`).
    #[test]
    fn lore_vanilla_bytes() {
        let c = DataComponent::Lore(vec![Text::literal("line1")]);
        assert_eq!(
            roundtrip("lore", &c),
            [0x01, 0x08, 0x00, 0x05, 0x6c, 0x69, 0x6e, 0x65, 0x31]
        );
        // Empty lore is a bare zero count.
        assert_eq!(roundtrip("lore", &DataComponent::Lore(Vec::new())), [0x00]);
    }

    /// `WrittenBookContent.STREAM_CODEC` (WrittenBookContent):
    /// `Filterable<String> title` — `stringUtf8(32)` + optional filtered
    /// (`01 54` = "T", `00` = none); `author` `STRING_UTF8` (`01 41` = "A");
    /// `VarInt generation` (`02`); `list()` of `Filterable<Component>` pages —
    /// count `01`, page `08 00 02 68 69` = NBT string "hi", `00` = no filtered;
    /// `bool resolved` (`00`).
    #[test]
    fn written_book_content_vanilla_bytes() {
        let c = DataComponent::WrittenBookContent(WrittenBookContent {
            title: Filterable::raw("T".to_string()),
            author: "A".to_string(),
            generation: 2,
            pages: vec![Filterable::raw(Text::literal("hi"))],
            resolved: false,
        });
        assert_eq!(
            roundtrip("written_book_content", &c),
            [
                0x01, 0x54, 0x00, // title: raw "T", no filtered
                0x01, 0x41, // author "A"
                0x02, // generation
                0x01, // one page
                0x08, 0x00, 0x02, 0x68, 0x69, // page component ("hi" as NBT string)
                0x00, // page has no filtered copy
                0x00, // resolved
            ]
        );
    }

    /// The filtered copy is a `bool` flag plus a second value
    /// (Filterable): title `{raw:"T",filtered:"U"}` = `01 54 01 01 55`.
    #[test]
    fn written_book_filtered_title_bytes() {
        let c = DataComponent::WrittenBookContent(WrittenBookContent {
            title: Filterable { raw: "T".to_string(), filtered: Some("U".to_string()) },
            author: "A".to_string(),
            generation: 0,
            pages: Vec::new(),
            resolved: true,
        });
        assert_eq!(
            roundtrip("written_book_content", &c),
            [
                0x01, 0x54, 0x01, 0x01, 0x55, // title raw "T" + filtered "U"
                0x01, 0x41, // author
                0x00, // generation 0
                0x00, // no pages
                0x01, // resolved
            ]
        );
    }

    /// A filtered page is `Filterable.streamCodec` (Filterable): the raw
    /// component (`08 00 02 68 69` = "hi"), a `bool` flag, then the filtered component
    /// (`08 00 02 48 49` = "HI"). A resolved book with that page ends in `01`.
    #[test]
    fn written_book_filtered_page_bytes() {
        let c = DataComponent::WrittenBookContent(WrittenBookContent {
            title: Filterable::raw("T".to_string()),
            author: "A".to_string(),
            generation: 0,
            pages: vec![Filterable {
                raw: Text::literal("hi"),
                filtered: Some(Text::literal("HI")),
            }],
            resolved: true,
        });
        assert_eq!(
            roundtrip("written_book_content", &c),
            [
                0x01, 0x54, 0x00, // title raw "T", no filtered
                0x01, 0x41, // author "A"
                0x00, // generation 0
                0x01, // one page
                0x08, 0x00, 0x02, 0x68, 0x69, // raw "hi"
                0x01, 0x08, 0x00, 0x02, 0x48, 0x49, // filtered flag + "HI"
                0x01, // resolved
            ]
        );
    }

    /// `WritableBookContent.STREAM_CODEC` (WritableBookContent):
    /// `list(100)` of `Filterable<String>` (`stringUtf8(1024)`).
    #[test]
    fn writable_book_content_vanilla_bytes() {
        let c = DataComponent::WritableBookContent(WritableBookContent {
            pages: vec![Filterable::raw("a".to_string()), Filterable::raw("b".to_string())],
        });
        assert_eq!(
            roundtrip("writable_book_content", &c),
            [
                0x02, // two pages
                0x01, 0x61, 0x00, // "a", no filtered
                0x01, 0x62, 0x00, // "b", no filtered
            ]
        );
    }

    /// `UseEffects.STREAM_CODEC` (`UseEffects`): bool, bool, float.
    #[test]
    fn use_effects_vanilla_bytes() {
        let c = DataComponent::UseEffects { can_sprint: true, interact_vibrations: false, speed_multiplier: 0.5 };
        assert_eq!(roundtrip("use_effects", &c), [&[0x01, 0x00][..], &0.5f32.to_be_bytes()[..]].concat());
    }

    /// `AttackRange.STREAM_CODEC` (`AttackRange`): six floats in record order.
    #[test]
    fn attack_range_vanilla_bytes() {
        let c = DataComponent::AttackRange {
            min_reach: 0.0,
            max_reach: 4.0,
            min_creative_reach: 0.5,
            max_creative_reach: 6.0,
            hitbox_margin: 0.25,
            mob_factor: 1.5,
        };
        let expected: Vec<u8> = [0.0f32, 4.0, 0.5, 6.0, 0.25, 1.5].iter().flat_map(|f| f.to_be_bytes()).collect();
        assert_eq!(roundtrip("attack_range", &c), expected);
    }

    /// `Enchantable.STREAM_CODEC` and `VillagerFood.STREAM_CODEC` are `VAR_INT` (`Enchantable`).
    #[test]
    fn enchantable_and_villager_food_vanilla_bytes() {
        assert_eq!(roundtrip("enchantable", &DataComponent::Enchantable(15)), [0x0f]);
        assert_eq!(roundtrip("villager_food", &DataComponent::VillagerFood(3)), [0x03]);
    }

    /// `ByteBufCodecs.holderSet` (`DamageResistant`): `VarInt 0` + tag identifier for a named set.
    #[test]
    fn damage_resistant_named_set_bytes() {
        let c = DataComponent::DamageResistant(HolderSet::NamedTag(Identifier::new("minecraft", "is_fire")));
        let mut expected = vec![0x00, 0x11];
        expected.extend_from_slice(b"minecraft:is_fire");
        assert_eq!(roundtrip("damage_resistant", &c), expected);
    }

    /// `Compostable.STREAM_CODEC` = `ResolvableInt.STREAM_CODEC` (`ByteBufCodecs.either`, `ResolvableInt`):
    /// `true` then `ByteBufCodecs.INT` for a constant.
    #[test]
    fn compostable_constant_bytes() {
        let c = DataComponent::Compostable(Resolvable::Constant(30));
        assert_eq!(roundtrip("compostable", &c), [0x01, 0x00, 0x00, 0x00, 0x1e]);
    }

    /// `BlockItemStateProperties.STREAM_CODEC` = `ByteBufCodecs.map` (`BlockItemStateProperties`):
    /// VarInt count, then the key and value strings in order.
    #[test]
    fn block_state_vanilla_bytes() {
        let c = DataComponent::BlockItemState(vec![("a".to_string(), "b".to_string())]);
        assert_eq!(roundtrip("block_state", &c), [0x01, 0x01, 0x61, 0x01, 0x62]);
    }

    /// `JukeboxPlayable.STREAM_CODEC` = `JukeboxSong.STREAM_CODEC` (`ByteBufCodecs.holder`): a reference is
    /// `entry_id + 1` (`JukeboxPlayable`, `JukeboxSong`).
    #[test]
    fn jukebox_playable_reference_bytes() {
        assert_eq!(roundtrip("jukebox_playable", &DataComponent::JukeboxPlayable(Holder::Reference(5))), [0x05]);
    }

    /// `SignText.STREAM_CODEC` (`SignText`): four components, an absent filtered list (`00`) when it
    /// equals the messages (`SignText`), the dye id, and the glowing flag.
    #[test]
    fn sign_text_vanilla_bytes() {
        let line = |s: &str| Text::literal(s);
        let c = DataComponent::SignText(SignTextContent {
            messages: vec![line("a"), line("b"), line("c"), line("d")],
            filtered_messages: vec![line("a"), line("b"), line("c"), line("d")],
            color: 14,
            has_glowing_text: true,
        });
        let mut expected = Vec::new();
        for s in ["a", "b", "c", "d"] {
            expected.extend_from_slice(&[0x08, 0x00, 0x01, s.as_bytes()[0]]);
        }
        expected.extend_from_slice(&[0x00, 0x0e, 0x01]);
        assert_eq!(roundtrip("sign_text_front", &c), expected);
    }

    /// `TrimMaterial.DIRECT_STREAM_CODEC` (`TrimMaterial`) inside `ByteBufCodecs.holder`: `VarInt 0`,
    /// the palette identifier, then the description component.
    #[test]
    fn provides_trim_material_direct_bytes() {
        let c = DataComponent::ProvidesTrimMaterial(Holder::Direct(TrimMaterialValue {
            palette_id: Identifier::new("minecraft", "custom"),
            description: Text::literal("Custom"),
        }));
        let mut expected = vec![0x00, 0x10];
        expected.extend_from_slice(b"minecraft:custom");
        expected.extend_from_slice(&[0x08, 0x00, 0x06]);
        expected.extend_from_slice(b"Custom");
        assert_eq!(roundtrip("provides_trim_material", &c), expected);
    }

    /// `ArmorTrim.STREAM_CODEC` = `TrimMaterial.STREAM_CODEC` then
    /// `TrimPattern.STREAM_CODEC` (ArmorTrim), each
    /// `ByteBufCodecs.holder(...)`: `VarInt registry_id + 1`
    /// (ByteBufCodecs). Gold is trim_material entry 4 and sentry
    /// is trim_pattern entry 8 in the vanilla configuration phase
    /// (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`, RegistryDataLoader),
    /// so the bytes are `05 09`.
    #[test]
    fn trim_vanilla_bytes() {
        assert_eq!(mc_data::synced::entry_id("minecraft:trim_material", "minecraft:gold"), Some(4));
        assert_eq!(mc_data::synced::entry_id("minecraft:trim_pattern", "minecraft:sentry"), Some(8));
        let c = DataComponent::ArmorTrim(ArmorTrim::reference(4, 8));
        assert_eq!(roundtrip("trim", &c), [0x05, 0x09]);
    }

    /// R6-62: a trim holder written as `0` carries its value inline (`ByteBufCodecs.holder(.., DIRECT)`,
    /// `TrimMaterial`, `TrimPattern`). It used to be read as a holder id, which
    /// misaligned the rest of the component.
    #[test]
    fn trim_inline_holders_round_trip() {
        let c = DataComponent::ArmorTrim(ArmorTrim {
            material: RegistryHolder { holder_id: 0 },
            pattern: RegistryHolder { holder_id: 0 },
            inline: Some(Box::new(InlineTrim {
                material: Some(TrimMaterialValue {
                    palette_id: "minecraft:gold".parse().expect("id"),
                    description: Text::literal("Gold"),
                }),
                pattern: Some(TrimPatternValue {
                    asset_id: "minecraft:sentry".parse().expect("id"),
                    description: Text::literal("Sentry"),
                    decal: true,
                }),
            })),
        });
        assert!(c.is_network_synced());
        roundtrip("trim", &c);
        // Mixed: an inline material and a referenced pattern.
        let mixed = DataComponent::ArmorTrim(ArmorTrim {
            material: RegistryHolder { holder_id: 0 },
            pattern: RegistryHolder::for_entry(8),
            inline: Some(Box::new(InlineTrim {
                material: Some(TrimMaterialValue {
                    palette_id: "minecraft:gold".parse().expect("id"),
                    description: Text::literal("Gold"),
                }),
                pattern: None,
            })),
        });
        roundtrip("trim", &mixed);
        // A `0` holder without its value cannot be written, so it stays off the wire.
        let bare = DataComponent::ArmorTrim(ArmorTrim {
            material: RegistryHolder { holder_id: 0 },
            pattern: RegistryHolder::for_entry(8),
            inline: None,
        });
        assert!(!bare.is_network_synced());
    }

    /// R6-112: `ByteBufCodecs.holder` decode is `byIdOrThrow` (`ByteBufCodecs`): an id the
    /// registry lacks is refused (a vanilla server disconnects the sender), for instruments and trim holders.
    #[test]
    fn unknown_holder_ids_are_refused_on_decode() {
        let instruments = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:instrument").expect("instrument registry").entries.len() as i32;
        let decode = |name: &str, bytes: Vec<u8>| DataComponent::decode_typed(component_id(name), &mut bytes.as_slice());
        // The last real instrument decodes, the next id does not, and an inline instrument is refused.
        let mut ok = Vec::new();
        VarInt(instruments).encode(&mut ok);
        assert_eq!(decode("instrument", ok).expect("last instrument"), DataComponent::Instrument(instruments - 1));
        let mut past = Vec::new();
        VarInt(instruments + 1).encode(&mut past);
        assert!(decode("instrument", past).is_err(), "an unknown instrument id must be refused");
        assert!(decode("instrument", vec![0]).is_err(), "an inline instrument is not supported");
        let mut huge = Vec::new();
        VarInt(1_000_000).encode(&mut huge);
        assert!(decode("instrument", huge.clone()).is_err());
        // Trim holders in `trim` and `provides_trim_material`.
        let mut trim = Vec::new();
        VarInt(1_000_000).encode(&mut trim);
        VarInt(1).encode(&mut trim);
        assert!(decode("trim", trim).is_err(), "an unknown trim material id must be refused");
        assert!(decode("provides_trim_material", huge).is_err());
    }

    /// R6-63: `can_break` / `can_place_on` are network-synchronized (`DataComponents`): a creative
    /// client's predicate decodes into the NBT form the server persists, and the server sends it back.
    #[test]
    fn adventure_predicates_cross_the_wire() {
        let predicate = mc_nbt::snbt::parse("{blocks:\"minecraft:stone\"}").expect("snbt");
        let c = DataComponent::AdventureModePredicate(predicate);
        assert!(c.is_network_synced());
        roundtrip("can_break", &c);
        roundtrip("can_place_on", &c);
        // Creative slot: the delimited decode keeps it (it used to fall to `Opaque`, which persistence drops).
        let mut patch = DataComponentPatch::default();
        assert!(patch.set_named("can_break", c.clone()));
        let stack = ItemStack { item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"), count: 1, patch };
        let mut wire = Vec::new();
        Slot(Some(stack.clone())).encode_untrusted(&mut wire);
        let Slot(Some(back)) = Slot::decode_untrusted(&mut wire.as_slice()).expect("creative decode") else {
            panic!("slot lost");
        };
        assert_eq!(back.patch.get_named("can_break"), Some(&c));
        // A predicate with component matchers is not written (it stays server-side, as before).
        let with_components = DataComponent::AdventureModePredicate(
            mc_nbt::snbt::parse("{blocks:\"minecraft:stone\",components:{}}").expect("snbt"),
        );
        assert!(!with_components.is_network_synced());
    }

    /// Round 2: `is_encodable` answers exactly what `encode` would do, without building the bytes.
    #[test]
    fn adventure_is_encodable_agrees_with_encode() {
        for snbt in [
            "{blocks:\"minecraft:stone\"}",
            "[{blocks:\"#minecraft:logs\"},{blocks:[\"minecraft:oak_door\"],state:{half:\"lower\",f:{min:\"a\"}},nbt:\"{x:1}\"}]",
            "{blocks:\"minecraft:not_a_block\"}",
            "{blocks:\"minecraft:stone\",components:{}}",
            "{state:{half:3}}",
            "{nbt:\"{{\"}",
            "[]",
            "\"text\"",
        ] {
            let tag = mc_nbt::snbt::parse(snbt).expect(snbt);
            let mut out = Vec::new();
            assert_eq!(crate::adventure_predicate::is_encodable(&tag), crate::adventure_predicate::encode(&tag, &mut out), "{snbt}");
        }
    }

    /// Round 2: a creative slot whose `can_break` carries component matchers is accepted without a kick, and the stack
    /// is kept minus that component (it used to fail the whole packet).
    #[test]
    fn a_creative_slot_drops_an_adventure_predicate_with_component_matchers() {
        let mut bytes = Vec::new();
        VarInt(1).encode(&mut bytes); // count
        VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
        VarInt(2).encode(&mut bytes); // added
        VarInt(0).encode(&mut bytes); // removed
        VarInt(component_id("can_break")).encode(&mut bytes);
        let matcher = [1u8, 0, 0, 0, 0, 1]; // one predicate, no exact list, one partial matcher: not parsed
        VarInt(matcher.len() as i32).encode(&mut bytes);
        bytes.extend_from_slice(&matcher);
        VarInt(component_id("damage")).encode(&mut bytes);
        VarInt(1).encode(&mut bytes);
        bytes.push(3);
        let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted, not refused") else {
            panic!("stack dropped");
        };
        assert!(stack.patch.get_named("can_break").is_none(), "the unsupported component is dropped");
        assert_eq!(stack.patch.get_named("damage"), Some(&DataComponent::Int(3)), "the rest of the stack is kept");
    }

    /// Round 3: a matcher nested in a stack inside a `container` (no length prefix of its own) drops only that
    /// inner `can_break`. The sibling stack and the shulker box's contents stay.
    #[test]
    fn a_nested_exact_matcher_drops_only_the_inner_predicate() {
        let stone = VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32);
        let mut payload = Vec::new();
        VarInt(2).encode(&mut payload); // two container slots
        true.encode(&mut payload);
        stone.encode(&mut payload);
        VarInt(1).encode(&mut payload); // count
        VarInt(1).encode(&mut payload); // added
        VarInt(0).encode(&mut payload); // removed
        VarInt(component_id("can_break")).encode(&mut payload);
        // one predicate: stone only, one exact matcher (`damage` = 3), no partial matchers
        let mut value = vec![1u8, 0, 0, 0, 1];
        VarInt(component_id("damage")).encode(&mut value);
        value.extend_from_slice(&[3, 0]);
        payload.extend_from_slice(&value);
        true.encode(&mut payload);
        stone.encode(&mut payload);
        VarInt(1).encode(&mut payload);
        VarInt(0).encode(&mut payload);
        VarInt(0).encode(&mut payload);

        let mut bytes = Vec::new();
        VarInt(1).encode(&mut bytes);
        VarInt(mc_data::item::Item::from_name("minecraft:shulker_box").expect("shulker box").0 as i32).encode(&mut bytes);
        VarInt(1).encode(&mut bytes);
        VarInt(0).encode(&mut bytes);
        VarInt(component_id("container")).encode(&mut bytes);
        VarInt(payload.len() as i32).encode(&mut bytes);
        bytes.extend_from_slice(&payload);

        let before = unsupported_component_drops();
        let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!("dropped") };
        let Some(DataComponent::ContainerContents(slots)) = stack.patch.get_named("container") else {
            panic!("the shulker box lost its contents");
        };
        assert_eq!(slots.len(), 2, "both stacks stay");
        assert!(slots.iter().all(|s| s.as_ref().is_some_and(|t| t.patch.get_named("can_break").is_none())));
        assert!(unsupported_component_drops() > before, "the drop is counted");
    }

    /// Round 3: a delimited patch repeating an unsupported component is dropped without logging, and counted.
    #[test]
    fn repeated_unsupported_components_are_counted_not_logged() {
        let mut bytes = Vec::new();
        VarInt(1).encode(&mut bytes);
        VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
        VarInt(5000).encode(&mut bytes);
        VarInt(0).encode(&mut bytes);
        let matcher = [1u8, 0, 0, 0, 0, 1];
        for _ in 0..5000 {
            VarInt(component_id("can_break")).encode(&mut bytes);
            VarInt(matcher.len() as i32).encode(&mut bytes);
            bytes.extend_from_slice(&matcher);
        }
        let before = unsupported_component_drops();
        let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!("dropped") };
        assert!(stack.patch.is_empty());
        assert!(unsupported_component_drops() >= before + 5000);
    }

    /// Round 3: sound, mob effect, potion, attribute, enchantment and entity-type ids are range-checked.
    #[test]
    fn sound_effect_potion_and_attribute_ids_are_refused_when_unknown() {
        let huge = |n: i32| {
            let mut b = Vec::new();
            VarInt(n).encode(&mut b);
            b
        };
        assert!(DataComponent::decode_typed(component_id("break_sound"), &mut huge(10_000_000).as_slice()).is_err());
        // potion_contents: a present potion id, then the rest of the record.
        let mut potion = vec![1u8];
        VarInt(10_000_000).encode(&mut potion);
        potion.extend_from_slice(&[0, 0, 0]);
        assert!(DataComponent::decode_typed(component_id("potion_contents"), &mut potion.as_slice()).is_err());
        let mut enchant = Vec::new();
        VarInt(1).encode(&mut enchant);
        VarInt(10_000_000).encode(&mut enchant);
        VarInt(1).encode(&mut enchant);
        assert!(DataComponent::decode_typed(component_id("enchantments"), &mut enchant.as_slice()).is_err());
        let mut attr = Vec::new();
        VarInt(1).encode(&mut attr);
        VarInt(10_000_000).encode(&mut attr);
        assert!(DataComponent::decode_typed(component_id("attribute_modifiers"), &mut attr.as_slice()).is_err());
        let mut effect = huge(10_000_000);
        effect.extend_from_slice(&[0; 8]);
        assert!(MobEffectInstance::decode(&mut effect.as_slice()).is_err());
        // Valid ids still decode.
        assert!(DataComponent::decode_typed(component_id("break_sound"), &mut huge(1).as_slice()).is_ok());
    }

    /// A `can_break` value nested `wraps` levels deep: each level is one predicate with one exact matcher that is
    /// itself a `can_break`, and the innermost is a plain predicate. Six bytes per level.
    fn nested_can_break(wraps: usize) -> Vec<u8> {
        let mut level = vec![1u8, 0, 0, 0, 1]; // one predicate, one exact matcher
        VarInt(component_id("can_break")).encode(&mut level);
        let mut value = level.repeat(wraps);
        value.extend_from_slice(&[1, 0, 0, 0, 0, 0]);
        // Each level ends with its (empty) partial-matcher count, after the exact matcher that nests the next one.
        value.extend(std::iter::repeat(0u8).take(wraps));
        value
    }

    /// Round 4 (P1): an exact matcher holds typed components, and one can be a `can_break` again at about six bytes
    /// per level. The decode is capped, so a few hundred KB of nesting is an error for that component and not a
    /// stack overflow, and the sender is not disconnected.
    #[test]
    fn adventure_predicate_nesting_is_capped_on_a_server_stack() {
        mc_nbt::run_on_decode_stack(|| {
            let id = component_id("can_break");
            // At the cap: read in full and its exact matchers discarded.
            let at_cap = nested_can_break(3);
            assert!(matches!(
                DataComponent::decode_typed(id, &mut at_cap.as_slice()),
                Err(DecodeError::SkippedComponent(_))
            ));
            // Past it, and far past it: dropped as unsupported, never recursing to the end.
            for wraps in [4usize, 5, 200_000] {
                let deep = nested_can_break(wraps);
                assert!(
                    matches!(DataComponent::decode_typed(id, &mut deep.as_slice()), Err(DecodeError::UnsupportedComponent(_))),
                    "{wraps} wraps"
                );
            }
            // The guard is released after a refusal.
            assert!(matches!(DataComponent::decode_typed(id, &mut at_cap.as_slice()), Err(DecodeError::SkippedComponent(_))));
            // In a creative slot the component is dropped and the stack kept.
            let deep = nested_can_break(200_000);
            let mut bytes = Vec::new();
            VarInt(1).encode(&mut bytes);
            VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
            VarInt(1).encode(&mut bytes);
            VarInt(0).encode(&mut bytes);
            VarInt(id).encode(&mut bytes);
            VarInt(deep.len() as i32).encode(&mut bytes);
            bytes.extend_from_slice(&deep);
            let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!() };
            assert!(stack.patch.get_named("can_break").is_none());
        });
    }

    /// Round 4: an exact matcher holding a persistent-only component (`lock`: the swallow-all `Opaque` fallback)
    /// drops just that predicate instead of failing the patch on the empty buffer.
    #[test]
    fn an_exact_matcher_with_an_opaque_component_is_dropped_not_fatal() {
        let mut value = vec![1u8, 0, 0, 0, 1];
        VarInt(component_id("lock")).encode(&mut value);
        value.extend_from_slice(&[0, 0]);
        assert!(matches!(
            DataComponent::decode_typed(component_id("can_break"), &mut value.as_slice()),
            Err(DecodeError::UnsupportedComponent(_))
        ));
        let mut bytes = Vec::new();
        VarInt(1).encode(&mut bytes);
        VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
        VarInt(2).encode(&mut bytes);
        VarInt(0).encode(&mut bytes);
        VarInt(component_id("can_break")).encode(&mut bytes);
        VarInt(value.len() as i32).encode(&mut bytes);
        bytes.extend_from_slice(&value);
        VarInt(component_id("damage")).encode(&mut bytes);
        VarInt(1).encode(&mut bytes);
        bytes.push(3);
        let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!() };
        assert!(stack.patch.get_named("can_break").is_none());
        assert_eq!(stack.patch.get_named("damage"), Some(&DataComponent::Int(3)));
    }

    /// Round 4 (P1): the enchantment id check follows the list the server sends (a datapack appends entries), not
    /// the static table, so a creative client holding a pack enchantment is not refused and an id past the sent list is.
    #[test]
    fn the_enchantment_id_check_follows_the_registry_the_server_sends() {
        let vanilla = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:enchantment").expect("registry").entries.len() as i32;
        let slot = |enchantment: i32| {
            let mut bytes = Vec::new();
            VarInt(1).encode(&mut bytes);
            VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
            VarInt(1).encode(&mut bytes);
            VarInt(0).encode(&mut bytes);
            VarInt(component_id("enchantments")).encode(&mut bytes);
            let mut value = Vec::new();
            VarInt(1).encode(&mut value);
            VarInt(enchantment).encode(&mut value);
            VarInt(1).encode(&mut value);
            VarInt(value.len() as i32).encode(&mut bytes);
            bytes.extend_from_slice(&value);
            Slot::decode_untrusted(&mut bytes.as_slice())
        };
        assert!(slot(vanilla - 1).is_ok());
        assert!(slot(vanilla).is_err(), "past the static table, with no pack installed");
        set_registry_len("minecraft:enchantment", vanilla as usize + 2);
        let (pack, past) = (slot(vanilla + 1), slot(vanilla + 2));
        clear_registry_len("minecraft:enchantment");
        assert!(pack.is_ok(), "a pack enchantment in the sent list is accepted: {pack:?}");
        assert!(past.is_err(), "an id past the sent list is refused");
    }

    /// Round 4 (P2): a decoded patch is a map: a repeated component id keeps the last value, so a creative stack of
    /// 65536 entries compares in registry-sized time, not 4e9 steps.
    #[test]
    fn a_duplicate_heavy_patch_collapses_to_one_entry_per_component() {
        let build = |last: u8| {
            let mut bytes = Vec::new();
            VarInt(1).encode(&mut bytes);
            VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
            VarInt(65536).encode(&mut bytes);
            VarInt(65536).encode(&mut bytes);
            for n in 0..65536u32 {
                VarInt(component_id("damage")).encode(&mut bytes);
                VarInt(1).encode(&mut bytes);
                bytes.push(if n == 65535 { last } else { (n % 100) as u8 });
            }
            for _ in 0..65536 {
                VarInt(component_id("unbreakable")).encode(&mut bytes);
            }
            let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!() };
            stack
        };
        let (a, b) = (build(7), build(8));
        assert_eq!(a.patch.added().len(), 1);
        assert_eq!(a.patch.removed().len(), 1);
        assert_eq!(a.patch.get_named("damage"), Some(&DataComponent::Int(7)), "the last value wins");
        assert!(a.patch != b.patch);
        assert!(a.patch == a.patch.clone());
        // A removed id the registry lacks is refused.
        let mut bad = Vec::new();
        VarInt(1).encode(&mut bad);
        VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bad);
        VarInt(0).encode(&mut bad);
        VarInt(1).encode(&mut bad);
        VarInt(99_999).encode(&mut bad);
        assert!(Slot::decode_untrusted(&mut bad.as_slice()).is_err());
    }

    /// Round 4: `suspicious_stew_effects` mob effect ids are range-checked like every other holder id.
    #[test]
    fn a_stew_effect_id_is_range_checked() {
        let stew = |effect: i32| {
            let mut bytes = Vec::new();
            VarInt(1).encode(&mut bytes);
            VarInt(effect).encode(&mut bytes);
            VarInt(100).encode(&mut bytes);
            DataComponent::decode_typed(component_id("suspicious_stew_effects"), &mut bytes.as_slice())
        };
        assert!(stew(1).is_ok());
        assert!(stew(10_000_000).is_err());
    }

    /// Round 5: a component both added and removed decodes as removed only, and re-encodes that way.
    #[test]
    fn a_component_added_and_removed_is_removed_only() {
        let damage = component_id("damage");
        let mut bytes = Vec::new();
        VarInt(1).encode(&mut bytes);
        VarInt(mc_data::item::Item::from_name("minecraft:stone").expect("stone").0 as i32).encode(&mut bytes);
        VarInt(2).encode(&mut bytes); // added: damage, repair_cost
        VarInt(1).encode(&mut bytes); // removed: damage
        VarInt(damage).encode(&mut bytes);
        VarInt(1).encode(&mut bytes);
        bytes.push(3);
        VarInt(component_id("repair_cost")).encode(&mut bytes);
        VarInt(1).encode(&mut bytes);
        bytes.push(2);
        VarInt(damage).encode(&mut bytes);
        let Slot(Some(stack)) = Slot::decode_untrusted(&mut bytes.as_slice()).expect("accepted") else { panic!() };
        assert_eq!(stack.patch.removed(), [damage]);
        assert!(stack.patch.get_named("damage").is_none(), "removed wins");
        assert_eq!(stack.patch.get_named("repair_cost"), Some(&DataComponent::Int(2)));
        let mut again = Vec::new();
        Slot(Some(stack.clone())).encode_untrusted(&mut again);
        let Slot(Some(back)) = Slot::decode_untrusted(&mut again.as_slice()).expect("re-decodes") else { panic!() };
        assert_eq!(back.patch, stack.patch);
        assert_eq!(back.patch.removed(), [damage]);
    }

    /// Round 2 (F1-1): a VarInt of `i32::MIN` as a holder id is refused, never subtracted from.
    #[test]
    fn an_i32_min_holder_id_is_refused_not_panicked_on() {
        let bytes = [0x01u8, 0x01, 0x01, 0x00, 0x3f, 0x05, 0x80, 0x80, 0x80, 0x80, 0x08];
        assert!(Slot::decode_untrusted(&mut &bytes[..]).is_err());
        let mut min = Vec::new();
        VarInt(i32::MIN).encode(&mut min);
        for name in ["instrument", "provides_trim_material", "painting/variant", "jukebox_playable"] {
            assert!(DataComponent::decode_typed(component_id(name), &mut min.as_slice()).is_err(), "{name}");
        }
        let mut trim = min.clone();
        VarInt(1).encode(&mut trim);
        assert!(DataComponent::decode_typed(component_id("trim"), &mut trim.as_slice()).is_err());
    }

    /// Round 2: the other registry holders are range-checked too (`byIdOrThrow`).
    #[test]
    fn every_registry_holder_component_refuses_an_unknown_id() {
        let mut huge = Vec::new();
        VarInt(10_000_000).encode(&mut huge);
        for name in [
            "villager/variant", "wolf/variant", "wolf/sound_variant", "pig/variant", "pig/sound_variant",
            "cow/variant", "cow/sound_variant", "chicken/variant", "chicken/sound_variant",
            "zombie_nautilus/variant", "frog/variant", "cat/variant", "cat/sound_variant", "damage_type",
            "provides_pottery_pattern", "jukebox_playable",
        ] {
            assert!(DataComponent::decode_typed(component_id(name), &mut huge.as_slice()).is_err(), "{name}");
        }
        // Valid ids still decode.
        let mut zero = Vec::new();
        VarInt(0).encode(&mut zero);
        assert!(DataComponent::decode_typed(component_id("cat/variant"), &mut zero.as_slice()).is_ok());
    }

    /// `SulfurCubeContent.STREAM_CODEC` = `ItemStackTemplate.STREAM_CODEC
    /// .map(...)` (`SulfurCubeContent`) — one template
    /// (`item id | count | patch`). The value must self-delimit inside
    /// multi-slot packets (`suspicious_stew_effects`-style parse), leaving
    /// any following component's bytes untouched.
    #[test]
    fn sulfur_cube_content_self_delimits() {
        // stone (item id 22), count 1, empty patch, then a sentinel byte
        // belonging to the next component in the patch.
        let mut bytes = Vec::new();
        ItemStackTemplate { item: 22, count: 1, patch: DataComponentPatch::default() }.encode(&mut bytes);
        assert_eq!(bytes, [22, 1, 0, 0], "template = VarInt item | VarInt count | patch");
        bytes.push(0xAA);
        let mut r: &[u8] = &bytes;
        let back = DataComponent::decode_typed(component_id("sulfur_cube_content"), &mut r).expect("decode");
        assert_eq!(
            back,
            DataComponent::SulfurCubeContent(Box::new(ItemStackTemplate {
                item: 22,
                count: 1,
                patch: DataComponentPatch::default()
            })),
            "value is the template"
        );
        assert_eq!(r, &[0xAA], "sulfur_cube_content must leave the next component's bytes");
    }

    /// `Fireworks.STREAM_CODEC` (Fireworks): `VarInt flight`,
    /// `list(256)` of explosions; `FireworkExplosion.STREAM_CODEC`
    /// (FireworkExplosion) is `shape idMapper | colors list |
    /// fade_colors list | bool trail | bool twinkle`.
    #[test]
    fn fireworks_vanilla_bytes() {
        let c = DataComponent::Fireworks(Fireworks {
            flight_duration: 2,
            explosions: vec![FireworkExplosion {
                shape: 4, // burst
                colors: vec![16711680],
                fade_colors: Vec::new(),
                has_trail: false,
                has_twinkle: false,
            }],
        });
        assert_eq!(
            roundtrip("fireworks", &c),
            [
                0x02, // flight duration
                0x01, // one explosion
                0x04, // burst
                0x01, 0x00, 0xff, 0x00, 0x00, // colors
                0x00, // fade colors
                0x00, // trail
                0x00, // twinkle
            ]
        );
    }

    /// `DataComponents.FIREWORK_EXPLOSION` (DataComponents) uses
    /// the bare `FireworkExplosion.STREAM_CODEC`.
    #[test]
    fn firework_explosion_vanilla_bytes() {
        let c = DataComponent::FireworkExplosion(FireworkExplosion {
            shape: 3, // creeper
            colors: vec![1, 2],
            fade_colors: vec![3],
            has_trail: true,
            has_twinkle: true,
        });
        assert_eq!(
            roundtrip("firework_explosion", &c),
            [
                0x03, // creeper
                0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, // colors
                0x01, 0x00, 0x00, 0x00, 0x03, // fade colors
                0x01, // trail
                0x01, // twinkle
            ]
        );
    }

    /// Whole-stack bytes for a `/give`-produced patch. `give @p
    /// diamond_sword[lore=["line1","line2"]] 1`
    /// arrives on the wire as a `container_set_slot` frame (captured with the
    /// decode tap from the 26.2 oracle, `s2c-play-minecraft_container_set_slot`:
    /// `14 | 00 | 02 | 00 24 | 01 c4 07 01 00 0b 02 08 00 05 6c696e6531 08 00 05 6c696e6532`)
    /// whose item payload is `01 | 9a 08 | 01 00 | 0b | <lore>`:
    ///   count 1, `minecraft:diamond_sword` = item **1050** at 26.3
    ///   (`.vanilla-26.3/generated/reports/registries.json`, `protocol_id`;
    ///   26.2 had 964), patch
    ///   (`positiveCount 1 | negativeCount 0 | typeId 11 (lore) | value`),
    ///   value = `list(2)` of the two components as network NBT strings
    ///   (`08 | u16 len | utf8`).
    #[test]
    fn lore_patch_matches_oracle_frame() {
        assert_eq!(
            mc_data::item::Item::from_name("minecraft:diamond_sword"),
            Some(Item(1073)),
            "26.4 item table: diamond_sword is protocol_id 1073"
        );
        let mut patch = DataComponentPatch::default();
        assert!(patch.set_named(
            "lore",
            DataComponent::Lore(vec![Text::literal("line1"), Text::literal("line2")])
        ));
        let stack = ItemStack { item: Item(1073), count: 1, patch };
        let mut out = Vec::new();
        stack.encode(&mut out);
        assert_eq!(
            out,
            vec![
                0x01, // count
                0xb1, 0x08, // item 1073 = VarInt 0xb1 0x08
                0x01, 0x00, // positiveCount 1, negativeCount 0
                0x0b, // typeId = minecraft:lore
                0x02, // two lore lines
                0x08, 0x00, 0x05, 0x6c, 0x69, 0x6e, 0x65, 0x31, // "line1"
                0x08, 0x00, 0x05, 0x6c, 0x69, 0x6e, 0x65, 0x32, // "line2"
            ]
        );
        let mut r: &[u8] = &out;
        assert_eq!(ItemStack::decode(&mut r).unwrap(), stack);
        assert!(r.is_empty());
    }

    /// `KineticWeapon.STREAM_CODEC` (`KineticWeapon`) inside a 26.3 `ItemStack` frame, with a
    /// second component (`damage`, id 3) right after it. The kinetic value has no length prefix on the
    /// wire, so only a following component proves the arm consumes exactly its own bytes; the `sound`
    /// holder is a registry reference (`id + 1`) and `hit_sound` an inline `SoundEvent`
    /// (`SoundEvent`: `0`, `Identifier`, optional `range`).
    ///
    /// Bytes are hand-built from the stream-codec field order, not captured from this encoder:
    /// `01` count 1, `a7 0b` item 1447 (`minecraft:wooden_spear`), `02`/`00` added/removed counts,
    /// `27` = kinetic_weapon, `0c`/`0f` cooldown 12 + delay 15, three present conditions
    /// (`01 64 41600000 00000000` = 100/14.0/0.0, `01 c801 40a33333 00000000` = 200/5.1/0.0,
    /// `01 ac02 00000000 40933333` = 300/0.0/4.6), `3ec28f5c` forward 0.38, `3f333333` multiplier 0.7,
    /// `01 fd0b` sound = reference 1533 (`minecraft:item.spear.attack` 1532 + 1), `01 00 18
    /// <identifier> 01 41800000` hit_sound = inline `minecraft:item.spear.hit` range 16.0, then
    /// `03 07` = damage 7.
    #[test]
    fn kinetic_weapon_frame_then_damage_decodes_fully_and_re_encodes_identically() {
        assert_eq!(component_id("kinetic_weapon"), 39, "26.3 data_component_type id");
        assert_eq!(component_id("damage"), 3, "26.3 data_component_type id");
        let bytes: &[u8] = &[
            0x01, // count 1
            0xc0, 0x0b, // item 1472 = minecraft:wooden_spear (26.4)
            0x02, 0x00, // positiveCount 2, negativeCount 0
            0x27, // typeId = minecraft:kinetic_weapon
            0x0c, 0x0f, // contact_cooldown_ticks 12, delay_ticks 15
            0x01, 0x64, 0x41, 0x60, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Some(100, 14.0, 0.0)
            0x01, 0xc8, 0x01, 0x40, 0xa3, 0x33, 0x33, 0x00, 0x00, 0x00, 0x00, // Some(200, 5.1, 0.0)
            0x01, 0xac, 0x02, 0x00, 0x00, 0x00, 0x00, 0x40, 0x93, 0x33, 0x33, // Some(300, 0.0, 4.6)
            0x3e, 0xc2, 0x8f, 0x5c, // forward_movement 0.38
            0x3f, 0x33, 0x33, 0x33, // damage_multiplier 0.7
            0x01, 0xfd, 0x0b, // sound: Some(reference 1533)
            0x01, 0x00, 0x18, // hit_sound: Some(inline)
            0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x69, 0x74, 0x65, 0x6d,
            0x2e, 0x73, 0x70, 0x65, 0x61, 0x72, 0x2e, 0x68, 0x69, 0x74, // "minecraft:item.spear.hit"
            0x01, 0x41, 0x80, 0x00, 0x00, // range 16.0
            0x03, 0x07, // typeId = minecraft:damage, value 7
        ];
        let mut r: &[u8] = bytes;
        let stack = ItemStack::decode(&mut r).expect("the frame decodes");
        assert!(r.is_empty(), "the kinetic arm left {} trailing bytes", r.len());
        assert_eq!(stack.item, Item::from_name("minecraft:wooden_spear").expect("26.3 item"));
        assert_eq!(stack.count, 1);
        let Some(DataComponent::KineticWeapon(k)) = stack.patch.get_named("kinetic_weapon") else {
            panic!("the patch carries kinetic_weapon");
        };
        assert_eq!(k.contact_cooldown_ticks, 12);
        assert_eq!(k.delay_ticks, 15);
        assert_eq!(
            k.dismount_conditions,
            Some(KineticWeaponCondition { max_duration_ticks: 100, min_speed: 14.0, min_relative_speed: 0.0 })
        );
        assert_eq!(
            k.knockback_conditions,
            Some(KineticWeaponCondition { max_duration_ticks: 200, min_speed: 5.1, min_relative_speed: 0.0 })
        );
        assert_eq!(
            k.damage_conditions,
            Some(KineticWeaponCondition { max_duration_ticks: 300, min_speed: 0.0, min_relative_speed: 4.6 })
        );
        assert_eq!(k.forward_movement, 0.38);
        assert_eq!(k.damage_multiplier, 0.7);
        assert_eq!(k.sound, Some(SoundEvent::Reference(1533)));
        assert_eq!(
            k.hit_sound,
            Some(SoundEvent::Direct {
                name: "minecraft:item.spear.hit".parse().expect("identifier"),
                fixed_range: Some(16.0),
            })
        );
        assert_eq!(stack.patch.get_named("damage"), Some(&DataComponent::Int(7)));
        let mut out = Vec::new();
        stack.encode(&mut out);
        assert_eq!(out, bytes, "the frame re-encodes byte-identically");
    }
}

#[cfg(test)]
mod patch_boxing_tests {
    //! The `DataComponentPatch` boxing change (Gemini audit §5.4): the layout
    //! bound and the wire fixtures proving the repr is invisible on the wire.
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The stacks the wire fixtures were captured on — same builders on the
    /// pre-boxing and boxed code, so identical bytes prove the repr change is
    /// wire-invisible. Names are in `WIRE_FIXTURES` order.
    fn fixture_slots() -> Vec<(&'static str, Slot)> {
        let item = |name: &str| Item::from_name(name).unwrap_or_else(|| panic!("{name} is a 26.3 item"));
        let stack = |name, count| ItemStack { item: item(name), count, patch: DataComponentPatch::default() };
        let sharpness = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness")
            .expect("sharpness is registered") as i32;

        // Empty patch — the >95 % case the boxing exists for.
        let plain = stack("minecraft:cobblestone", 64);

        // Two added components (enchantments + custom_name).
        let mut enchanted = stack("minecraft:diamond_sword", 1);
        assert!(enchanted.patch.set_named("enchantments", DataComponent::Enchantments(vec![(sharpness, 5)])));
        enchanted.patch.custom_name(Text::literal("Slicer"));

        // Written book: Filterable title/pages, generation, resolved flag.
        let mut book = stack("minecraft:written_book", 1);
        assert!(book.patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("T".to_string()),
                author: "A".to_string(),
                generation: 2,
                pages: vec![Filterable::raw(Text::literal("hi"))],
                resolved: false,
            })
        ));

        // Container contents: a template list with an empty slot inside.
        let mut shulker = stack("minecraft:white_shulker_box", 1);
        let mut inner_patch = DataComponentPatch::default();
        assert!(inner_patch.set_named("damage", DataComponent::Int(7)));
        assert!(shulker.patch.set_named(
            "container",
            DataComponent::ContainerContents(vec![
                Some(ItemStackTemplate { item: 35, count: 3, patch: inner_patch }),
                None,
                Some(ItemStackTemplate { item: 1050, count: 1, patch: DataComponentPatch::default() }),
            ])
        ));

        // Removal-only patch (`/give … !minecraft:enchantments`).
        let mut removed_only = stack("minecraft:diamond_pickaxe", 1);
        assert!(removed_only.patch.remove_named("enchantments"));

        // Added + removed entries together.
        let mut mixed = stack("minecraft:diamond_axe", 1);
        assert!(mixed.patch.set_named("lore", DataComponent::Lore(vec![Text::literal("l1")])));
        assert!(mixed.patch.remove_named("enchantments"));

        vec![
            ("empty_slot", Slot(None)),
            ("plain", Slot(Some(plain))),
            ("enchanted", Slot(Some(enchanted))),
            ("written_book", Slot(Some(book))),
            ("container", Slot(Some(shulker))),
            ("removed_only", Slot(Some(removed_only))),
            ("mixed", Slot(Some(mixed))),
        ]
    }

    /// `ItemStack`'s optional-slot form for each `fixture_slots` entry, captured
    /// from the pre-boxing implementation (`origin/wt/decodelimits` `b8e9aaad1`,
    /// `dump_tests::fixture_dump` run there). Order matches `fixture_slots`.
    const WIRE_FIXTURES: &[&str] = &[
        "00",
        "404a0000",
        "01b10802000d01210506080006536c69636572",
        "01f50a01003a0154000141020108000268690000",
        "01a70501004e030123030100030700019a08010000",
        "01b30800010d",
        "01b40801010b010800026c310d",
    ];

    /// `Slot::encode_untrusted` (delimited components) for the same stacks,
    /// captured from the same base run.
    const WIRE_FIXTURES_UNTRUSTED: &[&str] = &[
        "00",
        "404a0000",
        "01b10802000d030121050609080006536c69636572",
        "01f50a01003a0e0154000141020108000268690000",
        "01a70501004e0f030123030100030700019a08010000",
        "01b30800010d",
        "01b40801010b06010800026c310d",
    ];

    /// One pointer for the empty patch: `u16 + i32 + Option<Box>` = 16 B.
    /// `Slot` gets `ItemStack`'s `Option<Box>` niche for free, so the optional
    /// stack stays 16 B too (24 B bound is the audit's; the ported layout is
    /// `ItemStack`'s item+count+patch triple).
    #[test]
    fn item_stack_size_is_one_pointer_per_empty_patch() {
        use std::mem::size_of;
        assert_eq!(size_of::<DataComponentPatch>(), 8, "the boxed patch is one pointer");
        assert!(size_of::<ItemStack>() <= 24, "ItemStack is {} B, bound is 24", size_of::<ItemStack>());
        assert!(size_of::<Slot>() <= 24, "Slot is {} B, bound is 24", size_of::<Slot>());
        assert!(
            size_of::<ItemStackTemplate>() <= 24,
            "ItemStackTemplate is {} B, bound is 24",
            size_of::<ItemStackTemplate>()
        );
    }

    /// `None` and an emptied box are the same patch: equal, same Debug shape,
    /// same two VarInt zero bytes on the wire.
    #[test]
    fn patch_eq_debug_and_wire_are_representation_blind() {
        let empty = DataComponentPatch::default();
        assert_eq!(empty, DataComponentPatch::EMPTY);
        assert_eq!(empty, DataComponentPatch::from_parts(vec![], vec![]));

        let mut filled_then_emptied = DataComponentPatch::default();
        assert!(filled_then_emptied.set_named("lore", DataComponent::Lore(vec![Text::literal("x")])));
        assert_ne!(filled_then_emptied, empty);
        filled_then_emptied.added_mut().clear();
        assert_eq!(filled_then_emptied, empty, "an emptied box equals the empty patch");
        assert!(filled_then_emptied.is_empty());

        let dbg = format!("{empty:?}");
        assert!(dbg.starts_with("DataComponentPatch {"), "keeps the flat struct's Debug name: {dbg}");
        assert!(dbg.contains("added: []"), "keeps the flat struct's fields: {dbg}");
        assert!(dbg.contains("removed: []"), "keeps the flat struct's fields: {dbg}");

        let mut out = Vec::new();
        empty.encode(&mut out);
        assert_eq!(out, [0x00, 0x00], "empty patch = positiveCount 0, negativeCount 0");
        let mut out = Vec::new();
        filled_then_emptied.encode(&mut out);
        assert_eq!(out, [0x00, 0x00]);
    }

    /// Byte-for-byte fixtures from the pre-boxing code: trusted `Slot` encode,
    /// the untrusted delimited form, and a decode round-trip per fixture.
    #[test]
    fn patch_boxing_keeps_wire_bytes_identical() {
        let cases = fixture_slots();
        assert_eq!(cases.len(), WIRE_FIXTURES.len());
        assert_eq!(cases.len(), WIRE_FIXTURES_UNTRUSTED.len());
        for (((name, slot), expected), expected_untrusted) in
            cases.iter().zip(WIRE_FIXTURES).zip(WIRE_FIXTURES_UNTRUSTED)
        {
            let mut out = Vec::new();
            slot.encode(&mut out);
            assert_eq!(hex(&out), *expected, "{name}: trusted encode changed");
            let mut out = Vec::new();
            slot.encode_untrusted(&mut out);
            assert_eq!(hex(&out), *expected_untrusted, "{name}: untrusted encode changed");
            let mut r = out.as_slice();
            let back = Slot::decode_untrusted(&mut r).expect("{name}: untrusted decode");
            assert_eq!(&back, slot, "{name}: untrusted decode lost equality");
            assert!(r.is_empty(), "{name}: trailing bytes");
        }
    }
}

#[cfg(test)]
mod nesting_tests {
    use super::*;

    /// `levels` templates, each carrying the next one as its `use_remainder`.
    fn nested_template(levels: usize) -> ItemStackTemplate {
        let id = mc_data::registry::protocol_id("minecraft:data_component_type", "minecraft:use_remainder")
            .expect("use_remainder id");
        let mut t = ItemStackTemplate { item: 1, count: 1, patch: DataComponentPatch::default() };
        for _ in 1..levels {
            t = ItemStackTemplate {
                item: 1,
                count: 1,
                patch: DataComponentPatch::from_parts(
                    vec![(id, DataComponent::UseRemainder(Box::new(t)))],
                    vec![],
                ),
            };
        }
        t
    }

    /// `MobEffectInstance.Details.STREAM_CODEC`: five scalar fields followed by
    /// an optional recursive `hiddenEffect` (`MobEffectInstance`).
    fn hidden_effect_details(levels: usize) -> Vec<u8> {
        let mut wire = vec![0; 6]; // amplifier, duration, three flags, no hidden effect
        for _ in 1..levels {
            let mut outer = vec![0; 6];
            outer[5] = 1; // hiddenEffect = present
            outer.extend_from_slice(&wire);
            wire = outer;
        }
        wire
    }

    #[test]
    fn netcrash_mob_effect_details_nesting_is_capped_on_a_server_stack() {
        mc_nbt::run_on_decode_stack(|| {
            // The wire codec is recursive without a depth operation
            // (`StreamCodec`), so the port imposes the same
            // defensive NestGuard contract as ItemStackTemplate.
            let max = 64;
            let ok = hidden_effect_details(max);
            assert!(MobEffectInstance::decode_details(&mut ok.as_slice()).is_ok());
            let deep = hidden_effect_details(max + 1);
            let err = MobEffectInstance::decode_details(&mut deep.as_slice()).expect_err("65 layers must fail");
            assert!(err.to_string().contains("64 levels"), "unexpected depth error: {err}");
            // A rejected packet must not leave the thread-local guard open.
            assert!(MobEffectInstance::decode_details(&mut ok.as_slice()).is_ok());
        });
    }

    #[test]
    fn item_template_nesting_is_capped_on_a_server_stack() {
        mc_nbt::run_on_decode_stack(|| {
            let max = MAX_TEMPLATE_NEST as usize;
            let mut ok = Vec::new();
            nested_template(max).encode(&mut ok);
            assert!(ItemStackTemplate::decode(&mut ok.as_slice()).is_ok());
            let mut deep = Vec::new();
            nested_template(max + 1).encode(&mut deep);
            assert!(ItemStackTemplate::decode(&mut deep.as_slice()).is_err());
        });
    }

    /// Wire bytes of `templates` nested `ItemStackTemplate`s. The innermost
    /// carries `custom_name` as a Text chain of `text_levels` compounds ending
    /// in a JSON string holding `snbt_levels` nested compounds: the worst
    /// composed chain (template > Text > SNBT) the decode stack must hold.
    fn composed_worst_case_wire(templates: usize, text_levels: usize, snbt_levels: usize) -> Vec<u8> {
        let use_remainder = mc_data::registry::protocol_id("minecraft:data_component_type", "minecraft:use_remainder")
            .expect("use_remainder id");
        let custom_name = mc_data::registry::protocol_id("minecraft:data_component_type", "minecraft:custom_name")
            .expect("custom_name id");
        let json = format!("{}1{}", "{a:".repeat(snbt_levels), "}".repeat(snbt_levels));
        let mut tag = Tag::String(json);
        for _ in 0..text_levels {
            let mut c = Compound::new();
            c.insert(String::from("text"), Tag::String("x".into()));
            c.insert(String::from("extra"), Tag::List(List::from_vec(vec![tag])));
            tag = Tag::Compound(c);
        }
        let mut text = Vec::new();
        mc_nbt::write_network(&tag, &mut text).expect("write text");
        // Innermost: item 1, count 1, one component, no removals.
        let mut wire = Vec::new();
        VarInt(1).encode(&mut wire);
        VarInt(1).encode(&mut wire);
        VarInt(1).encode(&mut wire);
        VarInt(0).encode(&mut wire);
        VarInt(custom_name).encode(&mut wire);
        wire.extend_from_slice(&text);
        for _ in 1..templates {
            let mut outer = Vec::new();
            VarInt(1).encode(&mut outer);
            VarInt(1).encode(&mut outer);
            VarInt(1).encode(&mut outer);
            VarInt(0).encode(&mut outer);
            VarInt(use_remainder).encode(&mut outer);
            outer.extend_from_slice(&wire);
            wire = outer;
        }
        wire
    }

    #[test]
    fn composed_worst_case_fits_the_decode_stack() {
        mc_nbt::run_on_decode_stack(|| {
            // 32 templates; Text 255 compounds + the leaf string = 256 `from_nbt`
            // frames; the JSON string holds 511 nested compounds + the leaf = 512 SNBT frames.
            let wire = composed_worst_case_wire(MAX_TEMPLATE_NEST as usize, crate::text::MAX_TEXT_NEST as usize - 1, 511);
            assert!(ItemStackTemplate::decode(&mut wire.as_slice()).is_ok());
        });
    }

    /// `ByteBufCodecs.list()` takes an unbounded count, so the reservation must
    /// follow the bytes present: `VarInt(i32::MAX)` with no elements fails cheaply.
    #[test]
    fn huge_list_count_fails_on_the_bytes_not_the_allocation() {
        let id = mc_data::registry::protocol_id("minecraft:data_component_type", "minecraft:suspicious_stew_effects")
            .expect("stew id");
        let count = [0xff, 0xff, 0xff, 0xff, 0x07];
        assert!(DataComponent::decode_typed(id, &mut &count[..]).is_err());
        assert!(read_list(&mut &count[..], i32::MAX, |r| VarInt::decode(r)).is_err());
    }
}

#[cfg(test)]
mod dye_blend_tests {
    use super::*;

    /// `DyedItemColor.applyDyes` over diffuse RGBs (`DyedItemColor`).
    #[test]
    fn apply_dyes_matches_vanilla_for_one_and_two_dyes() {
        assert_eq!(apply_dyes(None, &[]), None, "nothing to blend leaves the stack alone");
        // One dye on undyed leather is the dye's own diffuse colour (red, 11546150).
        assert_eq!(apply_dyes(None, &[11546150]), Some(11546150));
        // Red and blue (3949738) average to RGB (118, 57, 104), rescaled to the
        // mean intensity 173: RGB (173, 83, 152).
        assert_eq!(apply_dyes(None, &[11546150, 3949738]), Some(11359128));
        // The same pair as a current colour plus one dye.
        assert_eq!(apply_dyes(Some(11546150), &[3949738]), Some(11359128));
    }
}

#[cfg(test)]
mod component_const_tests {
    use super::*;

    /// The lookup `component_id` replaced: the exact name, then `minecraft:` + a bare name, built on the heap.
    fn oracle_component_id(name: &str) -> Option<i32> {
        mc_data::registry::protocol_id("minecraft:data_component_type", name).or_else(|| {
            if name.contains(':') {
                None
            } else {
                mc_data::registry::protocol_id("minecraft:data_component_type", &format!("minecraft:{name}"))
            }
        })
    }

    /// Every registry entry resolves under both spellings, to the registry's own id and the generated constant,
    /// and every kind of miss still misses.
    #[test]
    fn component_id_matches_the_old_two_step_lookup() {
        let table = mc_data::registry::registry_table("minecraft:data_component_type").unwrap();
        assert_eq!(table.entries_by_id.len(), mc_data::components::COUNT);
        for (id, full) in table.entries_by_id.iter().enumerate() {
            let bare = full.strip_prefix("minecraft:").unwrap();
            assert_eq!(component_id(full), Some(id as i32), "{full}");
            assert_eq!(component_id(bare), Some(id as i32), "{bare}");
            assert_eq!(component_id(full), oracle_component_id(full));
            assert_eq!(component_id(bare), oracle_component_id(bare));
        }
        for miss in ["", "minecraft:", "minecraft:nope", "nope", "foo:damage", "Minecraft:damage", "minecraft:minecraft:damage", "damage "] {
            assert_eq!(component_id(miss), oracle_component_id(miss), "{miss:?}");
            assert_eq!(component_id(miss), None, "{miss:?}");
        }
        assert_eq!(comp::DAMAGE, component_id("damage").unwrap());
        assert_eq!(comp::MAX_STACK_SIZE, component_id("max_stack_size").unwrap());
        assert_eq!(comp::CAT_VARIANT, component_id("cat/variant").unwrap());
    }

    fn sample() -> DataComponentPatch {
        let mut p = DataComponentPatch::default();
        p.set_named("custom_name", DataComponent::Component(Box::new(Text::literal("n"))));
        p.set_named("damage", DataComponent::Int(5));
        p.remove_named("unbreakable");
        p.push_opaque("minecraft:max_damage".to_string(), Tag::Int(9));
        p.push_opaque("!minecraft:repair_cost".to_string(), Tag::Byte(0));
        p.push_opaque("minecraft:rarity".to_string(), Tag::String("epic".into()));
        p
    }

    /// `set(id, v)` is `set_named(name, v)`: same patch (added, removed and opaque) for a patch that starts
    /// empty, with the component present, removed, or shadowed by an opaque entry.
    #[test]
    fn set_by_id_equals_set_named() {
        for (name, id) in [("damage", comp::DAMAGE), ("max_damage", comp::MAX_DAMAGE), ("repair_cost", comp::REPAIR_COST), ("unbreakable", comp::UNBREAKABLE), ("rarity", comp::RARITY)] {
            for start in [DataComponentPatch::default(), sample()] {
                let mut by_name = start.clone();
                let mut by_id = start.clone();
                assert!(by_name.set_named(name, DataComponent::Int(77)));
                by_id.set(id, DataComponent::Int(77));
                assert_eq!(by_name, by_id, "{name}");
                assert_eq!(by_name.added(), by_id.added(), "{name} added order");
                assert_eq!(by_name.removed(), by_id.removed(), "{name} removed order");
                assert_eq!(by_name.opaque(), by_id.opaque(), "{name} opaque");
                assert_eq!(by_id.get(id), Some(&DataComponent::Int(77)));
                assert_eq!(by_id.get_named(name), Some(&DataComponent::Int(77)));
            }
        }
    }

    /// `remove(id)` is `remove_named(name)`.
    #[test]
    fn remove_by_id_equals_remove_named() {
        for (name, id) in [("damage", comp::DAMAGE), ("max_damage", comp::MAX_DAMAGE), ("repair_cost", comp::REPAIR_COST), ("unbreakable", comp::UNBREAKABLE), ("rarity", comp::RARITY), ("lore", comp::LORE)] {
            for start in [DataComponentPatch::default(), sample()] {
                let mut by_name = start.clone();
                let mut by_id = start.clone();
                assert!(by_name.remove_named(name));
                by_id.remove(id);
                assert_eq!(by_name, by_id, "{name}");
                assert_eq!(by_name.added(), by_id.added(), "{name} added order");
                assert_eq!(by_name.removed(), by_id.removed(), "{name} removed order");
                assert_eq!(by_name.opaque(), by_id.opaque(), "{name} opaque");
                assert!(by_id.removed().contains(&id));
                assert!(by_id.get(id).is_none());
            }
        }
    }

    /// An unknown name still reports failure, and an empty patch answers every named read with `None`.
    #[test]
    fn named_access_with_unknown_names_and_empty_patches() {
        let mut p = DataComponentPatch::default();
        assert!(p.get_named("damage").is_none());
        assert!(p.get_named("not_a_component").is_none());
        assert!(!p.set_named("not_a_component", DataComponent::Int(1)));
        assert!(!p.remove_named("not_a_component"));
        assert!(!p.clear_named("not_a_component"));
        assert!(p.is_empty());
        p.set(comp::DAMAGE, DataComponent::Int(1));
        assert!(p.get_named("not_a_component").is_none());
        assert_eq!(p.get_named("minecraft:damage"), Some(&DataComponent::Int(1)));
    }

    /// `clear(id)` / `clear_named(name)` drops added, removed, and opaque entries without adding a
    /// removal tombstone, reverting the component to the item's prototype default.
    #[test]
    fn clear_drops_override_without_recording_removal() {
        for (name, id) in [
            ("damage", comp::DAMAGE),
            ("repair_cost", comp::REPAIR_COST),
            ("unbreakable", comp::UNBREAKABLE),
            ("enchantments", comp::ENCHANTMENTS),
        ] {
            for start in [DataComponentPatch::default(), sample()] {
                let mut by_name = start.clone();
                let mut by_id = start.clone();
                assert!(by_name.clear_named(name));
                by_id.clear(id);
                assert_eq!(by_name, by_id, "{name}");
                assert!(by_id.get(id).is_none(), "{name} cleared from added");
                assert!(!by_id.removed().contains(&id), "{name} not added to removed");
            }
        }
        let mut p = DataComponentPatch::default();
        p.set(comp::ENCHANTMENTS, DataComponent::Enchantments(vec![(33, 1)]));
        p.clear(comp::ENCHANTMENTS);
        assert!(p.is_empty(), "clearing the sole entry leaves an empty patch");
        assert!(p.removed().is_empty());
    }

    #[test]
    fn holder_set_rejects_negative_and_i32_min_without_underflow() {
        for raw in [i32::MIN, -1, 65538, i32::MAX] {
            let mut buf = Vec::new();
            VarInt(raw).encode(&mut buf);
            assert!(
                HolderSet::decode(&mut buf.as_slice()).is_err(),
                "HolderSet::decode must reject raw={raw}"
            );
        }
        // Valid NamedTag (raw=0) and Direct (raw=1 -> 0 entries, raw=3 -> 2 entries) still decode.
        let mut named = Vec::new();
        HolderSet::NamedTag(Identifier::new("minecraft", "logs")).encode(&mut named);
        assert_eq!(
            HolderSet::decode(&mut named.as_slice()).unwrap(),
            HolderSet::NamedTag(Identifier::new("minecraft", "logs"))
        );
        let mut direct = Vec::new();
        HolderSet::Direct(vec![1, 2]).encode(&mut direct);
        assert_eq!(
            HolderSet::decode(&mut direct.as_slice()).unwrap(),
            HolderSet::Direct(vec![1, 2])
        );
    }

    #[test]
    fn merchant_offer_optional_cost_b_and_class_b_codec_symmetries() {
        // #3: MerchantOffer with cost_b = Some(item_id > 127, e.g. minecraft:book) must encode
        // the leading `1u8` presence boolean so cost_b never corrupts into Deepslate (ID 8).
        let offer_with_b = MerchantOffer::new(
            ItemCost::new(Item(750), 12),
            Some(ItemCost::new(Item(900), 1)),
            ItemStack { item: Item(1100), count: 1, patch: DataComponentPatch::default() },
            12,
            5,
            0.05,
        );
        let mut buf = Vec::new();
        offer_with_b.encode(&mut buf);
        let mut r = buf.as_slice();
        let decoded = MerchantOffer::decode(&mut r).expect("MerchantOffer with cost_b=Some must decode");
        assert!(r.is_empty(), "zero trailing bytes after MerchantOffer decode");
        assert_eq!(decoded, offer_with_b);

        let offer_none_b = MerchantOffer::new(
            ItemCost::new(Item(750), 1),
            None,
            ItemStack { item: Item(800), count: 4, patch: DataComponentPatch::default() },
            16,
            1,
            0.05,
        );
        buf.clear();
        offer_none_b.encode(&mut buf);
        let mut r = buf.as_slice();
        let decoded_none = MerchantOffer::decode(&mut r).expect("MerchantOffer with cost_b=None must decode");
        assert!(r.is_empty());
        assert_eq!(decoded_none, offer_none_b);

        // Class B.1: CommandNode with `minecraft:literal` suggestion (`sid == 4`) encodes its empty list
        // symmetrically with `decode`.
        use crate::packets::play_clientbound_ui::{
            CommandArgument, CommandNode, CommandNodeStub, Commands, CustomPayload,
        };
        let cmds = Commands {
            entries: vec![
                CommandNode {
                    children: vec![1],
                    redirect: None,
                    executable: false,
                    restricted: false,
                    stub: CommandNodeStub::Root,
                },
                CommandNode {
                    children: vec![],
                    redirect: None,
                    executable: true,
                    restricted: false,
                    stub: CommandNodeStub::Argument {
                        name: "arg".to_owned(),
                        properties: CommandArgument::Bool,
                        suggestion: Some(Identifier::vanilla("literal")),
                    },
                },
            ],
            root_index: 0,
        };
        buf.clear();
        cmds.encode(&mut buf);
        let mut r = buf.as_slice();
        let dec_cmds = Commands::decode(&mut r).expect("Commands with minecraft:literal suggestion must decode");
        assert!(r.is_empty(), "Commands decode left {} trailing bytes", r.len());
        assert_eq!(dec_cmds, cmds);

        // Class B.2: PlayerInfoUpdate with AddPlayer and profile: None still writes valid empty name+props.
        use crate::packets::play_clientbound_world::{PlayerInfoAction, PlayerInfoEntry, PlayerInfoUpdate};
        let piu = PlayerInfoUpdate {
            actions: vec![PlayerInfoAction::AddPlayer, PlayerInfoAction::UpdateListed],
            entries: vec![PlayerInfoEntry {
                profile_id: uuid::Uuid::nil(),
                profile: None,
                chat_session: None,
                game_mode: None,
                listed: Some(true),
                latency: None,
                display_name: None,
                list_order: None,
                show_hat: None,
            }],
        };
        buf.clear();
        piu.encode(&mut buf);
        // Expected: 1B bitset + 1B count(1) + 16B uuid + 1B empty str len(0) + 1B props(0) + 1B listed(1) = 21 bytes
        assert_eq!(buf.len(), 21);

        // Class B.3: CustomPayload::decode and CustomQueryAnswer::decode advance `*r` to empty.
        let cp = CustomPayload::brand("beichenmc");
        buf.clear();
        cp.encode(&mut buf);
        let mut r = buf.as_slice();
        let dec_cp = CustomPayload::decode(&mut r).unwrap();
        assert!(r.is_empty(), "CustomPayload::decode must advance slice");
        assert_eq!(dec_cp, cp);

        let mut cqa_raw = Vec::new();
        VarInt(7).encode(&mut cqa_raw);
        true.encode(&mut cqa_raw);
        cqa_raw.extend_from_slice(&[1, 2, 3, 4]);
        let mut r = cqa_raw.as_slice();
        let dec_cqa = crate::packets::login::CustomQueryAnswer::decode(&mut r).unwrap();
        assert!(r.is_empty(), "CustomQueryAnswer::decode must advance slice");
        assert_eq!(dec_cqa.transaction_id, 7);
        assert_eq!(dec_cqa.payload.as_deref(), Some(&[1, 2, 3, 4][..]));

        // Latency patch codec: zlib_compress_level + FrameDecoder fast inflate (<=64KiB and >64KiB).
        let mut dec = crate::codec::FrameDecoder::new();
        dec.set_threshold(64);
        for sz in [128usize, 8192, 90_000] {
            let payload: Vec<u8> = (0..sz).map(|i| ((i * 17) & 0xFF) as u8).collect();
            let mut framed = Vec::new();
            dec.encode(&payload, &mut framed).unwrap();
            let mut bm = bytes::BytesMut::from(framed.as_slice());
            let out = dec.decode_one(&mut bm).unwrap().unwrap();
            assert_eq!(out.as_ref(), payload.as_slice());
        }
    }
}
