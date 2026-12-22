//! `RailState` — rail layout resolution (`block
//! RailState`) plus the `BaseRailBlock` hooks that call it
//! (`onPlace` → `updateState`/`updateDir`, `neighborChanged` →
//! `shouldBeRemoved`/`updateState`, `BaseRailBlock`).
//!
//! Vanilla keeps two maps: `connections` (the cells this rail touches —
//! drives `AbstractMinecart.exits` via the chosen shape) and the shape
//! write-back (`state.setValue(shapeProperty, shape)` + `level.setBlock`,
//! `RailState`). `connectTo` re-resolves a touched
//! neighbour the same way, which is how one placed rail turns a T or a
//! corner.
//!
//! `level.hasNeighborSignal` (`RailState.place`'s `hasSignal`) is read from the
//! redstone state, so a curvy rail next to power resolves the powered order.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use super::{at, prop, redstone_wire, set, sturdy_rigid};
use crate::access::LevelAccess;

/// `BaseRailBlock.isRail` (`BaseRailBlock`) — `BlockTags.RAILS`.
fn is_rail(state: BlockState) -> bool {
    state.block().is_in_tag("minecraft:rails")
}

/// `RailBlock` is the only curvy rail (`isStraight == false`,
/// `RailBlock`); powered/detector/activator are straight.
fn is_straight(block: Block) -> bool {
    block.name() != "minecraft:rail"
}

/// The rail's `shape` property (`BaseRailBlock.getShapeProperty` — all four
/// rail blocks expose `shape`; powered rails are still `shape`-valued).
fn shape_of(state: BlockState) -> &'static str {
    state.property("shape").unwrap_or("north_south")
}

/// One rail's connection graph (`RailState`). `pos`/`state` are
/// the cell under resolution; `connections` is the cell list the current
/// shape claims.
struct RailState {
    pos: BlockPos,
    state: BlockState,
    straight: bool,
    connections: Vec<BlockPos>,
}

