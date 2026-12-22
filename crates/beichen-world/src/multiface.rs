//! `MultifaceBlock` face helpers (`MultifaceBlock`), shared by
//! the resin-clump spread (`creaking_heart.rs`) and the sculk veins.
//!
//! The face *bitmask* layout is [`crate::sculk_spreader::available_faces`]'s
//! — bits indexed by [`crate::blocks::dir`] value.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::blocks::dir;

/// The `MultifaceBlock` subclasses with the full six-face table
/// (`MultifaceBlock.createBlockStateDefinition`, `MultifaceBlock`):
/// glow lichen (`GlowLichenBlock.isFaceSupported` is all faces), the sculk vein
/// and the resin clump.
pub fn is_multiface(name: &str) -> bool {
    matches!(
        name,
        "minecraft:glow_lichen" | "minecraft:sculk_vein" | "minecraft:resin_clump"
    )
}

/// `MultifaceBlock.hasFace` (`MultifaceBlock`).
pub fn has_face(state: BlockState, face: u8) -> bool {
    crate::sculk_spreader::available_faces(state) & (1 << face) != 0
}

/// `MultifaceBlock.getFaceProperty(face)` + `.setValue(property, true)`.
/// A state without that face property is returned unchanged (the caller
/// checked `has_face`/`is_air` first).
pub fn add_face(state: BlockState, face: u8) -> BlockState {
    let prop = dir::name(face).to_string();
    crate::blocks::set(state, &prop, "true")
}

/// `MultifaceBlock.canAttachTo`: support and collision shapes can differ.
/// Leaves and chorus flowers retain full collision even without a sturdy face.
pub fn can_attach_to<A: crate::access::ShapeContext>(access: &A, neighbour: BlockPos, towards: u8) -> bool {
    let state = crate::blocks::at(access, neighbour);
    let face = dir::opposite(towards);
    if crate::blocks::piston::is_moving(state) {
        return crate::blocks::sturdy(access, neighbour, face)
            || crate::blocks::shape_full_block(&crate::blocks::support_shape(access, neighbour, state));
    }
    state.is_face_sturdy(face) || state.physics().is_collision_shape_full_block
}

/// `MultifaceBlock.hasAnyFace` (`MultifaceBlock`).
pub fn has_any_face(state: BlockState) -> bool {
    crate::sculk_spreader::available_faces(state) != 0
}

/// `MultifaceBlock.hasAnyVacantFace` (`MultifaceBlock-...`): some face
/// of the state's own block is still false.
pub fn has_any_vacant_face(state: BlockState) -> bool {
    crate::sculk_spreader::DIRECTIONS
        .iter()
        .any(|(name, _, _, _)| state.property(name) == Some("false"))
}

/// `MultifaceBlock.canSurvive` (`MultifaceBlock`): at least one face
/// is set and every set face attaches to its neighbour.
pub fn can_survive<A: crate::access::ShapeContext>(access: &A, state: BlockState, pos: BlockPos) -> bool {
    let mut any = false;
    for face in dir::ALL {
        if !has_face(state, face) {
            continue;
        }
        let neighbour = crate::blocks::connect::offset(pos, face);
        if !can_attach_to(access, neighbour, face) {
            return false;
        }
        any = true;
    }
    any
}

/// `MultifaceBlock.getStateForPlacement` over `getNearestLookingDirections`
/// (`MultifaceBlock`): the first looking direction with a free,
/// attached face wins; an existing multiface state is extended, a water source
/// cell starts waterlogged. `None` when no direction qualifies.
pub fn placement_state<A: crate::access::ShapeContext>(
    access: &A,
    old: BlockState,
    pos: BlockPos,
    block: mc_data::block::Block,
    dirs: [u8; 6],
) -> Option<BlockState> {
    for towards in dirs {
        let neighbour = crate::blocks::connect::offset(pos, towards);
        if !can_attach_to(access, neighbour, towards) {
            continue;
        }
        let same = old.block() == block;
        if same && has_face(old, towards) {
            continue;
        }
        let base = if same {
            old
        } else {
            let me = block.default_state();
            let cell = crate::blocks::at(access, pos);
            let phys = cell.physics();
            if phys.fluid_source && phys.fluid_type == crate::fluid::FluidKind::WATER.id() {
                crate::blocks::set(me, "waterlogged", "true")
            } else {
                me
            }
        };
        return Some(add_face(base, towards));
    }
    None
}

/// `MultifaceBlock.canBeReplaced` (`MultifaceBlock`): replaced by
/// another item, or by the same item while a face is still free.
pub fn can_be_replaced(state: BlockState, item: mc_data::item::Item) -> bool {
    state.block().item() != Some(item) || has_any_vacant_face(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;

    #[test]
    fn resin_clump_faces_are_independent() {
        let base = Block::from_name("minecraft:resin_clump")
            .expect("resin_clump")
            .default_state();
        let s = add_face(base, dir::UP);
        assert!(has_face(s, dir::UP));
        assert!(!has_face(s, dir::DOWN));
        let s = add_face(s, dir::NORTH);
        assert!(has_face(s, dir::UP) && has_face(s, dir::NORTH));
        assert!(!has_face(s, dir::SOUTH));
    }
}
