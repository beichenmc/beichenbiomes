//! World border model + packet construction.
//!
//! Vanilla anchor: `WorldBorder`. The
//! model mirrors its two extents: a `StaticBorderExtent` (the size is fixed)
//! and a `MovingBorderExtent` (a lerp from `from` to `to` over `lerpDuration`
//! ticks, whose walls read `previousSize`). `tick` is `WorldBorder.tick`
//! the damage branch is `LivingEntity.baseTick` and
//! is evaluated by [`WorldBorderState::player_outside_damage`]. The per-tick
//! clamp and the broadcast push live on the host (`beichen_server::world::border`):
//! they need players and entities.
//!
//! Flat model: one border per server (Meetups runs a single overworld).

use mc_data::math::BlockPos;
use mc_physics::BorderBox;

pub use mc_physics::{InvertedClampRange, clamp_checked};
use mc_protocol::packets::play_clientbound_ui as cbui;

/// `WorldBorder.CLAMP_EPSILON`, `9.999999747378752E-6`: the margin `isWithinBounds(AABB)`
/// (`WorldBorder`) and `clampVec3ToBound` keep off the max edge.
pub const CLAMP_EPSILON: f64 = 9.999999747378752E-6;

/// The default `absoluteMaxSize` (`WorldBorder`), which the server sets on every level
/// from `MinecraftServer.getAbsoluteMaxWorldSize` (`MinecraftServer`).
pub const ABSOLUTE_MAX_SIZE: i32 = 29_999_984;

/// `BorderStatus` (`BorderStatus`): `getStatus()` of the live extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStatus {
    Growing,
    Shrinking,
    Stationary,
}

impl BorderStatus {
    /// The enum constant's name.
    pub fn name(self) -> &'static str {
        match self {
            BorderStatus::Growing => "GROWING",
            BorderStatus::Shrinking => "SHRINKING",
            BorderStatus::Stationary => "STATIONARY",
        }
    }
}

/// `Mth.clamp(double, double, double)` (`Mth`): `value < min ? min : Math.min(value, max)`.
/// It never panics on an inverted range (a border narrower than its clamp margin).
fn mth_clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Live border state. Size is the *diameter* (`getSize` = side length).
#[derive(Debug, Clone)]
pub struct WorldBorderState {
    pub center_x: f64,
    pub center_z: f64,
    /// `getSize()`: `StaticBorderExtent.size`, or `MovingBorderExtent.size` while a lerp runs.
    pub size: f64,
    /// `MovingBorderExtent.previousSize`. A moving border's walls read it (`getMinX(0)` lerps
    /// from it at partial tick 0), so the wall trails the size by one tick.
    pub previous_size: f64,
    /// Whether the live extent is a `MovingBorderExtent`. A lerp stays moving until its last
    /// tick, including a zero-tick one that has not ticked yet.
    pub moving: bool,
    /// `MovingBorderExtent.from`.
    pub lerp_from: f64,
    /// `getLerpTarget()`: `to` of a moving extent, the size itself when static.
    pub lerp_target: f64,
    /// `getLerpTime()` = `MovingBorderExtent.lerpProgress`, in ticks. Always 0 when static.
    pub lerp_ticks_left: u64,
    /// `lerpDuration`: the ticks the moving extent was started with.
    pub lerp_ticks_total: u64,
    /// `absoluteMaxSize` (`WorldBorder`, `setAbsoluteMaxSize`): the walls never pass ±this.
    pub absolute_max_size: i32,
    /// `damageSafeZone` (`getSafeZone`): block margin past the wall before damage starts.
    pub safe_zone: f64,
    /// `damagePerBlock` (`getDamagePerBlock`): damage per block beyond the safe zone, per tick.
    pub damage_per_block: f64,
    /// `warningTime` in TICKS (vanilla `WorldBorder.warningTime`,
    /// `WorldBorder`; `/worldborder warning time` stores ticks and the
    /// reply prints seconds, `WorldBorderCommand`). The client
    /// uses it as the tint delay (`ClientboundSetBorderWarningDelayPacket`).
    pub warn_ticks: i32,
    /// `warningBlocks` distance → screen tint.
    pub warn_blocks: i32,
}