impl RailState {
    /// `RailState(level, pos, state)` (`RailState`): seeds `connections`
    /// from the state's *current* shape.
    fn new(_server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> Self {
        let shape = shape_of(state);
        let mut rs = RailState {
            pos,
            state,
            straight: is_straight(state.block()),
            connections: Vec::new(),
        };
        rs.update_connections(shape);
        rs
    }

    /// `RailState.updateConnections` (`RailState`) — the endpoint list per shape.
    fn update_connections(&mut self, shape: &str) {
        self.connections.clear();
        let (x, y, z) = (self.pos.x, self.pos.y, self.pos.z);
        let p = |dx: i32, dy: i32, dz: i32| BlockPos::new(x + dx, y + dy, z + dz);
        match shape {
            "north_south" => {
                self.connections.push(p(0, 0, -1));
                self.connections.push(p(0, 0, 1));
            }
            "east_west" => {
                self.connections.push(p(-1, 0, 0));
                self.connections.push(p(1, 0, 0));
            }
            "ascending_east" => {
                self.connections.push(p(-1, 0, 0));
                self.connections.push(p(1, 1, 0));
            }
            "ascending_west" => {
                self.connections.push(p(-1, 1, 0));
                self.connections.push(p(1, 0, 0));
            }
            "ascending_north" => {
                self.connections.push(p(0, 1, -1));
                self.connections.push(p(0, 0, 1));
            }
            "ascending_south" => {
                self.connections.push(p(0, 0, -1));
                self.connections.push(p(0, 1, 1));
            }
            "south_east" => {
                self.connections.push(p(1, 0, 0));
                self.connections.push(p(0, 0, 1));
            }
            "south_west" => {
                self.connections.push(p(-1, 0, 0));
                self.connections.push(p(0, 0, 1));
            }
            "north_west" => {
                self.connections.push(p(-1, 0, 0));
                self.connections.push(p(0, 0, -1));
            }
            "north_east" => {
                self.connections.push(p(1, 0, 0));
                self.connections.push(p(0, 0, -1));
            }
            _ => {}
        }
    }

    /// `RailState.removeSoftConnections` (`RailState`) — drop claimed links the other
    /// end no longer acknowledges; correct the entry to the rail's real
    /// cell when it does (getRail may resolve above/below).
    fn remove_soft_connections(&mut self, server: &impl LevelAccess) {
        let mut i = 0;
        while i < self.connections.len() {
            let cp = self.connections[i];
            match get_rail(server, cp) {
                Some(rail) if rail.connects_to(self.pos) => {
                    self.connections[i] = rail.pos;
                    i += 1;
                }
                _ => {
                    self.connections.remove(i);
                }
            }
        }
    }

    /// `RailState.hasConnection`/`connectsTo` (`RailState`) — xz match only.
    fn connects_to(&self, rail_pos: BlockPos) -> bool {
        self.connections
            .iter()
            .any(|c| c.x == rail_pos.x && c.z == rail_pos.z)
    }

    /// `RailState.canConnectTo` (`RailState`).
    fn can_connect_to(&self, rail: &RailState) -> bool {
        self.connects_to(rail.pos) || self.connections.len() != 2
    }

    /// `RailState.hasNeighborRail` (`RailState`) — the neighbour must want me back.
    fn has_neighbor_rail(&self, server: &impl LevelAccess, rail_pos: BlockPos) -> bool {
        let Some(mut neighbor) = get_rail(server, rail_pos) else {
            return false;
        };
        neighbor.remove_soft_connections(server);
        neighbor.can_connect_to(self)
    }

    /// `RailState.connectTo` (`RailState`) — append `rail` and re-resolve this rail's
    /// shape, then write it (`level.setBlock(pos, state, 3)`).
    #[inline(never)]
    fn connect_to(&mut self, mut server: &mut dyn LevelAccess, rail: &RailState) {
        let server = &mut server;
        self.connections.push(rail.pos);
        let (x, y, z) = (self.pos.x, self.pos.y, self.pos.z);
        let north = BlockPos::new(x, y, z - 1);
        let south = BlockPos::new(x, y, z + 1);
        let west = BlockPos::new(x - 1, y, z);
        let east = BlockPos::new(x + 1, y, z);
        let n = self.connects_to(north);
        let s = self.connects_to(south);
        let w = self.connects_to(west);
        let e = self.connects_to(east);
        let mut shape: Option<&'static str> = None;
        if n || s {
            shape = Some("north_south");
        }
        if w || e {
            shape = Some("east_west");
        }
        if !self.straight {
            if s && e && !n && !w {
                shape = Some("south_east");
            }
            if s && w && !n && !e {
                shape = Some("south_west");
            }
            if n && w && !s && !e {
                shape = Some("north_west");
            }
            if n && e && !s && !w {
                shape = Some("north_east");
            }
        }
        if shape == Some("north_south") {
            if is_rail(at(server, BlockPos::new(x, y + 1, z - 1))) {
                shape = Some("ascending_north");
            }
            if is_rail(at(server, BlockPos::new(x, y + 1, z + 1))) {
                shape = Some("ascending_south");
            }
        }
        if shape == Some("east_west") {
            if is_rail(at(server, BlockPos::new(x + 1, y + 1, z))) {
                shape = Some("ascending_east");
            }
            if is_rail(at(server, BlockPos::new(x - 1, y + 1, z))) {
                shape = Some("ascending_west");
            }
        }
        let shape = shape.unwrap_or("north_south");
        let next = self
            .state
            .with_property("shape", shape)
            .unwrap_or(self.state);
        self.state = next;
        // `level.setBlock(this.pos, this.state, 3)` (`RailState`) — flag 3 fires
        // neighbour pulses, which re-run `neighborChanged` → `updateDir`.
        server.set_block(self.pos, next, 3);
    }

    /// `RailState.place` (`RailState`) — the onPlace/neighbour resolution:
    /// count live neighbours, pick the shape, write it, then ask each
    /// touched rail to connect back.
    #[inline(never)]
    fn place(&mut self, mut server: &mut dyn LevelAccess, first: bool, default_shape: &'static str) {
        let server = &mut server;
        let (x, y, z) = (self.pos.x, self.pos.y, self.pos.z);
        let north = BlockPos::new(x, y, z - 1);
        let south = BlockPos::new(x, y, z + 1);
        let west = BlockPos::new(x - 1, y, z);
        let east = BlockPos::new(x + 1, y, z);
        let n = Self::has_neighbor_rail(self, server, north);
        let s = Self::has_neighbor_rail(self, server, south);
        let w = Self::has_neighbor_rail(self, server, west);
        let e = Self::has_neighbor_rail(self, server, east);
        let mut shape: Option<&'static str> = None;
        let ns = n || s;
        let we = w || e;
        if ns && !we {
            shape = Some("north_south");
        }
        if we && !ns {
            shape = Some("east_west");
        }
        let se = s && e;
        let sw = s && w;
        let ne = n && e;
        let nw = n && w;
        if !self.straight {
            if se && !n && !w {
                shape = Some("south_east");
            }
            if sw && !n && !e {
                shape = Some("south_west");
            }
            if nw && !s && !e {
                shape = Some("north_west");
            }
            if ne && !s && !w {
                shape = Some("north_east");
            }
        }
        if shape.is_none() {
            if ns && we {
                shape = Some(default_shape);
            } else if ns {
                shape = Some("north_south");
            } else if we {
                shape = Some("east_west");
            }
            if !self.straight {
                // `RailState.place` (`RailState`): `hasSignal` is
                // `level.hasNeighborSignal(pos)` (`BaseRailBlock.updateDir`,
                // `BaseRailBlock`). A powered neighbour picks the corner
                // order south-first; without one the order is north-first.
                if super::redstone::has_neighbor_signal(&*server, self.pos) {
                    if se {
                        shape = Some("south_east");
                    }
                    if sw {
                        shape = Some("south_west");
                    }
                    if ne {
                        shape = Some("north_east");
                    }
                    if nw {
                        shape = Some("north_west");
                    }
                } else {
                    if nw {
                        shape = Some("north_west");
                    }
                    if ne {
                        shape = Some("north_east");
                    }
                    if sw {
                        shape = Some("south_west");
                    }
                    if se {
                        shape = Some("south_east");
                    }
                }
            }
        }
        if shape == Some("north_south") {
            if is_rail(at(server, BlockPos::new(x, y + 1, z - 1))) {
                shape = Some("ascending_north");
            }
            if is_rail(at(server, BlockPos::new(x, y + 1, z + 1))) {
                shape = Some("ascending_south");
            }
        }
        if shape == Some("east_west") {
            if is_rail(at(server, BlockPos::new(x + 1, y + 1, z))) {
                shape = Some("ascending_east");
            }
            if is_rail(at(server, BlockPos::new(x - 1, y + 1, z))) {
                shape = Some("ascending_west");
            }
        }
        let shape = shape.unwrap_or(default_shape);
        self.update_connections(shape);
        let next = self
            .state
            .with_property("shape", shape)
            .unwrap_or(self.state);
        self.state = next;
        let stored = at(server, self.pos);
        if first || stored != next {
            server.set_block(self.pos, next, 3);
            // `RailState.place`'s fan-out (`RailState`): each claimed
            // connection that wants us re-resolves (`connectTo`).
            for i in 0..self.connections.len() {
                let cp = self.connections[i];
                if let Some(mut neighbor) = get_rail(server, cp) {
                    neighbor.remove_soft_connections(server);
                    if neighbor.can_connect_to(self) {
                        neighbor.connect_to(*server, self);
                    }
                }
            }
        }
    }
}

/// `RailState.getRail` (`RailState`) — same cell, then above, then below.
fn get_rail(server: &impl LevelAccess, pos: BlockPos) -> Option<RailState> {
    for dy in [0, 1, -1] {
        let p = BlockPos::new(pos.x, pos.y + dy, pos.z);
        let st = at(server, p);
        if is_rail(st) {
            return Some(RailState::new(server, p, st));
        }
    }
    None
}

/// `BaseRailBlock.updateDir` (`BaseRailBlock`) →
/// `RailState.place`. `first` is `true` only for `onPlace`.
#[inline(always)]
pub fn update_dir(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, first: bool) {
    update_dir_dyn(server, pos, state, first);
}

#[inline(never)]
pub fn update_dir_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState, first: bool) {
    let server = &mut server;
    let mut rs = RailState::new(server, pos, state);
    let current = shape_of(state);
    rs.place(*server, first, current);
}

