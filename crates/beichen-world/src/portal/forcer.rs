//! Port of `PortalForcer` plus the
//! slice of `PoiManager` it uses (`findClosestPortalPosition`'s square query
//! over `PoiTypes.NETHER_PORTAL` records).
//!
//! POI records live in the per-level [`PoiManager`] (`crate::poi`), which
//! persists them to the level's `poi/` region files exactly like vanilla —
//! a portal pair built before a restart is found after it.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::poi::{Occupancy, PoiManager};
use crate::portal::shape::{self, Axis, FoundRectangle};
use crate::border::WorldBorderState;

/// `PortalForcer.TICKET_RADIUS` / frame box constants (`PortalForcer`).
pub const TICKET_RADIUS: i32 = 3;
/// `NETHER_PORTAL_RADIUS` — the nether-side search radius.
pub const NETHER_PORTAL_RADIUS: i32 = 16;
/// `OVERWORLD_PORTAL_RADIUS` — the overworld-side search radius.
pub const OVERWORLD_PORTAL_RADIUS: i32 = 128;

/// `PortalForcer.findClosestPortalPosition` (`PortalForcer`):
/// the closest nether-portal POI to `approximate_exit_pos` within `radius`,
/// filtered to positions whose block actually has a `HORIZONTAL_AXIS`
/// property (portal blocks). `get_block` is the destination level's read.
///
/// `is_loaded` mirrors vanilla's implicit residency: `level.getBlockState`
/// runs right after `PoiManager.ensureLoadedAndValid`, which loads the
/// candidate chunks synchronously — a block check therefore never sees an
/// unloaded chunk. Here chunk IO is async, and `get_block` on a cold chunk
/// reads AIR, which would falsely reject a live POI record; when the chunk is
/// not resident the record is trusted instead (records come from the level's
/// `poi/` region files or from this session's block writes, and removals go
/// through the POI block-change hook).
///
/// The caller must first complete `PoiManager.ensureLoadedAndValid` and defer
/// while it returns `false`. This function is only the search, so the server's
/// async gate walks the square once, preserving vanilla's one load-then-search
/// sequence (`PortalForcer`).
pub fn find_closest_portal_position(
    poi: &mut PoiManager,
    border: &WorldBorderState,
    approximate_exit_pos: BlockPos,
    radius: i32,
    is_loaded: &dyn Fn(BlockPos) -> bool,
    get_block: &dyn Fn(BlockPos) -> BlockState,
) -> Option<BlockPos> {
    let mut best: Option<BlockPos> = None;
    let mut best_key = (i64::MAX, i32::MAX);
    for (pos, _) in poi.get_in_square(
        |t| t.name == "minecraft:nether_portal",
        approximate_exit_pos,
        radius,
        Occupancy::Any,
    ) {
        if !border.is_within_xz(pos.x as f64, pos.z as f64) {
            continue;
        }
        if is_loaded(pos) && Axis::of_portal(get_block(pos)).is_none() {
            continue;
        }
        let dx = (pos.x - approximate_exit_pos.x) as i64;
        let dy = (pos.y - approximate_exit_pos.y) as i64;
        let dz = (pos.z - approximate_exit_pos.z) as i64;
        let dist = dx * dx + dy * dy + dz * dz;
        let key = (dist, pos.y);
        if key < best_key {
            best_key = key;
            best = Some(pos);
        }
    }
    best
}

/// `PortalForcer.createPortal` (`PortalForcer`).
///
/// `search_radius` is vanilla's fixed `16` for the spiral
/// (`BlockPos.spiralAround(origin, 16, …)`), or Paper's
/// `portal-create-radius` when `base != Vanilla` (the caller passes it).
/// `max_placeable_y` = `min(max_y, min_y + logical_height - 1)`
/// (`PortalForcer`); `min_y` bounds the downward scan.
/// `create_portal_radius` is not used by vanilla's `createPortal` — the
/// caller applies the knob by passing `search_radius`.
#[inline(always)]
pub fn create_portal(
    server: &mut impl LevelAccess,
    origin: BlockPos,
    portal_axis: Axis,
    min_y: i32,
    max_placeable_y: i32,
    search_radius: i32,
    border: &WorldBorderState,
) -> Option<FoundRectangle> {
    create_portal_dyn(server, origin, portal_axis, min_y, max_placeable_y, search_radius, border)
}

