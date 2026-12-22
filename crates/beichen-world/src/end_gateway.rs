//! `TheEndGatewayBlockEntity` + `EndGatewayBlock` —
//! `TheEndGatewayBlockEntity` and
//! `EndGatewayBlock`.
//!
//! The block entity owns three pieces of live state: the `age` that drives the
//! 200-tick spawn beam (`isSpawning`), the `teleportCooldown` counter started
//! at 40 by `triggerCooldown` and pulsed back every 2400 ticks, and the
//! `exitPortal` (+ `ExactTeleport`) target.
//!
//! Teleporting: `EndGatewayBlock.entityInside` arms the portal
//! process when the gateway is not cooling down and immediately calls
//! `triggerCooldown`; `getPortalDestination` then resolves
//! `getPortalPosition` (`TheEndGatewayBlockEntity`). When the End
//! gateway has no exit yet, the first traveller *creates* one: the port
//! mirrors `findOrCreateValidTeleportPos` — the shallow
//! `findValidSpawnInChunk` scan over resident chunks, `findTallestBlock`
//!  and the `end_island` fallback — then places a second gateway
//! 10 above the surface ( + `spawnGatewayPortal`).
//!
//! Async-IO divergence (the spawn/POI convention): `findExitPortalXZPosTentative`
//!  walks chunks with a synchronous `getChunk`; the port needs every
//! candidate chunk resident. It requests the 1024-block ring chunk and returns
//! `None` for this tick, and the caller retries next tick — `getPortalPosition`
//! returning `None` leaves the entity inside the portal with no cooldown
//! consumed beyond the one tick, so the trip simply starts a tick later
//! (vanilla would have blocked the server thread instead).

use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use mc_worldgen::feature::PosExt as _;

/// `TheEndGatewayBlockEntity.SPAWN_TIME`.
pub const SPAWN_TIME: i64 = 200;
/// `TheEndGatewayBlockEntity.COOLDOWN_TIME`.
pub const COOLDOWN_TIME: i32 = 40;
/// `TheEndGatewayBlockEntity.ATTENTION_INTERVAL`.
pub const ATTENTION_INTERVAL: i64 = 2400;
/// `TheEndGatewayBlockEntity.GATEWAY_HEIGHT_ABOVE_SURFACE`.
pub const GATEWAY_HEIGHT_ABOVE_SURFACE: i32 = 10;
/// `TheEndGatewayBlockEntity.EVENT_COOLDOWN` — the block-event id
/// `triggerCooldown` fires.
pub const EVENT_COOLDOWN: i32 = 1;

/// Live `TheEndGatewayBlockEntity` state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EndGateway {
    /// `age`.
    pub age: i64,
    /// `teleportCooldown`.
    pub teleport_cooldown: i32,
    /// `exitPortal` — persisted as `exit_portal`.
    pub exit_portal: Option<BlockPos>,
    /// `exactTeleport` — persisted as `ExactTeleport`.
    pub exact_teleport: bool,
    /// Whether the exit gateway at `exit_portal` still has to be placed. The
    /// vanilla feature sets it inline (`EndGatewayFeature`); the
    /// port places it from the host when the exit is resolved, because the
    /// island/worldgen path needs the level's chunk machinery.
    pub pending_exit_gateway: bool,
}

impl EndGateway {
    /// `loadAdditional`.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut gateway = Self::default();
        gateway.load_from_nbt(tag);
        gateway
    }

    /// Load only persisted fields; `teleportCooldown` and the pending exit are transient.
    pub fn load_from_nbt(&mut self, tag: &Compound) {
        self.age = match tag.get("Age") {
            Some(Tag::Long(age)) => *age,
            Some(Tag::Int(age)) => *age as i64,
            _ => 0,
        };
        let exit_portal = tag
            .get_int_array("exit_portal")
            .and_then(|pos| (pos.len() == 3).then(|| BlockPos::new(pos[0], pos[1], pos[2])))
            .or_else(|| {
                let pos = tag.get_compound("exit_portal")?;
                Some(BlockPos::new(
                    pos.get("X").and_then(|t| t.as_f64())? as i32,
                    pos.get("Y").and_then(|t| t.as_f64())? as i32,
                    pos.get("Z").and_then(|t| t.as_f64())? as i32,
                ))
            });
        self.exit_portal = exit_portal.filter(|p| {
            (-30_000_000..=30_000_000).contains(&p.x)
                && (-20_000_000..=20_000_000).contains(&p.y)
                && (-30_000_000..=30_000_000).contains(&p.z)
        });
        self.exact_teleport = tag
            .get("ExactTeleport")
            .and_then(|t| t.as_f64())
            .unwrap_or(0.0)
            != 0.0;
    }

    /// `saveAdditional`.
    pub fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        c.put_long("Age", self.age);
        if let Some(p) = self.exit_portal {
            c.insert("exit_portal", Tag::IntArray(vec![p.x, p.y, p.z]));
        }
        if self.exact_teleport {
            c.insert("ExactTeleport", Tag::Byte(1));
        }
        c
    }

    /// `isSpawning`.
    pub fn is_spawning(&self) -> bool {
        self.age < SPAWN_TIME
    }

    /// `isCoolingDown`.
    pub fn is_cooling_down(&self) -> bool {
        self.teleport_cooldown > 0
    }

    /// `setExitPosition`.
    pub fn set_exit_position(&mut self, pos: BlockPos, exact: bool) {
        self.exact_teleport = exact;
        self.exit_portal = Some(pos);
    }
}

