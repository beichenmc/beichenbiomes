//! The weather cycle — `ServerLevel.advanceWeatherCycle` + `WeatherData`
//! (`ServerLevel`, `world/level/saveddata/WeatherData`).
//!
//! The five persisted fields live in [`crate::state::WeatherData`]; this
//! module is the pure state machine, so it is testable without a level:
//!
//! ```text
//! clearWeatherTime > 0 → decrement, force raining/thundering off, and pin
//!                        the other timers to 0-or-1 (so the toggle fires
//!                        the tick after the clear ends)
//! else: thunderTime > 0 → decrement; at 0 flip `thundering`
//!       thundering     → thunderTime = THUNDER_DURATION.sample(random)
//!       otherwise      → thunderTime = THUNDER_DELAY.sample(random)
//!       (the same shape for rainTime with RAIN_*)
//! ```
//!
//! Every `sample` is one `Mth.randomBetweenInclusive` draw on the LEVEL's
//! random (`Level.random` — [`crate::random::GameRng`] here), which is why the
//! order matters: thunder is sampled before rain, exactly as vanilla writes
//! it.

use mc_data::math::{BlockPos, ChunkPos};

use crate::state::WeatherData;

/// `ServerLevel.RAIN_DELAY` = `UniformInt.of(12000, 180000)`
/// (`ServerLevel`).
pub const RAIN_DELAY: (i32, i32) = (12000, 180000);
/// `ServerLevel.RAIN_DURATION` = `UniformInt.of(12000, 24000)`.
pub const RAIN_DURATION: (i32, i32) = (12000, 24000);
/// `ServerLevel.THUNDER_DELAY` = `UniformInt.of(12000, 180000)`.
pub const THUNDER_DELAY: (i32, i32) = (12000, 180000);
/// `ServerLevel.THUNDER_DURATION` = `UniformInt.of(3600, 15600)`.
pub const THUNDER_DURATION: (i32, i32) = (3600, 15600);

/// `Mth.randomBetweenInclusive(random, minInclusive, maxInclusive)`
/// (`Mth`): `min + nextInt(max - min + 1)` — ONE draw.
#[inline]
fn sample(range: (i32, i32), next_int_bound: &mut dyn FnMut(i32) -> i32) -> i32 {
    let (min, max) = range;
    min + next_int_bound(max - min + 1)
}

/// The pure `advanceWeatherCycle` body with `advance_weather` ON
/// (`ServerLevel`). Returns the updated data; the caller keeps it
/// and then eases the rain/thunder levels.
pub fn advance(data: &mut WeatherData, next_int_bound: &mut dyn FnMut(i32) -> i32) {
    let mut clear_weather_time = data.clear_weather_time;
    let mut thunder_time = data.thunder_time;
    let mut rain_time = data.rain_time;
    let mut thundering = data.thundering;
    let mut raining = data.raining;
    if clear_weather_time > 0 {
        clear_weather_time -= 1;
        // The 0-or-1 pin: the toggle fires on the very next tick once the
        // clear window closes, instead of sampling a whole new delay.
        thunder_time = if thundering { 0 } else { 1 };
        rain_time = if raining { 0 } else { 1 };
        thundering = false;
        raining = false;
    } else {
        // Thunder first: vanilla samples thunder before rain, and the two
        // draws share `this.random`.
        if thunder_time > 0 {
            thunder_time -= 1;
            if thunder_time == 0 {
                thundering = !thundering;
            }
        } else if thundering {
            thunder_time = sample(THUNDER_DURATION, next_int_bound);
        } else {
            thunder_time = sample(THUNDER_DELAY, next_int_bound);
        }
        if rain_time > 0 {
            rain_time -= 1;
            if rain_time == 0 {
                raining = !raining;
            }
        } else if raining {
            rain_time = sample(RAIN_DURATION, next_int_bound);
        } else {
            rain_time = sample(RAIN_DELAY, next_int_bound);
        }
    }
    data.clear_weather_time = clear_weather_time;
    data.thunder_time = thunder_time;
    data.rain_time = rain_time;
    data.thundering = thundering;
    data.raining = raining;
}