/// `BaseRailBlock.onPlace` (`BaseRailBlock`) → `updateState(state, level,
/// pos, movedByPiston)` (`BaseRailBlock`): re-resolve the shape, then for straight rails
/// (`isStraight`) run the neighbour path once on the new state with this block as source.
#[inline(always)]
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    on_place_dyn(server, pos, state);
}

/// Non-generic core of [`on_place`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn on_place_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    update_dir_dyn(*server, pos, state, true);
    if is_straight(state.block()) {
        let new = at(server, pos);
        neighbor_changed_dyn(*server, pos, new, state.block());
    }
    // `DetectorRailBlock.onPlace` (`DetectorRailBlock`): `updateState`, then `checkPressed`
    // on the updated state.
    if state.block().name() == "minecraft:detector_rail" {
        let now = at(server, pos);
        detector_check_pressed_dyn(*server, pos, now);
    }
}

/// `DetectorRailBlock.getSearchBB` (`DetectorRailBlock`): the cell inset 0.2 in x and z.
pub fn detector_search_box(pos: BlockPos) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(
        pos.x as f64 + 0.2,
        pos.y as f64,
        pos.z as f64 + 0.2,
        pos.x as f64 + 1.0 - 0.2,
        pos.y as f64 + 1.0 - 0.2,
        pos.z as f64 + 1.0 - 0.2,
    )
}