/// Non-generic core of [`create_portal`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn create_portal_dyn(
    mut server: &mut dyn LevelAccess,
    origin: BlockPos,
    portal_axis: Axis,
    min_y: i32,
    max_placeable_y: i32,
    search_radius: i32,
    border: &WorldBorderState,
) -> Option<FoundRectangle> {
    let server = &mut server;
    let direction = portal_axis.positive();
    let mut closest_full_distance_sqr = -1.0f64;
    let mut closest_full_position: Option<BlockPos> = None;
    let mut closest_partial_distance_sqr = -1.0f64;
    let mut closest_partial_position: Option<BlockPos> = None;

    // `for (BlockPos.MutableBlockPos columnPos : BlockPos.spiralAround(origin, 16, EAST, SOUTH))`
    for column_pos in spiral_around(origin, search_radius, dir::EAST, dir::SOUTH) {
        let (sx, _, sz) = step(direction);
        if !border.is_within_xz(column_pos.x as f64, column_pos.z as f64)
            || !border.is_within_xz((column_pos.x + sx) as f64, (column_pos.z + sz) as f64)
        {
            continue;
        }
        let height = max_placeable_y.min(height_at(server, column_pos));
        let mut column = column_pos;
        let mut y = height;
        while y >= min_y {
            column.y = y;
            if can_portal_replace_block(server.get_block(column)) {
                let first_empty_y = y;
                let mut scan = y;
                while scan > min_y
                    && can_portal_replace_block(server.get_block(BlockPos::new(column.x, scan - 1, column.z)))
                {
                    scan -= 1;
                }
                if scan + 4 <= max_placeable_y {
                    let delta_y = first_empty_y - scan;
                    if delta_y <= 0 || delta_y >= 3 {
                        let base = BlockPos::new(column.x, scan, column.z);
                        if can_host_frame(server, base, direction, 0) {
                            let dx = (base.x - origin.x) as f64;
                            let dy = (base.y - origin.y) as f64;
                            let dz = (base.z - origin.z) as f64;
                            let distance = dx * dx + dy * dy + dz * dz;
                            let full = can_host_frame(server, base, direction, -1)
                                && can_host_frame(server, base, direction, 1);
                            if full
                                && (closest_full_distance_sqr == -1.0
                                    || closest_full_distance_sqr > distance)
                            {
                                closest_full_distance_sqr = distance;
                                closest_full_position = Some(base);
                            }
                            if closest_full_distance_sqr == -1.0
                                && (closest_partial_distance_sqr == -1.0
                                    || closest_partial_distance_sqr > distance)
                            {
                                closest_partial_distance_sqr = distance;
                                closest_partial_position = Some(base);
                            }
                        }
                    }
                }
            }
            y -= 1;
        }
    }

    if closest_full_distance_sqr == -1.0 && closest_partial_distance_sqr != -1.0 {
        closest_full_position = closest_partial_position;
        closest_full_distance_sqr = closest_partial_distance_sqr;
    }

    let closest_full_position = if closest_full_distance_sqr == -1.0 {
        // `int minStartY = Math.max(this.level.getMinY() - -1, 70);`
        let min_start_y = (min_y + 1).max(70);
        let max_start_y = max_placeable_y - 9;
        if max_start_y < min_start_y {
            return None;
        }
        let (sdx, _, sdz) = step(direction);
        let pos = BlockPos::new(origin.x - sdx, origin.y.clamp(min_start_y, max_start_y), origin.z - sdz);
        let pos = border.clamp_to_bounds(pos.x as f64, pos.y as f64, pos.z as f64);
        let (cdx, _, cdz) = step(clockwise(direction));
        for bx in -1..2 {
            for width in 0..2 {
                for height in -1..3 {
                    let block = if height < 0 { "minecraft:obsidian" } else { "minecraft:air" };
                    let p = BlockPos::new(
                        pos.x + width * sdx + bx * cdx,
                        pos.y + height,
                        pos.z + width * sdz + bx * cdz,
                    );
                    server.set_block(p, state_of(block), 3);
                }
            }
        }
        pos
    } else {
        closest_full_position.expect("full position set")
    };

    // Frame: obsidian ring (`setBlock(mutable, OBSIDIAN, 3)`).
    let obsidian = state_of("minecraft:obsidian");
    for width in -1..3 {
        for height in -1..4 {
            if width == -1 || width == 2 || height == -1 || height == 3 {
                let p = BlockPos::new(
                    closest_full_position.x + width * step(direction).0,
                    closest_full_position.y + height,
                    closest_full_position.z + width * step(direction).2,
                );
                server.set_block(p, obsidian, 3);
            }
        }
    }

    // Interior: portal blocks (`setBlock(mutable, portalBlockState, 18)`).
    let portal = shape::portal_state(portal_axis);
    for width in 0..2 {
        for height in 0..3 {
            let p = BlockPos::new(
                closest_full_position.x + width * step(direction).0,
                closest_full_position.y + height,
                closest_full_position.z + width * step(direction).2,
            );
            server.set_block(p, portal, 18);
        }
    }

    Some(FoundRectangle { min_corner: closest_full_position, axis1_size: 2, axis2_size: 3 })
}