impl Default for WorldBorderState {
    /// `WorldBorder.Settings.DEFAULT` (`WorldBorder`):
    /// `new Settings(0.0, 0.0, 0.2, 5.0, 5, 300, 5.9999968E7, 0L, 0.0)` —
    /// center 0/0, damage 0.2/block, safe zone 5, warning 5 blocks and
    /// **300 ticks**, size 59,999,968 (the diameter; `MAX_SIZE` is
    /// 5.9999968E7). `applyInitialSettings` pushes every one of those onto
    /// the live border at boot, so 300 is what a fresh vanilla
    /// world really has — the 15 ticks here was the pre-26.2 value.
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_z: 0.0,
            size: 59_999_968.0,
            previous_size: 59_999_968.0,
            moving: false,
            lerp_from: 59_999_968.0,
            lerp_target: 59_999_968.0,
            lerp_ticks_left: 0,
            lerp_ticks_total: 0,
            absolute_max_size: ABSOLUTE_MAX_SIZE,
            safe_zone: 5.0,
            damage_per_block: 0.2,
            warn_ticks: 300,
            warn_blocks: 5,
        }
    }
}

/// `WorldBorder.Settings` (`WorldBorder`): the saved border record, and the input of
/// `applyInitialSettings`. `lerp_time` is `getLerpTime()` (ticks left), `size` the current size.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderSettings {
    pub center_x: f64,
    pub center_z: f64,
    pub damage_per_block: f64,
    pub safe_zone: f64,
    pub warning_blocks: i32,
    pub warning_time: i32,
    pub size: f64,
    pub lerp_time: i64,
    pub lerp_target: f64,
}

impl Default for BorderSettings {
    /// `WorldBorder.Settings.DEFAULT` (`WorldBorder`).
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_z: 0.0,
            damage_per_block: 0.2,
            safe_zone: 5.0,
            warning_blocks: 5,
            warning_time: 300,
            size: 59_999_968.0,
            lerp_time: 0,
            lerp_target: 0.0,
        }
    }
}

impl WorldBorderState {
    /// `new WorldBorder(settings)` then `applyInitialSettings` (`WorldBorder`): the center, damage,
    /// safe zone and warnings are set, then a positive `lerp_time` lerps from `size` to `lerp_target` over it,
    /// otherwise the border is static at `size`.
    pub fn from_settings(s: &BorderSettings) -> Self {
        let mut b = Self::default();
        b.set_center(s.center_x, s.center_z);
        b.damage_per_block = s.damage_per_block;
        b.safe_zone = s.safe_zone;
        b.warn_blocks = s.warning_blocks;
        b.warn_ticks = s.warning_time;
        if s.lerp_time > 0 {
            b.lerp_size_between(s.size, s.lerp_target, s.lerp_time as u64);
        } else {
            b.set_size(s.size);
        }
        b
    }
    /// The size the walls are cut from: `getMinX(0)` reads `previousSize` of a moving extent
    /// (`MovingBorderExtent.getMinX`, `WorldBorder`, `Mth.lerp(0, previousSize, size)`)
    /// and the fixed size of a static one (`StaticBorderExtent`).
    fn wall_size(&self) -> f64 {
        if self.moving {
            self.previous_size
        } else {
            self.size
        }
    }

    /// `getMinX()`, `getMaxX()`, `getMinZ()`, `getMaxZ()` at partial tick 0 (`WorldBorder`),
    /// each clamped to ±`absoluteMaxSize` (`MovingBorderExtent`, `StaticBorderExtent.updateBox`
    /// ). The server reads these at partial tick 0 only.
    pub fn bounds(&self) -> BorderBox {
        let half = self.wall_size() / 2.0;
        let lim = self.absolute_max_size as f64;
        BorderBox {
            min_x: mth_clamp(self.center_x - half, -lim, lim),
            min_z: mth_clamp(self.center_z - half, -lim, lim),
            max_x: mth_clamp(self.center_x + half, -lim, lim),
            max_z: mth_clamp(self.center_z + half, -lim, lim),
        }
    }

    /// `WorldBorder.getStatus` (`WorldBorder`): the moving extent's direction, or
    /// `STATIONARY` for a static one (`StaticBorderExtent.getStatus`).
    pub fn status(&self) -> BorderStatus {
        if !self.moving {
            BorderStatus::Stationary
        } else if self.lerp_target < self.lerp_from {
            BorderStatus::Shrinking
        } else {
            BorderStatus::Growing
        }
    }