/// `DetectorRailBlock.entityInside` (`DetectorRailBlock`): an unpowered detector rail that
/// an entity overlaps runs `checkPressed` (the server side only).
pub fn detector_entity_inside(server: &mut impl LevelAccess, pos: BlockPos) {
    let state = at(server, pos);
    if state.block().name() != "minecraft:detector_rail" || prop(state, "powered") == Some("true") {
        return;
    }
    detector_check_pressed(server, pos, state);
}

/// `DetectorRailBlock.tick` (`DetectorRailBlock`): a powered detector re-checks its minecart each
/// scheduled tick.
#[inline(always)]
pub fn detector_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "powered") == Some("true") {
        detector_check_pressed_dyn(server, pos, state);
    }
}

/// `DetectorRailBlock.checkPressed` (`DetectorRailBlock`): a minecart inside the search box presses
/// the rail (`POWERED` true). A transition updates the connected rails (`updatePowerToConnected`), the rail's
/// own cell and the cell below (`updateNeighborsAt`). A pressed rail re-schedules itself in 20 ticks, and
/// the output signal pulses.
#[inline(always)]
pub fn detector_check_pressed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    detector_check_pressed_dyn(server, pos, state);
}

/// Non-generic core of [`detector_check_pressed`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn detector_check_pressed_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    if !super::grow::rail_survives(&*server, pos) || at(server, pos).block().name() != "minecraft:detector_rail" {
        return;
    }
    let block = state.block();
    let was = prop(state, "powered") == Some("true");
    let should = server.minecart_in_box(detector_search_box(pos));
    if should != was {
        let next = set(state, "powered", if should { "true" } else { "false" });
        server.set_block(pos, next, 3);
        // `DetectorRailBlock.updatePowerToConnected` (`DetectorRailBlock`): `neighborChanged` on each connection.
        let rail = RailState::new(&*server, pos, next);
        for connection in rail.connections.clone() {
            let conn_state = at(server, connection);
            crate::neighbor::neighbor_changed(server, connection, connection, conn_state.block());
        }
        crate::behavior::update_neighbors_at(server, pos, block);
        crate::behavior::update_neighbors_at(server, BlockPos::new(pos.x, pos.y - 1, pos.z), block);
    }
    if should {
        server.schedule_block_tick(pos, block, 20, 0);
    }
    crate::behavior::update_neighbour_for_output_signal(server, pos, block);
}