/// `TheEndGatewayBlockEntity.portalTick`: age++, the cooldown
/// countdown, and the 2400-tick attention pulse. Returns whether the state
/// changed (vanilla `setChanged`).
pub fn portal_tick(gw: &mut EndGateway) -> bool {
    let spawning = gw.is_spawning();
    let cooling_down = gw.is_cooling_down();
    gw.age += 1;
    let mut fired_pulse = false;
    if cooling_down {
        gw.teleport_cooldown -= 1;
    } else if gw.age % ATTENTION_INTERVAL == 0 {
        // `triggerCooldown(level, pos, state, entity)` — the
        // caller applies the block event.
        gw.teleport_cooldown = COOLDOWN_TIME;
        fired_pulse = true;
    }
    let changed = spawning != gw.is_spawning() || cooling_down != gw.is_cooling_down();
    changed || fired_pulse
}

/// `TheEndGatewayBlockEntity.triggerCooldown`: the 40-tick
/// cooldown plus the block event that mirrors it to the client.
pub fn trigger_cooldown(gw: &mut EndGateway) {
    gw.teleport_cooldown = COOLDOWN_TIME;
}

/// `BlockPos.betweenClosed(start, end)` order for the `findValidSpawnInChunk`
/// scan: x fastest, then y, then z — the vanilla iterator order,
/// which the closest-distance tie-break depends on (strict `<`).
fn between_closed(a: BlockPos, b: BlockPos) -> impl Iterator<Item = BlockPos> {
    let (min_x, min_y, min_z) = (a.x.min(b.x), a.y.min(b.y), a.z.min(b.z));
    let (max_x, max_y, max_z) = (a.x.max(b.x), a.y.max(b.y), a.z.max(b.z));
    (min_x..=max_x).flat_map(move |x| {
        (min_y..=max_y).flat_map(move |y| (min_z..=max_z).map(move |z| BlockPos::new(x, y, z)))
    })
}

/// `BlockState.isCollisionShapeFullBlock` for the gateway scans — the port's
/// `physics().solid` stand-in (a full collision cube; `solid` is exactly the
/// "collides as a full block" flag in the block table).
fn is_full_block(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let state = server.get_block(pos);
    !state.is_air() && state.physics().solid
}

/// `TheEndGatewayBlockEntity.findTallestBlock`.
pub fn find_tallest_block(
    server: &impl crate::access::ShapeContext,
    around: BlockPos,
    dist: i32,
    allow_bedrock: bool,
    min_y: i32,
    max_y: i32,
) -> BlockPos {
    let mut tallest: Option<BlockPos> = None;
    for xd in -dist..=dist {
        for zd in -dist..=dist {
            if xd == 0 && zd == 0 && !allow_bedrock {
                continue;
            }
            let floor = tallest.map(|t| t.y).unwrap_or(min_y);
            let mut y = max_y;
            while y > floor {
                let pos = BlockPos::new(around.x + xd, y, around.z + zd);
                let state = server.get_block(pos);
                let full = !state.is_air() && state.physics().solid;
                let bedrock = state.block().name() == "minecraft:bedrock";
                if full && (allow_bedrock || !bedrock) {
                    tallest = Some(pos);
                    break;
                }
                y -= 1;
            }
        }
    }
    tallest.unwrap_or(around)
}

/// `TheEndGatewayBlockEntity.findExitPosition`.
pub fn find_exit_position(
    server: &impl crate::access::ShapeContext,
    exit_portal: BlockPos,
    min_y: i32,
    max_y: i32,
) -> BlockPos {
    let pos = find_tallest_block(server, exit_portal.offset(0, 2, 0), 5, false, min_y, max_y);
    pos.above(1)
}

