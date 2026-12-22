//! Entity synched-metadata layout: per class the `SynchedEntityData.defineId`
//! accessor ids (vanilla `ClassTreeIdRegistry` allocation) and the
//! `EntityDataSerializers` wire ids, plus runtime-loaded class chains/layouts
//! from `entity_data.json`.
//!
//! `entity_data::<JavaClassName>::<FIELD>` is a metadata index (e.g.
//! `entity_data::LivingEntity::DATA_HEALTH_ID` == 9);
//! `entity_data::serializer::<NAME>` is the serializer's wire id.

#![allow(missing_docs)]

pub use crate::entity_data_ids::*;

/// `(index, serializer)` pairs of an entity type's class chain, sorted by index.
#[inline]
pub fn layout(type_name: &str) -> Option<&'static [(u8, u8)]> {
    crate::blob::store().entity_data.layouts.get(type_name).copied()
}

/// The entity type's class chain, root to leaf (`defineSynchedData` order).
#[inline]
pub fn classes(type_name: &str) -> Option<&'static [&'static str]> {
    crate::blob::store().entity_data.classes.get(type_name).copied()
}

/// Whether the type's class chain reaches `net.minecraft.world.entity.Mob`.
#[inline]
pub fn is_mob(type_name: &str) -> bool {
    crate::blob::store().entity_data.mobs.contains(type_name)
}