/// `BaseRailBlock.neighborChanged` (`BaseRailBlock`): pop when unsupported,
/// else `updateState(state, level, pos, block)` (`BaseRailBlock`) for the source `block`.
#[inline(always)]
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: Block) {
    neighbor_changed_dyn(server, pos, state, source);
}

/// Non-generic core of [`neighbor_changed`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn neighbor_changed_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState, source: Block) {
    let server = &mut server;
    if !is_rail(at(server, pos)) {
        return;
    }
    if should_be_removed(server, pos, shape_of(state)) {
        // `BaseRailBlock.neighborChanged` (`BaseRailBlock`): `dropResources` then
        // `level.removeBlock(pos, movedByPiston)`, a plain write of the fluid's legacy block with
        // no level event and no `BLOCK_DESTROY` (that is `Level.destroyBlock`, not `removeBlock`).
        let old = at(server, pos);
        crate::update::drop_block_resources(server, pos, old, None);
        server.set_block(pos, crate::update::legacy_block_for(old), 3);
    } else {
        update_state(*server, pos, state, source);
    }
}

/// `BaseRailBlock.updateState(state, level, pos, block)` (`BaseRailBlock`) is empty. The
/// overrides are `RailBlock.updateState` (`RailBlock`), which re-resolves
/// only for a signal-source neighbour with three potential connections, and
/// `PoweredRailBlock.updateState` (`PoweredRailBlock`). Detector rails
/// keep the empty base.
fn update_state(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState, source: Block) {
    let server = &mut server;
    match state.block().name() {
        "minecraft:rail" => {
            if redstone_wire::is_signal_source(source.default_state()) && count_potential_connections(server, pos) == 3 {
                update_dir_dyn(*server, pos, state, false);
            }
        }
        "minecraft:powered_rail" | "minecraft:activator_rail" => powered_update_state(server, pos, state),
        _ => {}
    }
}

/// `RailState.countPotentialConnections` (`RailState`): the horizontal
/// neighbours for which `hasRail` holds (`RailState`: same, above or below is a rail).
fn count_potential_connections(server: &impl LevelAccess, pos: BlockPos) -> usize {
    let (x, y, z) = (pos.x, pos.y, pos.z);
    [
        BlockPos::new(x, y, z - 1),
        BlockPos::new(x, y, z + 1),
        BlockPos::new(x - 1, y, z),
        BlockPos::new(x + 1, y, z),
    ]
    .into_iter()
    .filter(|&p| get_rail(server, p).is_some())
    .count()
}

/// `PoweredRailBlock.updateState` (`PoweredRailBlock`): POWERED follows the
/// neighbour signal or a powered rail chain. A change notifies the block below, and the
/// block above on a slope.
fn powered_update_state(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let is_powered = prop(state, "powered") == Some("true");
    let should = super::redstone::has_neighbor_signal(&*server, pos)
        || find_powered_rail_signal(&*server, pos, state, true, 0)
        || find_powered_rail_signal(&*server, pos, state, false, 0);
    if should != is_powered {
        let value = if should { "true" } else { "false" };
        server.set_block(pos, set(state, "powered", value), 3);
        let block = state.block();
        crate::neighbor::update_neighbors_at(server, BlockPos::new(pos.x, pos.y - 1, pos.z), block);
        if shape_of(state).starts_with("ascending_") {
            crate::neighbor::update_neighbors_at(server, BlockPos::new(pos.x, pos.y + 1, pos.z), block);
        }
    }
}