    /// `getLerpSpeed()` (`WorldBorder`): `|from - to| / duration` of a moving extent, which is
    /// infinite for a zero-tick lerp (`MovingBorderExtent.getLerpSpeed`); 0 when static.
    pub fn lerp_speed(&self) -> f64 {
        if self.moving {
            (self.lerp_from - self.lerp_target).abs() / self.lerp_ticks_total as f64
        } else {
            0.0
        }
    }

    /// `getLerpTime()` (`WorldBorder`): the ticks left of a moving extent, 0 when static.
    pub fn lerp_time(&self) -> i64 {
        self.lerp_ticks_left as i64
    }

    /// `WorldBorder.isWithinBounds(double, double, double)` (`WorldBorder`):
    /// `x >= minX - margin && x < maxX + margin && z >= minZ - margin && z < maxZ + margin`.
    pub fn is_within_margin(&self, x: f64, z: f64, margin: f64) -> bool {
        let b = self.bounds();
        x >= b.min_x - margin && x < b.max_x + margin && z >= b.min_z - margin && z < b.max_z + margin
    }

    /// `WorldBorder.isWithinBounds(double, double)` (`WorldBorder`): zero margin.
    pub fn is_within_xz(&self, x: f64, z: f64) -> bool {
        self.is_within_margin(x, z, 0.0)
    }

    /// `WorldBorder.isWithinBounds(BlockPos)` (`WorldBorder`): the block's integer X and Z,
    /// so a block is inside when its min corner is, `minX <= x < maxX` on the block coordinate.
    pub fn is_within(&self, pos: BlockPos) -> bool {
        self.is_within_xz(pos.x as f64, pos.z as f64)
    }

