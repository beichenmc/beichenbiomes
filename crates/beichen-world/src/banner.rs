//! Banner block entity: port of `BannerBlockEntity` (26.3).
//!
//! A banner has no ticking state, so its block entity is the stored compound itself, the way a chest keeps
//! `Items`: `patterns` (the `BannerPatternLayers` codec, `BannerBlockEntity`), `CustomName`, and the
//! leftover stack components under `components` (`BlockEntity.saveWithoutMetadata`, `BlockEntity`).
//! The base colour is the block's own (`AbstractBannerBlock.getColor`, `BannerBlockEntity`), not a
//! component, so it is not stored. The break loot table (`white_banner.json`) and pick-block read the components
//! back through [`collected_components`].

use mc_data::registry::entry_name;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{component_id, DataComponent, DataComponentPatch, ItemStack};
use mc_protocol::Text;

use crate::item_components::{component_from_nbt, component_to_nbt, patch_from_nbt, patch_to_nbt};

/// `BannerBlockEntity.TAG_PATTERNS` (`BannerBlockEntity`).
pub const TAG_PATTERNS: &str = "patterns";
/// The `CustomName` key `saveAdditional` writes (`BannerBlockEntity`).
pub const TAG_CUSTOM_NAME: &str = "CustomName";
/// The stored leftover components (`BlockEntity.saveWithoutMetadata`, `BlockEntity`).
const TAG_COMPONENTS: &str = "components";

/// The standing and the wall banners (`AbstractBannerBlock` subclasses, `BannerBlock`, `WallBannerBlock`).
pub fn is_banner(name: &str) -> bool {
    name.ends_with("_banner") || name.ends_with("_wall_banner")
}

/// The components a banner block entity takes from its stack and gives back: `banner_patterns` and
/// `custom_name` (`BannerBlockEntity.applyImplicitComponents` / `collectImplicitComponents`). Vanilla's
/// `BlockEntity.applyComponents` also leaves out `block_entity_data` and `block_state` (`BlockEntity`).
const IMPLICIT: [&str; 4] = ["banner_patterns", "custom_name", "block_entity_data", "block_state"];

fn is_implicit(id: i32) -> bool {
    IMPLICIT.iter().any(|name| component_id(name) == Some(id))
}

fn set_or_remove(be: &mut Compound, key: &str, value: Option<Tag>) {
    match value {
        Some(tag) => {
            be.insert(key, tag);
        }
        None => {
            be.remove(key);
        }
    }
}

/// `BlockEntity.applyComponentsFromItemStack` for a banner (`BlockItem.updateBlockEntityComponents`,
/// `BlockItem`). The implicit components replace the patterns and the name
/// (`BannerBlockEntity.applyImplicitComponents`); empty patterns are not stored (`saveAdditional` writes
/// nothing for `BannerPatternLayers.EMPTY`). Every other component of the stack becomes the stored `components`
/// (`BlockEntity.applyComponents`, `BlockEntity`: `patch.forget(implicit).split().added()`, so the
/// removals drop out). A banner item's prototype has no patterns or name, so reading the patch alone gives the
/// same values as vanilla's `getOrDefault`.
pub fn apply_stack(be: &mut Compound, stack: &ItemStack) {
    let patterns = match stack.patch.get(mc_data::components::BANNER_PATTERNS) {
        Some(layers @ DataComponent::BannerPatterns(list)) if !list.is_empty() => component_to_nbt("banner_patterns", layers),
        _ => None,
    };
    set_or_remove(be, TAG_PATTERNS, patterns);
    let name = match stack.patch.get(mc_data::components::CUSTOM_NAME) {
        Some(DataComponent::Component(text)) => Some(text.to_nbt()),
        _ => None,
    };
    set_or_remove(be, TAG_CUSTOM_NAME, name);
    let leftover: Vec<(i32, DataComponent)> =
        stack.patch.added().iter().filter(|(id, _)| !is_implicit(*id)).cloned().collect();
    let mut kept = DataComponentPatch::from_parts(leftover, Vec::new());
    for (key, tag) in stack.patch.opaque() {
        kept.push_opaque(key.clone(), tag.clone());
    }
    if kept.is_empty() {
        be.remove(TAG_COMPONENTS);
    } else {
        be.insert(TAG_COMPONENTS, Tag::Compound(patch_to_nbt(&kept)));
    }
}

/// `BlockEntity.collectComponents` for a banner (`BlockEntity`): the stored `components`, then the
/// implicit `banner_patterns` and `custom_name` (`BannerBlockEntity.collectImplicitComponents`). Only
/// non-empty patterns are reported: an empty `banner_patterns` is the item prototype's default, so a copy would
/// add nothing to the item.
pub fn collected_components(be: &Compound) -> Vec<(i32, DataComponent)> {
    let mut out: Vec<(i32, DataComponent)> = match be.get(TAG_COMPONENTS) {
        Some(Tag::Compound(comps)) => patch_from_nbt(comps).added().iter().filter(|(id, _)| !is_implicit(*id)).cloned().collect(),
        _ => Vec::new(),
    };
    if let Some(layers) = be.get(TAG_PATTERNS).and_then(|tag| component_from_nbt("banner_patterns", tag)) {
        if let Some(id) = component_id("banner_patterns") {
            out.push((id, layers));
        }
    }
    if let Some(name) = be.get(TAG_CUSTOM_NAME).and_then(|tag| Text::from_nbt(tag).ok()) {
        if let Some(id) = component_id("custom_name") {
            out.push((id, DataComponent::Component(Box::new(name))));
        }
    }
    out
}

/// [`collected_components`] under the `minecraft:` names a loot table's `copy_components` matches
/// (`block_entity_components`, `update.rs`).
pub fn named_components(be: &Compound) -> Vec<(String, DataComponent)> {
    collected_components(be)
        .into_iter()
        .filter_map(|(id, comp)| Some((entry_name("minecraft:data_component_type", id)?.to_string(), comp)))
        .collect()
}

/// The patch of the stack a pick of this banner gives: `banner.getItem()` (`AbstractBannerBlock.getCloneItemStack`,
/// `AbstractBannerBlock`).
pub fn picked_patch(be: &Compound) -> DataComponentPatch {
    let mut patch = DataComponentPatch::from_parts(collected_components(be), Vec::new());
    if let Some(Tag::Compound(comps)) = be.get(TAG_COMPONENTS) {
        for (key, tag) in patch_from_nbt(comps).opaque() {
            patch.push_opaque(key.clone(), tag.clone());
        }
    }
    patch
}