/// `PortalForcer.canPortalReplaceBlock` (`PortalForcer`):
/// `state.canBeReplaced() && state.getFluidState().isEmpty()`.
fn can_portal_replace_block(state: BlockState) -> bool {
    let phys = state.physics();
    phys.replaceable && !phys.has_fluid
}

/// `PortalForcer.canHostFrame` (`PortalForcer`).
fn can_host_frame(
    server: &mut impl LevelAccess,
    origin: BlockPos,
    direction: u8,
    offset: i32,
) -> bool {
    let clock_wise = clockwise(direction);
    let (fx, fz) = (step(direction).0, step(direction).2);
    let (cx, cz) = (step(clock_wise).0, step(clock_wise).2);
    for width in -1..3 {
        for height in -1..4 {
            let p = BlockPos::new(
                origin.x + fx * width + cx * offset,
                origin.y + height,
                origin.z + fz * width + cz * offset,
            );
            let state = server.get_block(p);
            if height < 0 && !is_solid(&state) {
                return false;
            }
            if height >= 0 && !can_portal_replace_block(state) {
                return false;
            }
        }
    }
    true
}

/// `BlockState.isSolid()` (`BlockBehaviour.BlockStateBase.isSolid` →
/// `legacySolid`) — the port's `physics().solid`.
fn is_solid(state: &BlockState) -> bool {
    state.physics().solid
}

fn state_of(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .unwrap_or_else(|| panic!("block {name} registered"))
        .default_state()
}

fn step(direction: u8) -> (i32, i32, i32) {
    crate::blocks::dir::step(direction)
}

fn clockwise(direction: u8) -> u8 {
    crate::blocks::dir::clockwise(direction)
}

/// `Heightmap.Types.MOTION_BLOCKING` height at `pos` — `ChunkAccess.getHeight`.
fn height_at(server: &impl LevelAccess, pos: BlockPos) -> i32 {
    server
        .world()
        .chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .map(|c| c.chunk.motion_blocking_first_available((pos.x & 15) as usize, (pos.z & 15) as usize))
        .unwrap_or(server.min_y())
}