    /// `WorldBorder.isWithinBounds(ChunkPos)` (`WorldBorder`): the chunk's first and last block
    /// columns (`ChunkPos.getMinBlockX` = `x << 4`, `getMaxBlockX` = min + 15) must both be inside.
    pub fn is_within_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        let (min_x, min_z) = (chunk_x << 4, chunk_z << 4);
        self.is_within_xz(min_x as f64, min_z as f64)
            && self.is_within_xz(min_x.wrapping_add(15) as f64, min_z.wrapping_add(15) as f64)
    }

    /// `WorldBorder.isWithinBounds(AABB)` (`WorldBorder`): the box's min corner and its max corner
    /// pulled in by [`CLAMP_EPSILON`] must both be inside.
    pub fn is_within_aabb(&self, min_x: f64, min_z: f64, max_x: f64, max_z: f64) -> bool {
        self.is_within_xz(min_x, min_z) && self.is_within_xz(max_x - CLAMP_EPSILON, max_z - CLAMP_EPSILON)
    }

    /// `WorldBorder.getDistanceToBorder(double, double)` (`WorldBorder`): the smallest distance to the
    /// four walls, positive inside and negative outside.
    pub fn distance_to(&self, x: f64, z: f64) -> f64 {
        let b = self.bounds();
        let from_north = z - b.min_z;
        let from_south = b.max_z - z;
        let from_west = x - b.min_x;
        let from_east = b.max_x - x;
        from_west.min(from_east).min(from_north).min(from_south)
    }

    /// `WorldBorder.isInsideCloseToBorder(source, boundingBox)` (`WorldBorder`) for a source at
    /// `(x, z)` with a box of `box_x_size` × `box_z_size`: the source is within twice the box's larger
    /// half-extent of a wall, and inside the wall grown by that extent.
    pub fn is_inside_close_to_border(&self, x: f64, z: f64, box_x_size: f64, box_z_size: f64) -> bool {
        self.bounds().is_inside_close_to_border(x, z, box_x_size, box_z_size)
    }

    /// `WorldBorder.clampVec3ToBound(double, double, double)` (`WorldBorder`), X and Z only:
    /// `Mth.clamp` into the walls, the max edge pulled in by [`CLAMP_EPSILON`]. The Y is not part of the border.
    pub fn clamp_xz_to_bounds(&self, x: f64, z: f64) -> (f64, f64) {
        self.bounds().clamp_xz(x, z)
    }

    /// `WorldBorder.clampToBounds(double, double, double)` (`WorldBorder`):
    /// `BlockPos.containing(clampVec3ToBound(x, y, z))`, each coordinate floored. The Y is passed through;
    /// vertical clamping is a `DimensionType` concern.
    pub fn clamp_to_bounds(&self, x: f64, y: f64, z: f64) -> BlockPos {
        let (cx, cz) = self.clamp_xz_to_bounds(x, z);
        BlockPos::new(cx.floor() as i32, y.floor() as i32, cz.floor() as i32)
    }

    /// Checked [`Self::clamp_xz_to_bounds`]: `Err` with the inverted range when
    /// a wall pair is narrower than [`CLAMP_EPSILON`] (the domain vanilla's
    /// `Math.clamp` rejects with `IllegalArgumentException`). Identical to the
    /// runtime clamp on every valid range. The runtime [`Self::clamp_xz_to_bounds`]
    /// keeps the total Mth fallback for server callers; this is for callers
    /// (the parity probe) that must report the invalid domain instead.
    pub fn clamp_xz_checked(&self, x: f64, z: f64) -> Result<(f64, f64), InvertedClampRange> {
        self.bounds().clamp_xz_checked(x, z)
    }

    /// Checked [`Self::clamp_to_bounds`]; see [`Self::clamp_xz_checked`].
    pub fn clamp_to_bounds_checked(&self, x: f64, y: f64, z: f64) -> Result<BlockPos, InvertedClampRange> {
        let (cx, cz) = self.clamp_xz_checked(x, z)?;
        Ok(BlockPos::new(cx.floor() as i32, y.floor() as i32, cz.floor() as i32))
    }

    /// The footprint of `getCollisionShape()` (`WorldBorder`, `StaticBorderExtent.updateBox`,
    /// `MovingBorderExtent.getCollisionShape`): the walls' cells, `floor(min)` to `ceil(max)`. Everything
    /// outside this box is solid, as a `Shapes.join(INFINITY, box, ONLY_FIRST)`.
    pub fn collision_box(&self) -> (f64, f64, f64, f64) {
        self.bounds().collision_footprint()
    }

    /// Whether `(x, z)` lies in the collision shape: outside [`Self::collision_box`] (`AABB.contains` is
    /// half-open, `>=` min and `<` max).
    pub fn collides_xz(&self, x: f64, z: f64) -> bool {
        let (x0, z0, x1, z1) = self.collision_box();
        !(x >= x0 && x < x1 && z >= z0 && z < z1)
    }

    /// Border damage for a player standing at `(x, z)`, the `LivingEntity.baseTick` branch (`LivingEntity`):
    /// a player whose box is not within the border takes `max(1, floor(-dist * damagePerBlock))` where
    /// `dist = getDistanceToBorder + safeZone`, once `dist < 0` and `damagePerBlock > 0`. The box is the player's
    /// 0.6-wide footprint (`Player` bounding box, half width 0.3).
    pub fn player_outside_damage(&self, x: f64, z: f64) -> Option<i32> {
        const PLAYER_HALF_WIDTH: f64 = 0.3;
        if self.is_within_aabb(x - PLAYER_HALF_WIDTH, z - PLAYER_HALF_WIDTH, x + PLAYER_HALF_WIDTH, z + PLAYER_HALF_WIDTH) {
            return None;
        }
        let dist = self.distance_to(x, z) + self.safe_zone;
        if dist < 0.0 && self.damage_per_block > 0.0 {
            // `Mth.floor` (Java `(int)` cast with the floor fix-up), then `Math.max(1, …)`.
            Some(1.max((-dist * self.damage_per_block).floor() as i32))
        } else {
            None
        }
    }

    /// `WorldBorder.tick` (`WorldBorder`): one step of the live extent.
    pub fn tick(&mut self) {
        if !self.moving {
            return;
        }
        // `MovingBorderExtent.update` (`WorldBorder`): `lerpProgress--`, then the size is recomputed,
        // and the extent turns static once `lerpProgress <= 0`.
        if self.lerp_ticks_left == 0 {
            self.finish_lerp();
            return;
        }
        self.lerp_ticks_left -= 1;
        self.previous_size = self.size;
        if self.lerp_ticks_left == 0 {
            self.finish_lerp();
        } else {
            self.size = self.calculate_size();
        }
    }

    /// `MovingBorderExtent.calculateSize` (`WorldBorder`): `lerp(progress, from, to)` below full progress.
    fn calculate_size(&self) -> f64 {
        let progress = (self.lerp_ticks_total - self.lerp_ticks_left) as f64 / self.lerp_ticks_total as f64;
        if progress < 1.0 {
            self.lerp_from + progress * (self.lerp_target - self.lerp_from)
        } else {
            self.lerp_target
        }
    }

    /// `MovingBorderExtent.update` returning `new StaticBorderExtent(to)` (`WorldBorder`).
    fn finish_lerp(&mut self) {
        self.previous_size = self.size;
        self.size = self.lerp_target;
        self.moving = false;
        self.lerp_ticks_left = 0;
        self.lerp_ticks_total = 0;
    }

    /// Full-state packet for join / resync (`ClientboundInitializeBorderPacket`, `WorldBorder` ctor fields
    /// `ClientboundInitializeBorderPacket`).
    pub fn initialize_packet(&self) -> cbui::InitializeBorder {
        cbui::InitializeBorder {
            new_center_x: self.center_x,
            new_center_z: self.center_z,
            old_size: self.size,
            new_size: self.lerp_target,
            lerp_time: self.lerp_time(),
            new_absolute_max_size: self.absolute_max_size,
            warning_blocks: self.warn_blocks,
            warning_time: self.warn_ticks,
        }
    }

    /// `WorldBorder.setCenter` (WorldBorder). The caller sends `SetBorderCenter`.
    pub fn set_center(&mut self, x: f64, z: f64) {
        self.center_x = x;
        self.center_z = z;
    }

    /// `WorldBorder.setSize` (WorldBorder): a static extent, so a running lerp stops.
    /// The caller sends `SetBorderSize`.
    pub fn set_size(&mut self, size: f64) {
        self.size = size;
        self.previous_size = size;
        self.lerp_from = size;
        self.lerp_target = size;
        self.moving = false;
        self.lerp_ticks_left = 0;
        self.lerp_ticks_total = 0;
    }

    /// `WorldBorder.lerpSizeBetween` (WorldBorder): `from == to` is static at `to`; otherwise a
    /// `MovingBorderExtent`. Its size starts at `from`, or at `to` for a zero-tick lerp, whose progress
    /// `0/0` reads as complete; it turns static on its first tick. The caller sends `SetBorderLerpSize`.
    pub fn lerp_size_between(&mut self, from: f64, to: f64, ticks: u64) {
        if from == to {
            self.set_size(to);
            return;
        }
        let size = if ticks == 0 { to } else { from };
        self.moving = true;
        self.lerp_from = from;
        self.lerp_target = to;
        self.lerp_ticks_total = ticks;
        self.lerp_ticks_left = ticks;
        self.size = size;
        self.previous_size = size;
    }

    /// The plugin `move_world_border` path (`BorderSpec` move, seconds turned into `ticks` by the caller): the
    /// same split as `/worldborder set` (`WorldBorderCommand.setSize`, `WorldBorderCommand`): `ticks > 0`
    /// lerps via `lerp_size_between`, `ticks == 0` is an immediate `setSize`. The caller sends the lerp packet
    /// (`ticks > 0`) or the size packet, exactly as `worldborder_cmds::set_size` does.
    pub fn move_size(&mut self, target: f64, ticks: u64) {
        let from = self.size;
        if ticks > 0 {
            self.lerp_size_between(from, target, ticks);
        } else {
            self.set_size(target);
        }
    }

    /// `ClientboundSetBorderLerpSizePacket(border)`: the size now, the lerp target and the remaining
    /// lerp time in ticks on the 1.21.11+ wire protocol.
    pub fn lerp_packet(&self) -> cbui::SetBorderLerpSize {
        cbui::SetBorderLerpSize { old_size: self.size, new_size: self.lerp_target, lerp_time: self.lerp_time() }
    }

    /// `ClientboundSetBorderSizePacket(border)`.
    pub fn size_packet(&self) -> cbui::SetBorderSize {
        cbui::SetBorderSize { size: self.size }
    }

    /// `ClientboundSetBorderCenterPacket(border)`.
    pub fn center_packet(&self) -> cbui::SetBorderCenter {
        cbui::SetBorderCenter { new_center_x: self.center_x, new_center_z: self.center_z }
    }

    /// `ClientboundSetBorderWarningDelayPacket(border)`: the raw `getWarningTime()` value.
    pub fn warning_delay_packet(&self) -> cbui::SetBorderWarningDelay {
        cbui::SetBorderWarningDelay { warning_delay: self.warn_ticks }
    }

    /// `ClientboundSetBorderWarningDistancePacket(border)`.
    pub fn warning_distance_packet(&self) -> cbui::SetBorderWarningDistance {
        cbui::SetBorderWarningDistance { warning_blocks: self.warn_blocks }
    }
}