/// `PoweredRailBlock.findPoweredRailSignal` (`PoweredRailBlock`): walk up to
/// eight rail links in one direction, checking the cell and, unless it is the start of
/// a slope, the cell below.
fn find_powered_rail_signal(server: &impl LevelAccess, pos: BlockPos, state: BlockState, forward: bool, depth: i32) -> bool {
    if depth >= 8 {
        return false;
    }
    let (mut x, mut y, mut z) = (pos.x, pos.y, pos.z);
    let mut check_below = true;
    let mut shape = shape_of(state);
    match shape {
        "north_south" => z += if forward { 1 } else { -1 },
        "east_west" => x += if forward { -1 } else { 1 },
        "ascending_east" => {
            if forward {
                x -= 1;
            } else {
                x += 1;
                y += 1;
                check_below = false;
            }
            shape = "east_west";
        }
        "ascending_west" => {
            if forward {
                x -= 1;
                y += 1;
                check_below = false;
            } else {
                x += 1;
            }
            shape = "east_west";
        }
        "ascending_north" => {
            if forward {
                z += 1;
            } else {
                z -= 1;
                y += 1;
                check_below = false;
            }
            shape = "north_south";
        }
        "ascending_south" => {
            if forward {
                z += 1;
                y += 1;
                check_below = false;
            } else {
                z -= 1;
            }
            shape = "north_south";
        }
        _ => {}
    }
    let own = state.block().name();
    is_same_rail_with_power(server, BlockPos::new(x, y, z), own, forward, depth, shape)
        || (check_below && is_same_rail_with_power(server, BlockPos::new(x, y - 1, z), own, forward, depth, shape))
}

/// `PoweredRailBlock.isSameRailWithPower` (`PoweredRailBlock`): a rail of the
/// same block (`state.is(this)`), not perpendicular to `dir`, that is powered and either
/// fed by a signal or continuing the chain.
fn is_same_rail_with_power(
    server: &impl LevelAccess,
    pos: BlockPos,
    own: &str,
    forward: bool,
    depth: i32,
    dir: &str,
) -> bool {
    let state = at(server, pos);
    if state.block().name() != own {
        return false;
    }
    let mine = shape_of(state);
    let perpendicular = (dir == "east_west" && matches!(mine, "north_south" | "ascending_north" | "ascending_south"))
        || (dir == "north_south" && matches!(mine, "east_west" | "ascending_east" | "ascending_west"));
    if perpendicular || prop(state, "powered") != Some("true") {
        return false;
    }
    super::redstone::has_neighbor_signal(server, pos) || find_powered_rail_signal(server, pos, state, forward, depth + 1)
}

/// `BaseRailBlock.shouldBeRemoved` (`BaseRailBlock`): rigid support below, plus
/// the raised neighbour for slopes. Every support is `canSupportRigidBlock`
/// (`Block`, `isFaceSturdy(UP, RIGID)`), not the full face.
fn should_be_removed(server: &impl LevelAccess, pos: BlockPos, shape: &str) -> bool {
    use super::dir;
    if !sturdy_rigid(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP) {
        return true;
    }
    match shape {
        "ascending_east" => !sturdy_rigid(server, BlockPos::new(pos.x + 1, pos.y, pos.z), dir::UP),
        "ascending_west" => !sturdy_rigid(server, BlockPos::new(pos.x - 1, pos.y, pos.z), dir::UP),
        "ascending_north" => !sturdy_rigid(server, BlockPos::new(pos.x, pos.y, pos.z - 1), dir::UP),
        "ascending_south" => !sturdy_rigid(server, BlockPos::new(pos.x, pos.y, pos.z + 1), dir::UP),
        _ => false,
    }
}