/// `TheEndGatewayBlockEntity.findValidSpawnInChunk`.
pub fn find_valid_spawn_in_chunk(
    server: &impl crate::access::ShapeContext,
    chunk: ChunkPos,
) -> Option<BlockPos> {
    let start = BlockPos::new(chunk.x * 16, 30, chunk.z * 16);
    let max_y = server.max_y().saturating_sub(1);
    let end = BlockPos::new(chunk.x * 16 + 15, max_y, chunk.z * 16 + 15);
    let mut closest: Option<BlockPos> = None;
    let mut closest_dist = 0.0f64;
    for pos in between_closed(start, end) {
        let state = server.get_block(pos);
        if state.block().name() != "minecraft:end_stone" {
            continue;
        }
        let above = pos.above(1);
        let above2 = pos.above(2);
        if is_full_block(server, above) || is_full_block(server, above2) {
            continue;
        }
        let dist = (pos.x as f64).powi(2) + (pos.z as f64).powi(2);
        if closest.is_none() || dist < closest_dist {
            closest = Some(pos);
            closest_dist = dist;
        }
    }
    closest
}

/// `TheEndGatewayBlockEntity.findExitPortalXZPosTentative`,
/// async-IO form: the two 16-step chunk walks need each candidate resident.
/// Returns `None` when a chunk had to be requested (the caller retries).
pub fn find_exit_portal_xz_pos_tentative(
    server: &mut impl LevelAccess,
    end_gateway_pos: BlockPos,
) -> Option<Vec3> {
    let dir = Vec3::new(end_gateway_pos.x as f64, 0.0, end_gateway_pos.z as f64);
    let len = (dir.x * dir.x + dir.z * dir.z).sqrt();
    if len == 0.0 {
        // `Vec3.normalize()` of a zero vector is zero: the scan walks
        // nowhere and lands on the gateway itself.
        return Some(Vec3::default());
    }
    let unit = Vec3::new(dir.x / len, 0.0, dir.z / len);
    let mut pos = Vec3::new(unit.x * 1024.0, 0.0, unit.z * 1024.0);
    // Prefetch the whole walk (16 steps either side of the 1024-block ring). The scans below ask for one
    // chunk at a time and defer a tick per missing chunk, so the trip would wait a generation per chunk;
    // requesting the candidates together overlaps their generation. The chunks the scan reads, and so the
    // result, do not change: the walk still checks residency before it reads a chunk.
    for k in -16..=16 {
        let candidate = Vec3::new(pos.x + unit.x * 16.0 * k as f64, 0.0, pos.z + unit.z * 16.0 * k as f64);
        let chunk = chunk_of(candidate);
        if server.world().chunk(chunk).is_none() {
            server.world_mut().request_load(chunk);
        }
    }
    // `for (int chunkLimit = 16; !isChunkEmpty(...) && chunkLimit-- > 0; pos -= 16*dir)`
    for _ in 0..16 {
        if !chunk_resident(server, pos) {
            return None;
        }
        if chunk_empty(server, pos) {
            break;
        }
        pos = Vec3::new(pos.x - unit.x * 16.0, 0.0, pos.z - unit.z * 16.0);
    }
    // `for (int i = 16; isChunkEmpty(...) && i-- > 0; pos += 16*dir)`
    for _ in 0..16 {
        if !chunk_resident(server, pos) {
            return None;
        }
        if !chunk_empty(server, pos) {
            break;
        }
        pos = Vec3::new(pos.x + unit.x * 16.0, 0.0, pos.z + unit.z * 16.0);
    }
    Some(pos)
}

fn chunk_of(pos: Vec3) -> ChunkPos {
    ChunkPos::new(
        (pos.x / 16.0).floor() as i32,
        (pos.z / 16.0).floor() as i32,
    )
}

fn chunk_resident(server: &mut impl LevelAccess, pos: Vec3) -> bool {
    let chunk = chunk_of(pos);
    if server.world().chunk(chunk).is_some() {
        return true;
    }
    server.world_mut().request_load(chunk);
    false
}

/// `TheEndGatewayBlockEntity.isChunkEmpty`:
/// `getHighestFilledSectionIndex() == -1`.
fn chunk_empty(server: &impl LevelAccess, pos: Vec3) -> bool {
    let Some(loaded) = server.world().chunk(chunk_of(pos)) else { return true };
    loaded.chunk.sections.iter().all(|s| s.is_none())
}