#[cfg(test)]
mod tests {
    use super::WorldBorderState;

    /// `WorldBorder.lerpSizeBetween` and the 1.21.11+ border packets both keep the lerp
    /// duration in ticks; translation to milliseconds for older clients is a Via concern.
    #[test]
    fn move_size_lerp_packet_reports_ticks() {
        let mut b = WorldBorderState { size: 100.0, lerp_target: 100.0, previous_size: 100.0, ..Default::default() };
        b.move_size(50.0, 40);
        let p = b.lerp_packet();
        assert_eq!((p.old_size, p.new_size, p.lerp_time), (100.0, 50.0, 40));
        assert_eq!(b.initialize_packet().lerp_time, 40);
        assert_eq!(b.lerp_time(), 40, "the simulation itself stays in ticks");
        for _ in 0..40 {
            b.tick();
        }
        assert_eq!(b.size, 50.0);
        assert_eq!(b.lerp_ticks_left, 0);

        let mut slow = WorldBorderState { size: 1_000.0, lerp_target: 1_000.0, previous_size: 1_000.0, ..Default::default() };
        slow.move_size(100.0, 12_000);
        assert_eq!(slow.lerp_packet().lerp_time, 12_000);
        assert_eq!(slow.initialize_packet().lerp_time, 12_000);
        assert_eq!(slow.lerp_time(), 12_000, "the simulation itself stays in ticks");
    }