/// `BlockPos.spiralAround(center, radius, firstDirection, secondDirection)`
/// (`BlockPos`) — the outward rectangular spiral, first position
/// = the center, stepping `first → second → first.opposite →
/// second.opposite` with leg lengths `1,1,2,2,3,3,…`.
fn spiral_around(center: BlockPos, radius: i32, first: u8, second: u8) -> Vec<BlockPos> {
    let directions = [first, second, dir::opposite(first), dir::opposite(second)];
    let mut cursor = shape::relative(center, second);
    let legs = 4 * radius;
    let mut leg: i32 = -1;
    let mut leg_size: i32 = 0;
    let mut leg_index: i32 = 0;
    let mut out = Vec::new();
    loop {
        cursor = shape::relative(cursor, directions[((leg + 4) % 4) as usize]);
        if leg_index >= leg_size {
            if leg >= legs {
                break;
            }
            leg += 1;
            leg_index = 0;
            leg_size = leg / 2 + 1;
        }
        leg_index += 1;
        out.push(cursor);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::LevelAccess;
    use crate::dimension::DimensionSpec;
    use crate::offline::OfflineLevel;
    use crate::poi::{poi_type, PoiManager};
    use mc_world::chunk::{Chunk, HeightRange};

    fn overworld_with_surface_and_cave() -> (OfflineLevel, DimensionSpec, WorldBorderState) {
        let spec = DimensionSpec::for_dimension_type("minecraft:overworld")
            .expect("overworld spec");
        let range = HeightRange {
            min_y: spec.min_y,
            height: (spec.max_y - spec.min_y) as usize,
        };
        let mut lvl = OfflineLevel::new(range, "minecraft:overworld").expect("offline level");
        let stone = state_of("minecraft:stone");
        let grass = state_of("minecraft:grass_block");
        let air = state_of("minecraft:air");
        for cx in -1..=1 {
            for cz in -1..=1 {
                let cp = ChunkPos::new(cx, cz);
                let mut chunk = Chunk::new(cp, range);
                for x in 0..16 {
                    for z in 0..16 {
                        // Solid stone from y=10..=63, grass surface at y=64, open sky above.
                        for y in 10..=63 {
                            chunk.set_block(BlockPos::new(x, y, z), stone);
                        }
                        chunk.set_block(BlockPos::new(x, 64, z), grass);
                        // Carve a wide cave chamber at y=20..=26 under the origin.
                        for y in 20..=26 {
                            chunk.set_block(BlockPos::new(x, y, z), air);
                        }
                    }
                }
                chunk.prime_heightmaps();
                lvl.world.insert_offline_chunk(chunk);
            }
        }
        let border = WorldBorderState::default();
        (lvl, spec, border)
    }

    #[test]
    fn high_nether_return_creates_portal_on_surface_not_cave() {
        let (mut lvl, spec, border) = overworld_with_surface_and_cave();
        let dir = lvl.world.dir.clone();
        let nether = DimensionSpec::for_dimension_type("minecraft:the_nether")
            .expect("nether spec");
        let approx = crate::portal::exit::approximate_exit(
            &border,
            nether,
            spec,
            mc_data::math::Vec3::new(0.5, 112.0, 0.5),
        );
        assert_eq!(approx.y, 112, "approximate_exit preserves source Y=112");

        let rect = create_portal(
            &mut lvl,
            approx,
            Axis::X,
            spec.min_y,
            spec.max_placeable_y(),
            NETHER_PORTAL_RADIUS,
            &border,
        )
        .expect("portal created");
        assert_eq!(
            rect.min_corner.y, 65,
            "origin Y=112 must choose flat surface (Y=65) over deep cave (Y=20), got {}",
            rect.min_corner.y
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn find_closest_portal_prefers_surface_over_cave_when_origin_is_y_112() {
        let (mut lvl, spec, border) = overworld_with_surface_and_cave();
        let dir = lvl.world.dir.clone();
        let range = HeightRange {
            min_y: spec.min_y,
            height: (spec.max_y - spec.min_y) as usize,
        };
        let mut poi = PoiManager::new(&dir, range);
        let portal_state = shape::portal_state(Axis::X);
        let ty = poi_type("minecraft:nether_portal").expect("portal poi");
        let cave_pos = BlockPos::new(0, 20, 0);
        let surface_pos = BlockPos::new(0, 70, 0);
        lvl.set_block(cave_pos, portal_state, 3);
        lvl.set_block(surface_pos, portal_state, 3);
        poi.add(cave_pos, ty);
        poi.add(surface_pos, ty);

        let approx = BlockPos::new(0, 112, 0);
        let found = find_closest_portal_position(
            &mut poi,
            &border,
            approx,
            OVERWORLD_PORTAL_RADIUS,
            &|p| lvl.world.chunk(ChunkPos::new(p.x >> 4, p.z >> 4)).is_some(),
            &|p| lvl.world.block_state(p),
        );
        assert_eq!(
            found,
            Some(surface_pos),
            "surface portal at Y=70 is closer to Y=112 than cave portal at Y=20"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