/// `EndGatewayBlock.entityInside` — should the entity start the
/// portal process, and did the gateway consume its cooldown?
pub fn try_enter_portal(gw: &mut EndGateway) -> bool {
    if gw.is_cooling_down() {
        return false;
    }
    trigger_cooldown(gw);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `portalTick` ages the gateway, ends the spawn beam at 200 and pulses the
    /// cooldown every 2400 ticks.
    #[test]
    fn portal_tick_ages_and_pulses_the_cooldown() {
        let mut gw = EndGateway::default();
        assert!(gw.is_spawning(), "a fresh gateway is spawning");
        for _ in 0..SPAWN_TIME {
            portal_tick(&mut gw);
        }
        assert_eq!(gw.age, SPAWN_TIME);
        assert!(!gw.is_spawning(), "the beam ended at 200");
        // The pulse lands on the tick that makes `age % 2400 == 0`,
        // i.e. 400 after the beam ends.
        while gw.age < ATTENTION_INTERVAL {
            portal_tick(&mut gw);
        }
        assert_eq!(gw.age, ATTENTION_INTERVAL);
        assert_eq!(gw.teleport_cooldown, COOLDOWN_TIME, "the 2400-tick pulse");
        assert!(gw.is_cooling_down());
    }

    /// `triggerCooldown` sets 40; the tick decays it back to 0.
    #[test]
    fn cooldown_is_forty_ticks() {
        let mut gw = EndGateway::default();
        assert!(try_enter_portal(&mut gw), "the first entry is allowed");
        assert_eq!(gw.teleport_cooldown, COOLDOWN_TIME);
        assert!(!try_enter_portal(&mut gw), "a cooling gateway refuses");
        for _ in 0..COOLDOWN_TIME {
            portal_tick(&mut gw);
        }
        assert!(!gw.is_cooling_down(), "40 ticks clear it");
        assert!(try_enter_portal(&mut gw));
    }

    /// NBT round-trip.
    #[test]
    fn nbt_round_trips() {
        let gw = EndGateway {
            age: 42,
            teleport_cooldown: 0,
            exit_portal: Some(BlockPos::new(100, 70, -200)),
            exact_teleport: true,
            pending_exit_gateway: false,
        };
        let back = EndGateway::from_nbt(&gw.to_nbt());
        assert_eq!(back, gw);
    }
}

// ---------------------------------------------------------------------------
// World registration (the `jukebox.rs` convention: a per-level list of the
// ticking block entities, filled on chunk load and on the block-change hook,
// persisted back into the chunk's block-entity tag).
// ---------------------------------------------------------------------------

use crate::state::World;

impl World {
    /// Register the gateway BE at `pos` if missing, reading its NBT.
    pub fn ensure_end_gateway(&mut self, pos: BlockPos) {
        if self.end_gateways.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let gw = self
            .block_entity(pos)
            .map(EndGateway::from_nbt)
            .unwrap_or_default();
        self.end_gateways.push((pos, gw));
    }

    pub fn remove_end_gateway(&mut self, pos: BlockPos) {
        self.end_gateways.retain(|(p, _)| *p != pos);
    }

    pub fn end_gateway(&self, pos: BlockPos) -> Option<&EndGateway> {
        self.end_gateways.iter().find(|(p, _)| *p == pos).map(|(_, g)| g)
    }

    pub fn end_gateway_mut(&mut self, pos: BlockPos) -> Option<&mut EndGateway> {
        self.end_gateways.iter_mut().find(|(p, _)| *p == pos).map(|(_, g)| g)
    }

    /// Scan a freshly loaded chunk for gateway BEs (`sendBlockUpdated`-less
    /// loads: the palette knows the block, the NBT carries the state).
    pub fn register_end_gateways_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id")
                            .is_some_and(|id| matches!(id, "minecraft:end_gateway" | "end_gateway"))
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.end_gateways.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.end_gateways.push((p, EndGateway::from_nbt(&tag)));
        }
    }

    /// Persist + drop gateway BEs whose chunk is about to unload.
    pub fn unload_end_gateways_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, EndGateway, String)> = self
            .end_gateways
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, g)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| "minecraft:end_gateway".to_string());
                (*p, g.clone(), id)
            })
            .collect();
        for (p, g, id) in going {
            persist(self, p, &g, &id);
            self.end_gateways.retain(|(q, _)| *q != p);
        }
    }
}

/// Write the gateway's state into the chunk block-entity tag.
pub fn persist(world: &mut World, pos: BlockPos, gw: &EndGateway, id: &str) {
    let mut tag = world
        .block_entity(pos)
        .cloned()
        .unwrap_or_default();
    tag.insert(
        "id",
        Tag::String(if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") }),
    );
    tag.put_long("Age", gw.age);
    match gw.exit_portal {
        Some(p) => {
            tag.insert("exit_portal", Tag::IntArray(vec![p.x, p.y, p.z]));
        }
        None => {
            tag.remove("exit_portal");
        }
    }
    if gw.exact_teleport {
        tag.insert("ExactTeleport", Tag::Byte(1));
    } else {
        tag.remove("ExactTeleport");
    }
    world.set_block_entity(pos, tag);
}