    /// Checked clamp edge: a border narrower than the epsilon margin inverts
    /// the `[min, max - CLAMP_EPSILON]` range — vanilla's `Math.clamp` throws
    /// there. The checked form rejects it with the offending bounds; the
    /// runtime clamp stays total (min-first fallback) and never panics.
    #[test]
    fn checked_clamp_rejects_epsilon_inverted_range() {
        use super::{clamp_checked, InvertedClampRange, CLAMP_EPSILON};
        let err = clamp_checked(1000.0, 1000.0, 1000.0 - CLAMP_EPSILON).unwrap_err();
        assert_eq!(
            err,
            InvertedClampRange { min: 1000.0, max: 1000.0 - CLAMP_EPSILON }
        );
        // A single-point range is valid and absorbs every value.
        assert_eq!(clamp_checked(5.0, 5.0, 5.0), Ok(5.0));
        assert_eq!(clamp_checked(9.0, 5.0, 5.0), Ok(5.0));
        // NaN bounds never invert (Java comparison semantics); no panic.
        assert!(clamp_checked(1.0, f64::NAN, 2.0).is_ok());
        assert!(clamp_checked(1.0, 0.0, f64::NAN).is_ok());

        // Zero-size border at (1000, 1000): walls coincide, max edge pulled in.
        let mut b = WorldBorderState {
            center_x: 1000.0,
            center_z: 1000.0,
            ..Default::default()
        };
        b.set_size(0.0);
        assert_eq!(
            b.clamp_xz_checked(1000.0, 1000.0),
            Err(InvertedClampRange { min: 1000.0, max: 1000.0 - CLAMP_EPSILON })
        );
        assert!(b.clamp_to_bounds_checked(1000.0, 64.0, 1000.0).is_err());
        // Runtime fallback: v >= min and v > max - eps, so the pulled-in max wins.
        assert_eq!(
            b.clamp_xz_to_bounds(1000.0, 1000.0),
            (1000.0 - CLAMP_EPSILON, 1000.0 - CLAMP_EPSILON)
        );
        assert_eq!(b.clamp_to_bounds(1000.0, 64.0, 1000.0), mc_data::math::BlockPos::new(999, 64, 999));

        // Valid ranges: checked and runtime clamps agree exactly.
        let mut wide = WorldBorderState {
            center_x: 0.0,
            center_z: 0.0,
            ..Default::default()
        };
        wide.set_size(100.0);
        assert_eq!(wide.clamp_xz_checked(1000.0, -1000.0), Ok(wide.clamp_xz_to_bounds(1000.0, -1000.0)));
    }

    /// A zero-tick move is immediate: the size reaches the target at once and the size packet carries it.
    /// (The plugin path used to leave `size` unchanged here, so the wall never moved.)
    #[test]
    fn move_size_zero_ticks_is_immediate() {
        let mut b = WorldBorderState { size: 100.0, lerp_target: 100.0, previous_size: 100.0, ..Default::default() };
        b.move_size(50.0, 0);
        assert_eq!(b.size_packet().size, 50.0);
        assert_eq!(b.lerp_ticks_left, 0);
        b.tick();
        assert_eq!(b.size, 50.0);
    }
}