/// The level-lerp half of `advanceWeatherCycle` (`ServerLevel`):
/// `oThunderLevel = thunderLevel`, step ±0.01, clamp to [0,1]; then the same
/// for rain. Returns `(oRain, rain, oThunder, thunder)` so the caller can
/// compare for the packet.
pub fn ease(
    rain_level: &mut f32,
    o_rain_level: &mut f32,
    thunder_level: &mut f32,
    o_thunder_level: &mut f32,
    data: &WeatherData,
) {
    *o_thunder_level = *thunder_level;
    *thunder_level += if data.thundering { 0.01 } else { -0.01 };
    *thunder_level = thunder_level.clamp(0.0, 1.0);
    *o_rain_level = *rain_level;
    *rain_level += if data.raining { 0.01 } else { -0.01 };
    *rain_level = rain_level.clamp(0.0, 1.0);
}

/// `ServerLevel.resetWeatherCycle` (`ServerLevel`): the wake-up
/// path clears the rain and thunder timers and flags. It draws nothing and
/// leaves `clearWeatherTime` alone; the caller runs it only while
/// `ADVANCE_WEATHER` is on and it is raining (`ServerLevel`).
pub fn reset_weather_cycle(data: &mut WeatherData) {
    data.rain_time = 0;
    data.raining = false;
    data.thunder_time = 0;
    data.thundering = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field beside the five modeled ones (a newer build's) survives a
    /// save; the modeled fields take the live values.
    #[test]
    fn saving_preserves_unmodeled_weather_fields() {
        let dir = std::env::temp_dir().join(format!("beichen-weather-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(saved_data_path(&dir).parent().unwrap()).unwrap();
        let mut existing = to_nbt(&WeatherData::default());
        existing.put_str("dp_future_field", "keep");
        let mut root = mc_nbt::Compound::default();
        root.insert("data", mc_nbt::Tag::Compound(existing));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        let mut raw0 = Vec::new();
        mc_nbt::write_named("", &root, &mut raw0).unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        use std::io::Write as _;
        gz.write_all(&raw0).unwrap();
        std::fs::write(saved_data_path(&dir), gz.finish().unwrap()).unwrap();

        let live = WeatherData { rain_time: 1234, raining: true, ..Default::default() };
        save(&dir, &live).unwrap();
        crate::fswriter::drain();

        let bytes = std::fs::read(saved_data_path(&dir)).unwrap();
        let raw = crate::state::decompress_gzip(&bytes).unwrap();
        let (_n, root) = mc_nbt::read_named(&raw).unwrap();
        let data = root.get_compound("data").unwrap();
        assert_eq!(data.get_str("dp_future_field"), Some("keep"), "the unknown field rides the save");
        assert_eq!(data.get_int("rain_time"), Some(1234), "the modeled field takes the live value");
        assert_eq!(load(&dir), live);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `nextInt(bound)` over a small LCG — the same call shape
    /// `LegacyRandomSource::next_int_bound` provides.
    struct Lcg(u64);
    impl Lcg {
        fn next_int_bound(&mut self, bound: i32) -> i32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as i32).rem_euclid(bound.max(1))
        }
    }

    /// A clear window forces the rain/thunder off and pins the timers.
    #[test]
    fn a_clear_window_pins_the_timers_to_0_or_1() {
        let mut d = WeatherData {
            clear_weather_time: 3,
            rain_time: 500,
            thunder_time: 900,
            raining: true,
            thundering: true,
        };
        let mut r = Lcg(1);
        advance(&mut d, &mut |b| r.next_int_bound(b));
        assert_eq!(d.clear_weather_time, 2);
        assert!(!d.raining, "a clear window stops the rain");
        assert!(!d.thundering, "and the thunder");
        assert_eq!(d.rain_time, 0, "a raining world pins rainTime to 0");
        assert_eq!(d.thunder_time, 0, "a thundering world pins thunderTime to 0");
        // A non-raining world pins to 1 (the toggle fires next tick).
        let mut d2 = WeatherData {
            clear_weather_time: 1,
            raining: false,
            thundering: false,
            ..Default::default()
        };
        advance(&mut d2, &mut |b| r.next_int_bound(b));
        assert_eq!(d2.rain_time, 1);
        assert_eq!(d2.thunder_time, 1);
        assert_eq!(d2.clear_weather_time, 0);
    }

    /// A timer reaching 0 flips the flag and the next tick samples a duration
    /// from the right range.
    #[test]
    fn a_timer_flip_samples_a_duration() {
        let mut d = WeatherData {
            rain_time: 1,
            raining: false,
            ..Default::default()
        };
        let mut r = Lcg(2);
        advance(&mut d, &mut |b| r.next_int_bound(b));
        assert!(d.raining, "the timer's last tick starts the rain");
        // Next tick: raining with rainTime == 0 → RAIN_DURATION sample.
        advance(&mut d, &mut |b| r.next_int_bound(b));
        assert!(
            (RAIN_DURATION.0..=RAIN_DURATION.1).contains(&d.rain_time),
            "a new rain lasts RAIN_DURATION (got {})",
            d.rain_time
        );
    }

    /// The samples land inside their documented ranges: 20000 clear ticks
    /// must stay within RAIN_DELAY/RAIN_DURATION.
    #[test]
    fn every_sampled_duration_is_inside_its_range() {
        let mut r = Lcg(3);
        for _ in 0..2000 {
            let mut d = WeatherData::default();
            advance(&mut d, &mut |b| r.next_int_bound(b));
            assert!((RAIN_DELAY.0..=RAIN_DELAY.1).contains(&d.rain_time));
            assert!((THUNDER_DELAY.0..=THUNDER_DELAY.1).contains(&d.thunder_time));
        }
        let mut d = WeatherData {
            raining: true,
            thundering: true,
            ..Default::default()
        };
        for _ in 0..2000 {
            advance(&mut d, &mut |b| r.next_int_bound(b));
            if d.raining {
                assert!((RAIN_DURATION.0..=RAIN_DURATION.1).contains(&d.rain_time));
            }
            if d.thundering {
                assert!((THUNDER_DURATION.0..=THUNDER_DURATION.1).contains(&d.thunder_time));
            }
        }
    }

    /// The fade: 0.01 per tick, clamped, and `o*` keeps the previous value.
    #[test]
    fn the_levels_ease_001_per_tick_and_clamp() {
        let mut rain = 0.0;
        let mut o_rain = 0.0;
        let mut thunder = 0.0;
        let mut o_thunder = 0.0;
        let raining = WeatherData { raining: true, ..Default::default() };
        ease(&mut rain, &mut o_rain, &mut thunder, &mut o_thunder, &raining);
        assert!((rain - 0.01).abs() < 1e-6);
        assert_eq!(o_rain, 0.0);
        // 200 ticks reaches the cap and stays there.
        for _ in 0..200 {
            ease(&mut rain, &mut o_rain, &mut thunder, &mut o_thunder, &raining);
        }
        assert_eq!(rain, 1.0, "the rain level saturates at 1");
        assert_eq!(thunder, 0.0, "thunder stays down when only the rain is on");
        // And a clear world eases back to 0.
        let clear = WeatherData::default();
        for _ in 0..200 {
            ease(&mut rain, &mut o_rain, &mut thunder, &mut o_thunder, &clear);
        }
        assert_eq!(rain, 0.0);
    }

    /// The wake-up reset gives a full clear window and stops everything.
    #[test]
    fn the_wake_up_reset_clears_rain_and_thunder_and_draws_nothing() {
        let mut d = WeatherData {
            raining: true,
            thundering: true,
            rain_time: 999,
            thunder_time: 999,
            clear_weather_time: 0,
        };
        reset_weather_cycle(&mut d);
        assert!(!d.raining);
        assert!(!d.thundering);
        assert_eq!(d.rain_time, 0);
        assert_eq!(d.thunder_time, 0);
        assert_eq!(d.clear_weather_time, 0, "resetWeatherCycle never touches clearWeatherTime");
    }
}

// ---------------------------------------------------------------------------
// Per-position precipitation (`Level.isRainingAt` / `Biome.getPrecipitationAt`)
// ---------------------------------------------------------------------------

/// `Biome.Precipitation` (`Biome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precipitation {
    None,
    Rain,
    Snow,
}

/// `Level.precipitationAt` (`Level`):
///
/// ```java
/// if (!isRaining()) return NONE;
/// if (!canSeeSky(pos)) return NONE;
/// if (!biome.hasPrecipitation()) return NONE;
/// return biome.getPrecipitationAt(pos, seaLevel);   // RAIN or SNOW
/// ```
///
/// `isRainingAt` is the `== RAIN` case. The biome lookups come
/// from the world's climate table (`has_precipitation` + `cold_enough_to_snow`
/// with the same `TEMPERATURE_NOISE` the snow layer uses), so rain and snow
/// agree with the snow-layer placement the feature pass already uses.
/// `Level.precipitationAt` (`Level`) against a bare `&World`, requiring no
/// [`crate::access::LevelAccess`] or player-probe context.
pub fn precipitation_at_world(
    world: &crate::state::World,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> Precipitation {
    if !raining {
        return Precipitation::None;
    }
    // `canSeeSky(pos)` is `getBrightness(LightLayer.SKY, pos) >= 15`
    // (`BlockAndLightGetter`) — the SKY LIGHT at the cell, NOT a
    // heightmap comparison. That is what lets the block just under the
    // heightmap's first air cell (a cauldron, a snow layer) count as exposed.
    if crate::blocks::misc::sky_light_of(world, pos) < 15 {
        return Precipitation::None;
    }
    // `Level.precipitationAt` (`Level`): a column whose
    // MOTION_BLOCKING top is ABOVE this cell has something over it.
    if let Some(top) = motion_blocking_height(world, pos) {
        if top > pos.y {
            return Precipitation::None;
        }
    }
    // `biome.getPrecipitationAt(pos, seaLevel)`.
    let Some(biome) = world.biome_at(pos) else {
        return Precipitation::None;
    };
    biome_precipitation_for(biome, pos, sea_level)
}

/// `Level.isRainingAt(pos)` (`Level`) against a bare `&World` — the `== RAIN` arm.
#[inline]
pub fn is_raining_at_world(
    world: &crate::state::World,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> bool {
    precipitation_at_world(world, raining, pos, sea_level) == Precipitation::Rain
}

pub fn precipitation_at(
    server: &dyn crate::access::LevelAccess,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> Precipitation {
    precipitation_at_world(server.world(), raining, pos, sea_level)
}



/// `Biome.getPrecipitationAt(pos, seaLevel)` (`Biome`):
///
/// ```java
/// if (!this.hasPrecipitation()) return NONE;
/// return this.coldEnoughToSnow(pos, seaLevel) ? SNOW : RAIN;
/// ```
///
/// This is the BIOME half only — no `isRaining`, no `canSeeSky`, no heightmap.
/// `ServerLevel.tickPrecipitation` calls this directly for the cauldron arm
/// and `Biome.shouldSnow` calls it too. Routing those
/// through [`precipitation_at`] instead would add the Level gates: the
/// heightmap term makes `precipitation_at` return NONE for the very cell
/// `tickPrecipitation` feeds it (`topPos.below()`, whose MOTION_BLOCKING top
/// is itself + 1), so cauldrons could never fill.
pub fn biome_precipitation_at(
    server: &dyn crate::access::LevelAccess,
    pos: BlockPos,
    sea_level: i32,
) -> Precipitation {
    let Some(biome) = server.world().biome_at(pos) else {
        return Precipitation::None;
    };
    biome_precipitation_for(biome, pos, sea_level)
}

/// `Biome.getPrecipitationAt(pos, seaLevel)` for the biome `biome` (a registry
/// id). A caller that already holds another cell's biome passes it here:
/// `ServerLevel.tickPrecipitation` reads the biome at `topPos` and uses it for
/// `belowPos` as well (`ServerLevel`).
pub fn biome_precipitation_for(biome: u16, pos: BlockPos, sea_level: i32) -> Precipitation {
    // The same static climate table the snow-layer feature pass reads
    // (`biome_climates()`), so rain and snow can never disagree.
    let Some(climate) = mc_worldgen::biome_source::biome_climates().get(biome as usize) else {
        return Precipitation::None;
    };
    if !climate.has_precipitation {
        return Precipitation::None;
    }
    if mc_worldgen::feature::climate::cold_enough_to_snow(biome, pos.x, pos.y, pos.z, sea_level) {
        Precipitation::Snow
    } else {
        Precipitation::Rain
    }
}

/// `Level.isRainingAt(pos)` (`Level`) — the `== RAIN` arm.
pub fn is_raining_at(
    server: &dyn crate::access::LevelAccess,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> bool {
    precipitation_at(server, raining, pos, sea_level) == Precipitation::Rain
}

// ---------------------------------------------------------------------------
// Saved data (`WeatherData.CODEC`, `saveddata/WeatherData`)
// ---------------------------------------------------------------------------

/// The `WeatherData` codec's field names, in the codec's order
/// (`WeatherData`): `clear_weather_time`, `rain_time`,
/// `thunder_time`, `raining`, `thundering`.
pub const WEATHER_FILE: &str = "weather";

/// The path vanilla's saved-data storage uses for a level:
/// `<world>/data/<namespace>/<name>.dat`. `weather` is SERVER-WIDE data
/// (`MinecraftServer` builds that store over `LevelResource.DATA`),
/// so it sits in the world root's `data/`, never under a dimension.
pub fn saved_data_path(world_dir: &std::path::Path) -> std::path::PathBuf {
    world_dir.join("data").join("minecraft").join(format!("{WEATHER_FILE}.dat"))
}

/// The codec's own compound: `clear_weather_time`, `rain_time`,
/// `thunder_time`, `raining`, `thundering`
/// (`WeatherData`, `WeatherData.CODEC`).
pub fn to_nbt(data: &WeatherData) -> mc_nbt::Compound {
    let mut root = mc_nbt::Compound::default();
    root.put_int("clear_weather_time", data.clear_weather_time);
    root.put_int("rain_time", data.rain_time);
    root.put_int("thunder_time", data.thunder_time);
    root.put_byte("raining", data.raining as i8);
    root.put_byte("thundering", data.thundering as i8);
    root
}

/// The on-disk root: `SavedDataStorage` wraps the codec output in
/// `{data: <codec>, DataVersion: <current>}` and `readTagFromDisk` parses
/// `tag.get("data")` (`SavedDataStorage`). Writing the fields at
/// the ROOT made vanilla see no `data` compound at all, so it dropped the
/// whole weather state and the world came back clear.
pub fn to_file_root(data: &WeatherData) -> mc_nbt::Compound {
    let mut root = mc_nbt::Compound::default();
    root.insert("data", mc_nbt::Tag::Compound(to_nbt(data)));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    root
}

/// Parse the codec's fields back. Missing keys keep the caller's current value
/// (`Codec.INT.fieldOf` is required in vanilla, so a partial file is one we
/// wrote before a field existed; keeping the default is the safe read).
pub fn from_nbt(root: &mc_nbt::Compound) -> WeatherData {
    let mut d = WeatherData::default();
    if let Some(v) = root.get_int("clear_weather_time") {
        d.clear_weather_time = v;
    }
    if let Some(v) = root.get_int("rain_time") {
        d.rain_time = v;
    }
    if let Some(v) = root.get_int("thunder_time") {
        d.thunder_time = v;
    }
    if let Some(v) = root.get_byte("raining") {
        d.raining = v != 0;
    }
    if let Some(v) = root.get_byte("thundering") {
        d.thundering = v != 0;
    }
    d
}

/// Read the level's weather saved data; the default on a fresh world.
pub fn load(world_dir: &std::path::Path) -> WeatherData {
    let path = saved_data_path(world_dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return WeatherData::default();
    };
    // Saved data is gzip'd like every other `.dat` (26.2
    // `NbtIo.writeCompressed`).
    let raw = match crate::state::decompress_gzip(&bytes) {
        Ok(r) => r,
        Err(_) => bytes,
    };
    let Ok((_name, root)) = mc_nbt::read_named(&raw) else {
        tracing::warn!("weather: {} undecodable; starting from the default weather", path.display());
        return WeatherData::default();
    };
    // Vanilla reads `tag.get("data")` (`SavedDataStorage.readTagFromDisk`); the
    // root-level fallback keeps a file this branch wrote before the wrapper
    // existed readable instead of resetting the weather to clear.
    if let Some(data) = root.get_compound("data") {
        return from_nbt(data);
    }
    from_nbt(&root)
}

/// Write the level's weather saved data (`NbtIo.writeCompressed`). Errors are
/// reported, never fatal: losing a rain timer must not stop the server.
/// Read-modify-write, like `level.dat`: fields beside the five modeled
/// ones (a newer build's) stay in the file verbatim instead of being
/// dropped by the first save after a load; an existing file that cannot
/// be read is warned about, since its unknown fields are then lost.
pub fn save(world_dir: &std::path::Path, data: &WeatherData) -> std::io::Result<()> {
    let path = saved_data_path(world_dir);
    let mut root = to_file_root(data);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let raw = match crate::state::decompress_gzip(&bytes) {
                Ok(r) => r,
                Err(_) => bytes,
            };
            match mc_nbt::read_named(&raw) {
                Ok((_name, existing)) => {
                    // The wrapped shape is canonical; a root-level file
                    // (written before the wrapper) carries the fields at
                    // its root, minus the wrapper's own `DataVersion`.
                    let base = existing.get_compound("data").cloned().unwrap_or_else(|| {
                        let mut fields = existing.clone();
                        fields.remove("DataVersion");
                        fields
                    });
                    if let Some(into) = root.get_compound_mut("data") {
                        for (k, v) in base.iter() {
                            if !into.contains_key(k) {
                                into.insert(k, v.clone());
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "weather: {} undecodable, unknown fields cannot be preserved: {e}",
                        path.display()
                    );
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!("weather: {} unreadable, unknown fields cannot be preserved: {e}", path.display());
        }
    }
    let mut raw = Vec::new();
    mc_nbt::write_named("", &root, &mut raw)
        .map_err(|e| std::io::Error::other(format!("weather nbt: {e:?}")))?;
    use std::io::Write as _;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw)?;
    let gz = enc.finish()?;
    crate::fswriter::write_file(path, gz, "weather");
    Ok(())
}

// ---------------------------------------------------------------------------
// `ServerLevel.tickPrecipitation` (`ServerLevel`)
// ---------------------------------------------------------------------------

/// `Biome.shouldFreeze(level, pos, checkNeighbors = true)` (`Biome`):
/// cold enough, inside build height, BLOCK light below 10, a plain water
/// source, and NOT fully surrounded by water (a lake freezes at the edges
/// first; a fully enclosed cell is left liquid).
pub fn should_freeze(server: &dyn crate::access::LevelAccess, biome: u16, pos: BlockPos, sea_level: i32) -> bool {
    if mc_worldgen::feature::climate::cold_enough_to_snow(biome, pos.x, pos.y, pos.z, sea_level) == false {
        return false;
    }
    // `warmEnoughToRain` → false, i.e. coldEnoughToSnow → true.
    // `Level.isInsideBuildHeight(y)` = `min_y <= y < max_y` (`Level`).
    if pos.y < server.min_y() || pos.y >= server.max_y() {
        return false;
    }
    if crate::blocks::misc::block_light_of(server.world(), pos) >= 10 {
        return false;
    }
    let state = server.get_block(pos);
    // `fluidState.is(Fluids.WATER) && blockState.getBlock() instanceof
    // LiquidBlock`. `FluidState.is(Fluid)` is an IDENTITY compare on the fluid
    // singleton (`TypedInstance.is(T)`), and `LiquidBlock.getFluidState` maps
    // LEVEL 0 to `fluids.getSource(false)` = `Fluids.WATER` while LEVEL 1..15
    // map to `Fluids.FLOWING_WATER` (`LiquidBlock`,
    // `WaterFluid.getSource`, `FlowingFluid.getFlowing`). So only the SOURCE
    // (`level=0`) answers true — a flowing cell never freezes.
    let phys = state.physics();
    if !(phys.has_fluid && phys.fluid_source && phys.fluid_type == crate::fluid::FluidKind::WATER.id())
        || !crate::fluid::is_liquid_block(state)
    {
        return false;
    }
    // `!checkNeighbors` is the only other caller; `tickPrecipitation` uses the
    // neighbour check.
    // `level.isWaterAt(pos)` — any water fluid (a waterlogged block counts).
    let is_water = |p: BlockPos| {
        let s = server.get_block(p);
        let ph = s.physics();
        ph.has_fluid && ph.fluid_type == crate::fluid::FluidKind::WATER.id()
    };
    !(is_water(BlockPos::new(pos.x - 1, pos.y, pos.z))
        && is_water(BlockPos::new(pos.x + 1, pos.y, pos.z))
        && is_water(BlockPos::new(pos.x, pos.y, pos.z - 1))
        && is_water(BlockPos::new(pos.x, pos.y, pos.z + 1)))
}

/// `Biome.shouldSnow(level, pos)` (`Biome`) for the biome `biome`:
/// `getPrecipitationAt(pos) == SNOW` (the biome half only, no `isRaining`, no
/// `canSeeSky`, no heightmap), inside build height, BLOCK light below 10, and
/// the cell is air or snow on a support that can hold a layer.
pub fn should_snow(server: &dyn crate::access::LevelAccess, biome: u16, pos: BlockPos, sea_level: i32) -> bool {
    if biome_precipitation_for(biome, pos, sea_level) != Precipitation::Snow {
        return false;
    }
    // `Level.isInsideBuildHeight(y)` = `min_y <= y < max_y` (`Level`).
    if pos.y < server.min_y() || pos.y >= server.max_y() {
        return false;
    }
    if crate::blocks::misc::block_light_of(server.world(), pos) >= 10 {
        return false;
    }
    let state = server.get_block(pos);
    let name = state.block().name();
    if !(state.is_air() || name == "minecraft:snow") {
        return false;
    }
    // `Blocks.SNOW.defaultBlockState().canSurvive(level, pos)`
    // (`SnowLayerBlock`): NOT in `#cannot_support_snow_layer`, then
    // either `#support_override_snow_layer` or a full collision face UP (or a
    // full 8-layer snow block below).
    snow_layer_can_survive(server, pos)
}

/// `SnowLayerBlock.canSurvive` (`SnowLayerBlock`) for a
/// single-layer `minecraft:snow` state — the body the worldgen feature pass
/// already uses (`mc_worldgen::feature::climate::snow_layer_can_survive`),
/// resolved against the live level instead of a `FeatureLevel`.
fn snow_layer_can_survive(server: &dyn crate::access::LevelAccess, pos: BlockPos) -> bool {
    let below = server.get_block(BlockPos::new(pos.x, pos.y - 1, pos.z));
    if below.block().is_in_tag("minecraft:cannot_support_snow_layer") {
        return false;
    }
    if below.block().is_in_tag("minecraft:support_override_snow_layer") {
        return true;
    }
    // `Block.isFaceFull(belowState.getCollisionShape(level, pos.below()),
    // Direction.UP)` — `sturdy`'s FULL face test; the moving piston's shape
    // is its block entity's.
    crate::blocks::sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), crate::blocks::dir::UP)
        || (below.block().name() == "minecraft:snow" && below.property("layers") == Some("8"))
}


/// `ServerLevel.tickPrecipitation(pos)` (`ServerLevel`).
///
/// ```java
/// topPos   = getHeightmapPos(MOTION_BLOCKING, pos);
/// belowPos = topPos.below();
/// biome    = getBiome(topPos);
/// if (biome.shouldFreeze(level, belowPos)) setBlockAndUpdate(belowPos, ICE);
/// if (isRaining()) {
///    maxHeight = MAX_SNOW_ACCUMULATION_HEIGHT;
///    if (maxHeight > 0 && biome.shouldSnow(level, topPos)) { accumulate to min(maxHeight, 8) }
///    precipitation = biome.getPrecipitationAt(belowPos, seaLevel);
///    if (precipitation != NONE) belowState.getBlock().handlePrecipitation(...)
/// }
/// ```
///
/// No randomness is drawn here — the caller's `nextInt(48)` and
/// `getBlockRandomPos` are the only draws, so this function must stay
/// draw-free to keep `Level.random` bit-exact.
pub fn tick_precipitation(server: &mut impl crate::access::LevelAccess, level_raining: bool, pos: BlockPos) {
    let sea_level = server.dimension_spec().sea_level;
    // Fetch the owning chunk ONCE to read both the MOTION_BLOCKING heightmap
    // and the block biome at `topPos` (eliminating a duplicate `ChunkMap` lookup
    // on every ~1,050/tick precipitation rolls).
    let Some((top_y, biome)) = ({
        let world = server.world();
        let cp = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
        world.chunk(cp).and_then(|lc| {
            let chunk = &lc.chunk;
            let top_y = chunk.heightmaps[mc_world::heightmap::HeightmapKind::MotionBlocking as usize]
                .first_available((pos.x & 15) as usize, (pos.z & 15) as usize);
            let idx = chunk.section_index(top_y)?;
            let biome = match chunk.sections.get(idx)?.as_ref() {
                Some(sec) => sec.biomes.get(
                    (pos.x & 15) as usize,
                    (top_y & 15) as usize,
                    (pos.z & 15) as usize,
                ),
                None => mc_world::biome_plains(),
            };
            Some((top_y, biome))
        })
    }) else {
        return;
    };
    let top = BlockPos::new(pos.x, top_y, pos.z);
    let below = BlockPos::new(top.x, top.y - 1, top.z);

    // --- the freeze arm (runs in every weather) ---
    if should_freeze(server, biome, below, sea_level) {
        server.set_block(below, ice(), crate::update::flags::UPDATE_ALL);
    }

    if !level_raining {
        return;
    }
    // --- snow accumulation ---
    let max_height = server.gamerule_int(crate::gamerules::rules::MAX_SNOW_ACCUMULATION_HEIGHT) as i32;
    if max_height > 0 && should_snow(server, biome, top, sea_level) {
        let state = server.get_block(top);
        if state.block().name() == "minecraft:snow" {
            // `SnowLayerBlock.LAYERS` is an int property with values 1..8, so
            // the value string is a single ASCII digit — format it on the
            // stack, no `format!` allocation per hit.
            let current = state
                .property("layers")
                .and_then(|l| if l.len() == 1 { l.as_bytes()[0].checked_sub(b'0') } else { None })
                .map(|d| d as i32)
                .unwrap_or(1);
            let cap = max_height.min(8);
            if current < cap {
                if let Some(new_state) = snow_with_layers(current + 1) {
                    server.set_block(top, new_state, crate::update::flags::UPDATE_ALL);
                }
            }
        } else {
            server.set_block(top, snow_state(), crate::update::flags::UPDATE_ALL);
        }
    }
    // --- `handlePrecipitation` on the block below ---
    // `biome.getPrecipitationAt(belowPos, seaLevel)` (`ServerLevel`):
    // the biome of `topPos`, not of `belowPos`; the Level gates stay out of it
    // (the heightmap term would be NONE for `topPos.below()`, so cauldrons could
    // never fill).
    let precip = biome_precipitation_for(biome, below, sea_level);
    if precip != Precipitation::None {
        crate::blocks::misc::handle_precipitation(server, below, precip == Precipitation::Snow);
    }
}

/// `Blocks.ICE.defaultBlockState()` — resolved once.
fn ice() -> mc_data::block::BlockState {
    static ICE: std::sync::LazyLock<mc_data::block::BlockState> = std::sync::LazyLock::new(|| {
        mc_data::block::Block::from_name("minecraft:ice")
            .map(|b| b.default_state())
            .unwrap_or(mc_data::block::BlockState::AIR)
    });
    *ICE
}

/// `Blocks.SNOW.defaultBlockState()` — resolved once.
fn snow_state() -> mc_data::block::BlockState {
    static SNOW: std::sync::LazyLock<mc_data::block::BlockState> = std::sync::LazyLock::new(|| {
        mc_data::block::Block::from_name("minecraft:snow")
            .map(|b| b.default_state())
            .unwrap_or(mc_data::block::BlockState::AIR)
    });
    *SNOW
}

/// The `MOTION_BLOCKING` first-air Y of `pos`'s column.
fn motion_blocking_height(world: &crate::state::World, pos: BlockPos) -> Option<i32> {
    let lc = world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))?;
    let hm = mc_world::heightmap::HeightmapKind::MotionBlocking as usize;
    Some(lc.chunk.heightmaps[hm].first_available((pos.x & 15) as usize, (pos.z & 15) as usize))
}

/// `snow` with an explicit `layers` value (`SnowLayerBlock.LAYERS`, 1..8).
/// The property values are single ASCII digits, so the lookup is a static
/// table — `layers.to_string()` here would allocate on every precipitation
/// hit (`ServerLevel`).
fn snow_with_layers(layers: i32) -> Option<mc_data::block::BlockState> {
    static LAYER_NAMES: [&str; 9] = ["0", "1", "2", "3", "4", "5", "6", "7", "8"];
    let name = *LAYER_NAMES.get(usize::try_from(layers).ok()?)?;
    let block = mc_data::block::Block::from_name("minecraft:snow")?;
    block.default_state().with_property("layers", name)
}
