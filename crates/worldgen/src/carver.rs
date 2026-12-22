//!  ports,
//! `CarvingMask`, and the 26.3 two-pass carve in
//! `NoiseBasedChunkGenerator.generateCarvers` / `applyCarvingMask`
//!
//! Pass one: every configured carver of every source chunk within 8 chunks only
//! marks a `CarvingMask` (`carveEllipsoid` → `CarverOutput.carve`); no block is
//! read or written. Pass two: `applyCarvingMask` walks the mask column by column,
//! top-down per contiguous run, skips `#minecraft:uncarvable` blocks (bedrock),
//! and replaces each remaining position with the aquifer substance (`null` keeps
//! the block). The 26.2 per-block `replaceable` list and the lava-level branch
//! are gone in 26.3.
//!
//! The carve pass runs on the SURFACE stage output.  Every block write goes
//! through `ProtoChunkSections::set_surface_block`, which updates both WG
//! heightmaps exactly like `ChunkAccess.setBlockState(..., false)`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use mc_random::{RandomSource, WorldgenRandom};
use rustc_hash::FxHasher;
use serde_json::Value;
use std::hash::{Hash, Hasher};

use crate::biome_source::BiomeSource;
use crate::chunk::{BiomePaletteCache, GenerationalMemo, ProtoChunkSections};
use crate::climate::Sampler;
use crate::mth;
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::surface_system::SurfaceSystem;

mod index;

// ---------------------------------------------------------------- providers
// `util/valueproviders/{FloatProvider,IntProvider}` + `heightproviders/HeightProvider`
// + `levelgen/VerticalAnchor`.  Only the variants the vanilla carver JSONs use
// are implemented.

#[derive(Clone, Copy)]
pub enum VerticalAnchor {
    /// `VerticalAnchor.Absolute`.
    Absolute(i32),
    /// `VerticalAnchor.AboveBottom`.
    AboveBottom(i32),
    /// `VerticalAnchor.BelowTop`.
    BelowTop(i32),
    /// `VerticalAnchor.RelativeToSeaLevel`.
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    /// `VerticalAnchor.resolveY` (for
    /// `seaLevel() + offset`).
    fn resolve(&self, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        match *self {
            Self::Absolute(y) => y,
            Self::AboveBottom(off) => min_gen_y + off,
            Self::BelowTop(off) => gen_depth - 1 + min_gen_y - off,
            Self::RelativeToSeaLevel(off) => sea_level + off,
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        for (key, wrap) in [
            ("absolute", Self::Absolute as fn(i32) -> Self),
            ("above_bottom", Self::AboveBottom),
            ("below_top", Self::BelowTop),
            ("relative_to_sea_level", Self::RelativeToSeaLevel),
        ] {
            if let Some(value) = v.get(key) {
                let Some(offset) = value.as_i64() else {
                    return Err(format!("vertical anchor `{key}`: expected an integer, got {value}"));
                };
                return Ok(wrap(offset as i32));
            }
        }
        Err(format!(
            "bad vertical anchor {v}: expected one of `absolute` / `above_bottom` / `below_top` \
             / `relative_to_sea_level` (`VerticalAnchor.CODEC`)"
        ))
    }
}

/// `FloatProvider`: a bare number decodes to
/// `ConstantFloat`; objects dispatch on `type`.
#[derive(Clone, Copy)]
pub enum FloatProvider {
    /// `ConstantFloat`.
    Constant(f32),
    /// `UniformFloat`: `randomBetween(min,max)`.
    Uniform { min: f32, max: f32 },
    /// `ClampedNormalFloat`: mean/deviation/
    /// [min,max]; used by some datapack carvers.
    ClampedNormal { mean: f32, deviation: f32, min: f32, max: f32 },
    /// `TrapezoidFloat`.
    Trapezoid { min: f32, max: f32, plateau: f32 },
}

impl FloatProvider {
    pub fn sample(&self, random: &mut WorldgenRandom) -> f32 {
        match *self {
            Self::Constant(v) => v,
            // `Mth.randomBetween`.
            Self::Uniform { min, max } => random.next_float() * (max - min) + min,
            Self::ClampedNormal { mean, deviation, min, max } => {
                // `ClampedNormalFloat.sample`.
                let value = mean + (random.next_float() * 2.0 - 1.0) * deviation;
                value.clamp(min, max)
            }
            Self::Trapezoid { min, max, plateau } => {
                // `TrapezoidFloat.sample`: the
                // first draw is scaled by `plateauEnd = range - plateauStart`,
                // the second by `plateauStart = (range - plateau) / 2`.
                let range = max - min;
                let plateau_start = (range - plateau) / 2.0;
                let plateau_end = range - plateau_start;
                min + random.next_float() * plateau_end + random.next_float() * plateau_start
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if v.is_null() {
            return Ok(Self::Constant(0.0));
        }
        if let Some(f) = v.as_f64() {
            return Ok(Self::Constant(f as f32));
        }
        Ok(match v["type"].as_str().unwrap_or("minecraft:constant") {
            "minecraft:constant" | "constant" => {
                Self::Constant(v["value"].as_f64().unwrap_or(0.0) as f32)
            }
            "minecraft:uniform" | "uniform" => Self::Uniform {
                min: number(v, "min_inclusive", "float_provider uniform")? as f32,
                max: number(v, "max_exclusive", "float_provider uniform")? as f32,
            },
            "minecraft:clamped_normal" | "clamped_normal" => Self::ClampedNormal {
                mean: number(v, "mean", "float_provider clamped_normal")? as f32,
                deviation: number(v, "deviation", "float_provider clamped_normal")? as f32,
                min: number(v, "min", "float_provider clamped_normal")? as f32,
                max: number(v, "max", "float_provider clamped_normal")? as f32,
            },
            "minecraft:trapezoid" | "trapezoid" => Self::Trapezoid {
                min: number(v, "min", "float_provider trapezoid")? as f32,
                max: number(v, "max", "float_provider trapezoid")? as f32,
                plateau: number(v, "plateau", "float_provider trapezoid")? as f32,
            },
            other => return Err(format!("unimplemented float_provider {other}")),
        })
    }
}

/// `IntProvider`: a bare number decodes to
/// `ConstantInt`; objects dispatch on `type`.
#[derive(Clone, Copy)]
pub enum IntProvider {
    /// `ConstantInt`.
    Constant(i32),
    /// `UniformInt`: `randomBetweenInclusive`.
    Uniform { min: i32, max: i32 },
    /// `VeryBiasedToBottomInt`.
    VeryBiasedToBottom { min: i32, max: i32 },
}

impl IntProvider {
    pub fn sample(&self, random: &mut WorldgenRandom) -> i32 {
        match *self {
            Self::Constant(v) => v,
            // `Mth.randomBetweenInclusive`.
            Self::Uniform { min, max } => random.next_int_bound(max - min + 1) + min,
            Self::VeryBiasedToBottom { min, max } => {
                // `VeryBiasedToBottomInt.sample`: min + nextInt(nextInt(nextInt(range) + 1) + 1).
                let a = random.next_int_bound(max - min + 1);
                let b = random.next_int_bound(a + 1);
                min + random.next_int_bound(b + 1)
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if let Some(c) = v.as_i64() {
            return Ok(Self::Constant(c as i32));
        }
        Ok(match v["type"].as_str().unwrap_or("") {
            "minecraft:constant" | "constant" => {
                Self::Constant(integer(v, "value", "int_provider constant")?)
            }
            "minecraft:uniform" | "uniform" => Self::Uniform {
                min: integer(v, "min_inclusive", "int_provider uniform")?,
                max: integer(v, "max_inclusive", "int_provider uniform")?,
            },
            "minecraft:very_biased_to_bottom" | "very_biased_to_bottom" => {
                Self::VeryBiasedToBottom {
                    min: integer(v, "min_inclusive", "int_provider very_biased_to_bottom")?,
                    max: integer(v, "max_inclusive", "int_provider very_biased_to_bottom")?,
                }
            }
            other => return Err(format!("unimplemented int_provider {other}")),
        })
    }
}

/// `HeightProvider`: a bare `VerticalAnchor`
/// decodes to `ConstantHeight`.
#[derive(Clone, Copy)]
pub enum HeightProvider {
    /// `ConstantHeight`.
    Constant(VerticalAnchor),
    /// `UniformHeight`.
    Uniform { min: VerticalAnchor, max: VerticalAnchor },
}

impl HeightProvider {
    pub fn sample(&self, random: &mut WorldgenRandom, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        match *self {
            Self::Constant(a) => a.resolve(min_gen_y, gen_depth, sea_level),
            Self::Uniform { min, max } => {
                let lo = min.resolve(min_gen_y, gen_depth, sea_level);
                let hi = max.resolve(min_gen_y, gen_depth, sea_level);
                if lo > hi {
                    lo
                } else {
                    // `Mth.randomBetweenInclusive`.
                    random.next_int_bound(hi - lo + 1) + lo
                }
            }
        }
    }

    fn parse(v: &Value) -> Result<Self, String> {
        if let Some(ty) = v["type"].as_str() {
            Ok(match ty {
                "minecraft:uniform" | "uniform" => Self::Uniform {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                },
                "minecraft:constant" | "constant" => {
                    Self::Constant(VerticalAnchor::parse(&v["value"])?)
                }
                other => return Err(format!("unimplemented height_provider {other}")),
            })
        } else {
            Ok(Self::Constant(VerticalAnchor::parse(v)?))
        }
    }
}

// ------------------------------------------------------------- configuration

/// `WorldGenerationContext`: the noise
/// band the carvers sample against (`NoiseBasedChunkGenerator.getMinY/getGenDepth`).
#[derive(Clone, Copy)]
pub struct WorldGenerationContext {
    pub min_gen_y: i32,
    pub gen_depth: i32,
    /// `WorldGenerationContext.seaLevel()`.
    pub sea_level: i32,
}

/// A 26.3 `worldgen/carver` document: `WorldCarver.DIRECT_CODEC` dispatches on
/// `type` and the carver's record fields sit flat beside it
/// (`CaveWorldCarver.MAP_CODEC`, `CanyonWorldCarver.MAP_CODEC`).
#[derive(Clone)]
pub struct ConfiguredCarver {
    pub probability: f32,
    pub y: HeightProvider,
    pub kind: CarverKind,
    /// Registry id (e.g. `minecraft:cave_extra_underground`) — trace/debug
    /// only; not part of the carver record.
    pub id: String,
}

#[derive(Clone)]
pub enum CarverKind {
    /// `CaveWorldCarver` (`type: minecraft:cave`; 26.3 also uses it for `nether_cave`).
    Cave(CaveCarver),
    /// `CanyonWorldCarver` (`type: minecraft:canyon`).
    Canyon(CanyonCarver),
}

/// `CaveWorldCarver`'s record fields.
#[derive(Clone)]
pub struct CaveCarver {
    pub count: IntProvider,
    pub thickness: FloatProvider,
    pub weird_thickness_bias: bool,
    pub room_vertical_radius_multiplier: FloatProvider,
    pub horizontal_radius_multiplier: FloatProvider,
    pub vertical_radius_multiplier: FloatProvider,
    /// Y scale of the first tunnel of each cave (`CaveWorldCarver.carve`).
    pub start_vertical_radius_multiplier: FloatProvider,
    pub floor_level: FloatProvider,
}

/// `CanyonWorldCarver`'s record fields.
#[derive(Clone)]
pub struct CanyonCarver {
    pub vertical_rotation: FloatProvider,
    pub shape: CanyonShape,
}

/// `CanyonWorldCarver.Shape`.
#[derive(Clone, Copy)]
pub struct CanyonShape {
    pub distance_factor: FloatProvider,
    pub thickness: FloatProvider,
    pub width_smoothness: i32,
    pub horizontal_radius_factor: FloatProvider,
    pub vertical_radius_default_factor: f32,
    pub vertical_radius_center_factor: f32,
    pub y_scale: FloatProvider,
}

/// A required numeric field of a carver document (`Codec.FLOAT`/`Codec.DOUBLE`
/// read them; vanilla's codecs have no default).
fn number(v: &Value, key: &str, context: &str) -> Result<f64, String> {
    v.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{context}: `{key}` must be a number, got {}", &v[key]))
}

/// A required integer field of a carver document (`Codec.INT`).
fn integer(v: &Value, key: &str, context: &str) -> Result<i32, String> {
    v.get(key)
        .and_then(Value::as_i64)
        .map(|n| n as i32)
        .ok_or_else(|| format!("{context}: `{key}` must be an integer, got {}", &v[key]))
}

fn float_provider(v: &Value, key: &str, context: &str) -> Result<FloatProvider, String> {
    FloatProvider::parse(&v[key]).map_err(|why| format!("{context} `{key}`: {why}"))
}

fn int_provider(v: &Value, key: &str, context: &str) -> Result<IntProvider, String> {
    IntProvider::parse(&v[key]).map_err(|why| format!("{context} `{key}`: {why}"))
}

/// Decode one flat 26.3 `worldgen/carver` document. A datapack document is
/// user data: a missing or malformed field is reported (`RegistryDataLoader`
/// rejects the element), never panicked.
pub fn parse_configured_carver(v: &Value) -> Result<ConfiguredCarver, String> {
    let ty_name = v["type"].as_str().unwrap_or("");
    let ctx = format!("carver {ty_name}");
    let probability = number(v, "probability", &ctx)? as f32;
    let y = HeightProvider::parse(&v["y"]).map_err(|why| format!("{ctx} `y`: {why}"))?;
    let kind = match ty_name {
        "minecraft:cave" | "cave" => CarverKind::Cave(CaveCarver {
            count: int_provider(v, "count", &ctx)?,
            thickness: float_provider(v, "thickness", &ctx)?,
            weird_thickness_bias: v["weird_thickness_bias"].as_bool().unwrap_or(false),
            room_vertical_radius_multiplier: float_provider(
                v,
                "room_vertical_radius_multiplier",
                &ctx,
            )?,
            horizontal_radius_multiplier: float_provider(
                v,
                "horizontal_radius_multiplier",
                &ctx,
            )?,
            vertical_radius_multiplier: float_provider(
                v,
                "vertical_radius_multiplier",
                &ctx,
            )?,
            start_vertical_radius_multiplier: if v["start_vertical_radius_multiplier"].is_null() {
                FloatProvider::Constant(1.0)
            } else {
                float_provider(v, "start_vertical_radius_multiplier", &ctx)?
            },
            floor_level: float_provider(v, "floor_level", &ctx)?,
        }),
        "minecraft:canyon" | "canyon" => {
            let shape = &v["shape"];
            let shape_ctx = format!("{ctx} `shape`");
            CarverKind::Canyon(CanyonCarver {
                vertical_rotation: float_provider(v, "vertical_rotation", &ctx)?,
                shape: CanyonShape {
                    distance_factor: float_provider(shape, "distance_factor", &shape_ctx)?,
                    thickness: float_provider(shape, "thickness", &shape_ctx)?,
                    width_smoothness: integer(shape, "width_smoothness", &shape_ctx)?,
                    horizontal_radius_factor: float_provider(
                        shape,
                        "horizontal_radius_factor",
                        &shape_ctx,
                    )?,
                    vertical_radius_default_factor: number(
                        shape,
                        "vertical_radius_default_factor",
                        &shape_ctx,
                    )? as f32,
                    vertical_radius_center_factor: number(
                        shape,
                        "vertical_radius_center_factor",
                        &shape_ctx,
                    )? as f32,
                    y_scale: float_provider(shape, "y_scale", &shape_ctx)?,
                },
            })
        }
        other => return Err(format!("unimplemented carver {other}")),
    };
    Ok(ConfiguredCarver { probability, y, kind, id: String::new() })
}

// -------------------------------------------------------------- carving mask

/// `CarvingMask`: one bit per (x, y, z) of the
/// carvable band `[minY, maxY]`, laid out column-major as
/// `y - minY + (z + (x << 4)) * height` with chunk-local `x`/`z`.
#[derive(Clone)]
pub struct CarvingMask {
    min_y: i32,
    max_y: i32,
    height: i32,
    bits: Vec<u64>,
    /// When `Some`, every `carve` call appends its packed index — trace-only,
    /// used by `worldgen-diff --carve-trace` to compare the exact sequence of
    /// mask writes against the vanilla probe.
    pub log: Option<Vec<i32>>,
}

impl CarvingMask {
    /// `new CarvingMask(minY, maxY)`.
    pub fn new(min_y: i32, max_y: i32) -> Self {
        let height = max_y - min_y + 1;
        // `new BitSet(256 * height)`; 256 is a multiple of 64, so no rounding.
        let n = (256 * height as usize) / 64;
        Self { min_y, max_y, height, bits: vec![0; n], log: None }
    }

    /// `CarverOutput.minY`.
    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    /// `CarverOutput.maxY`.
    pub fn max_y(&self) -> i32 {
        self.max_y
    }

    /// The packed words, one bit per position (the cache's packed image reads them without copying).
    pub fn words(&self) -> &[u64] {
        &self.bits
    }

    /// Rebuilds a mask from [`Self::words`], `max_y`/`min_y` and the trace log.
    /// Panics unless `bits` has the length [`Self::new`] allocates for the band.
    pub fn from_raw_parts(min_y: i32, max_y: i32, bits: Vec<u64>, log: Option<Vec<i32>>) -> Self {
        let height = max_y - min_y + 1;
        assert_eq!(
            bits.len(),
            (256 * height as usize) / 64,
            "carving mask words do not match the band [{min_y}, {max_y}]"
        );
        Self { min_y, max_y, height, bits, log }
    }

    #[inline]
    fn index(&self, x: i32, y: i32, z: i32) -> usize {
        // `CarvingMask.getIndex`.
        (y - self.min_y + (z + (x << 4)) * self.height) as usize
    }

    /// `CarverOutput.carve`: mark a position.
    #[inline]
    pub fn carve(&mut self, x: i32, y: i32, z: i32) {
        let i = self.index(x, y, z);
        if let Some(log) = &mut self.log {
            log.push(i as i32);
        }
        self.bits[i >> 6] |= 1u64 << (i & 63);
    }

    /// `BitSet.nextSetBit` over the flat index space.
    fn next_set_bit(&self, from: usize) -> Option<usize> {
        let mut w = from >> 6;
        if w >= self.bits.len() {
            return None;
        }
        let mut word = self.bits[w] & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                return Some(w * 64 + word.trailing_zeros() as usize);
            }
            w += 1;
            if w >= self.bits.len() {
                return None;
            }
            word = self.bits[w];
        }
    }

    /// `BitSet.nextClearBit` over the flat index space; the logical size
    /// (`256 * height`) when every bit from `from` on is set.
    fn next_clear_bit(&self, from: usize) -> usize {
        let total = self.bits.len() * 64;
        let mut w = from >> 6;
        if w >= self.bits.len() {
            return total;
        }
        let mut word = !self.bits[w] & (!0u64 << (from & 63));
        loop {
            if word != 0 {
                return w * 64 + word.trailing_zeros() as usize;
            }
            w += 1;
            if w >= self.bits.len() {
                return total;
            }
            word = !self.bits[w];
        }
    }

    /// `CarvingMask.isEmpty`.
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|w| *w == 0)
    }

    /// `CarvingMask.visit`, collected: every
    /// contiguous run of set bits, split per column, as
    /// `(localX, localZ, bottomY, topY)`, in ascending column order (x-major).
    pub fn column_runs(&self) -> Vec<(i32, i32, i32, i32)> {
        let height = self.height as usize;
        let mut runs = Vec::new();
        let mut start = self.next_set_bit(0);
        while let Some(s) = start {
            let e = self.next_clear_bit(s) - 1;
            for column in (s / height)..=(e / height) {
                let base = column * height;
                let bottom = s.max(base) - base;
                let top = e.min(base + height - 1) - base;
                let column = column as i32;
                runs.push((
                    (column >> 4) & 15,
                    column & 15,
                    bottom as i32 + self.min_y,
                    top as i32 + self.min_y,
                ));
            }
            start = self.next_set_bit(e + 1);
        }
        runs
    }

    /// `CarvingMask.toArray`: the packed words, for trace dumps.
    pub fn to_array(&self) -> Vec<u64> {
        self.bits.clone()
    }
}

/// One `(source chunk, carver index)` decision in `apply_carvers`, mirroring
/// the `carver_runs` rows of `Probe carve` (per-run mask delta in packed
/// `CarvingMask` bit indices).
#[derive(Clone, Debug)]
pub struct CarveRun {
    pub source_x: i32,
    pub source_z: i32,
    pub index: i32,
    pub carver: String,
    pub started: bool,
    pub carved: bool,
    pub mask_added: Vec<i32>,
    /// Every `mask.carve` call in order (packed indices) — only filled when
    /// tracing; lets a probe diff localise the first ellipsoid step whose
    /// bounds differ.
    pub mask_set_order: Vec<i32>,
}

// ------------------------------------------------------------ carver shared

/// `ChunkPos.getMiddleBlockX/Z`, for `(chunkX, chunkZ)`.
#[inline]
fn chunk_middle(chunk_pos: (i32, i32)) -> (f64, f64) {
    ((chunk_pos.0 * 16 + 8) as f64, (chunk_pos.1 * 16 + 8) as f64)
}

/// `WorldCarver.carveEllipsoid` (26.3): marks every
/// position of the ellipsoid that the skip checker does not reject.
#[allow(clippy::too_many_arguments)]
fn carve_ellipsoid<F: Fn(f64, f64, f64, i32) -> bool>(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    x: f64,
    y: f64,
    z: f64,
    horizontal_radius: f64,
    vertical_radius: f64,
    skip: &F,
) {
    let (center_x, center_z) = chunk_middle(chunk_pos);
    let max_delta = 16.0 + horizontal_radius * 2.0;
    if (x - center_x).abs() > max_delta || (z - center_z).abs() > max_delta {
        return;
    }
    let chunk_min_x = chunk_pos.0 * 16;
    let chunk_min_z = chunk_pos.1 * 16;
    let min_x_index = (mth::floor(x - horizontal_radius) - chunk_min_x - 1).max(0);
    let max_x_index = (mth::floor(x + horizontal_radius) - chunk_min_x).min(15);
    let min_y = (mth::floor(y - vertical_radius) - 1).max(mask.min_y());
    let max_y = (mth::floor(y + vertical_radius) + 1).min(mask.max_y());
    let min_z_index = (mth::floor(z - horizontal_radius) - chunk_min_z - 1).max(0);
    let max_z_index = (mth::floor(z + horizontal_radius) - chunk_min_z).min(15);

    for x_index in min_x_index..=max_x_index {
        let world_x = chunk_min_x + x_index;
        let xd = (world_x as f64 + 0.5 - x) / horizontal_radius;
        for z_index in min_z_index..=max_z_index {
            let world_z = chunk_min_z + z_index;
            let zd = (world_z as f64 + 0.5 - z) / horizontal_radius;
            if xd * xd + zd * zd >= 1.0 {
                continue;
            }
            let mut world_y = max_y;
            while world_y > min_y {
                let yd = (world_y as f64 - 0.5 - y) / vertical_radius;
                if !skip(xd, yd, zd, world_y) {
                    mask.carve(x_index, world_y, z_index);
                }
                world_y -= 1;
            }
        }
    }
}

/// `WorldCarver.canReach` (26.3).
fn can_reach(
    chunk_pos: (i32, i32),
    x: f64,
    z: f64,
    current_step: i32,
    total_steps: i32,
    thickness: f32,
) -> bool {
    let (x_mid, z_mid) = chunk_middle(chunk_pos);
    let xd = x - x_mid;
    let zd = z - z_mid;
    let remaining = (total_steps - current_step) as f64;
    let rr = thickness as f64 + 2.0 + 16.0;
    xd * xd + zd * zd - remaining * remaining <= rr * rr
}

// -------------------------------------------------------------- cave carvers

/// `CaveWorldCarver.getRange` default (`WorldCarver.getRange`): 4 sections.
const RANGE: i32 = 4;

/// `CaveWorldCarver.carve` (26.3).
fn cave_carve(
    config: &ConfiguredCarver,
    cave: &CaveCarver,
    ctx: WorldGenerationContext,
    random: &mut WorldgenRandom,
    chunk_pos: (i32, i32),
    source: (i32, i32),
    mask: &mut CarvingMask,
) -> bool {
    // `SectionPos.sectionToBlockCoord(getRange() * 2 - 1)`.
    let max_distance = (RANGE * 2 - 1) * 16;
    let cave_count = cave.count.sample(random);

    for _ in 0..cave_count {
        let x = (source.0 * 16 + random.next_int_bound(16)) as f64;
        let y = config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
        let z = (source.1 * 16 + random.next_int_bound(16)) as f64;
        let horizontal_radius_multiplier = cave.horizontal_radius_multiplier.sample(random) as f64;
        let vertical_radius_multiplier = cave.vertical_radius_multiplier.sample(random) as f64;
        let start_vertical_radius_multiplier =
            cave.start_vertical_radius_multiplier.sample(random) as f64;
        let floor_level = cave.floor_level.sample(random) as f64;
        // `CaveWorldCarver.shouldSkip`.
        let skip = move |xd: f64, yd: f64, zd: f64, _y: i32| {
            yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
        };
        let mut tunnels = 1;
        if random.next_int_bound(4) == 0 {
            let y_scale = cave.room_vertical_radius_multiplier.sample(random) as f64;
            let thickness = 1.0 + random.next_float() * 6.0;
            create_room(mask, chunk_pos, x, y, z, thickness, y_scale, &skip);
            tunnels += random.next_int_bound(4);
        }

        for _ in 0..tunnels {
            let horizontal_rotation = random.next_float() * 6.283_185_5;
            let vertical_rotation = (random.next_float() - 0.5) / 4.0;
            let thickness = cave_thickness(cave, random);
            let distance = max_distance - random.next_int_bound(max_distance / 4);
            let seed = random.next_long();
            create_tunnel(
                mask,
                chunk_pos,
                seed,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                thickness,
                horizontal_rotation,
                vertical_rotation,
                0,
                distance,
                start_vertical_radius_multiplier,
                floor_level,
            );
        }
    }
    true
}

/// `CaveWorldCarver.getThickness` (26.3).
fn cave_thickness(cave: &CaveCarver, random: &mut WorldgenRandom) -> f32 {
    let mut thickness = cave.thickness.sample(random);
    if cave.weird_thickness_bias && random.next_int_bound(10) == 0 {
        thickness *= random.next_float() * random.next_float() * 3.0 + 1.0;
    }
    thickness
}

/// `CaveWorldCarver.createRoom` (26.3).
#[allow(clippy::too_many_arguments)]
fn create_room<F: Fn(f64, f64, f64, i32) -> bool>(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    x: f64,
    y: f64,
    z: f64,
    thickness: f32,
    y_scale: f64,
    skip: &F,
) {
    let horizontal_radius = 1.5 + (mth::sin(1.570_796_370_506_286_6) * thickness) as f64;
    let vertical_radius = horizontal_radius * y_scale;
    carve_ellipsoid(mask, chunk_pos, x + 1.0, y, z, horizontal_radius, vertical_radius, skip);
}

/// `CaveWorldCarver.createTunnel` (26.3).
#[allow(clippy::too_many_arguments)]
fn create_tunnel(
    mask: &mut CarvingMask,
    chunk_pos: (i32, i32),
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    horizontal_radius_multiplier: f64,
    vertical_radius_multiplier: f64,
    thickness: f32,
    mut horizontal_rotation: f32,
    mut vertical_rotation: f32,
    step: i32,
    dist: i32,
    y_scale: f64,
    floor_level: f64,
) {
    // `RandomSource.createThreadLocalInstance`.
    let mut random = WorldgenRandom::new(RandomSource::SingleThreaded(
        mc_random::SingleThreadedRandomSource::new(tunnel_seed),
    ));
    let split_point = random.next_int_bound(dist / 2) + dist / 4;
    let steep = random.next_int_bound(6) == 0;
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;
    let skip = move |xd: f64, yd: f64, zd: f64, _y: i32| {
        yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
    };

    for current_step in step..dist {
        let horizontal_radius = 1.5
            + (mth::sin((3.141_592_7_f32 * current_step as f32 / dist as f32) as f64) * thickness)
                as f64;
        let vertical_radius = horizontal_radius * y_scale;
        let cos_x = mth::cos(vertical_rotation as f64);
        x += (mth::cos(horizontal_rotation as f64) * cos_x) as f64;
        y += mth::sin(vertical_rotation as f64) as f64;
        z += (mth::sin(horizontal_rotation as f64) * cos_x) as f64;
        vertical_rotation *= if steep { 0.92 } else { 0.7 };
        vertical_rotation += x_rota * 0.1;
        horizontal_rotation += y_rota * 0.1;
        x_rota *= 0.9;
        y_rota *= 0.75;
        x_rota += (random.next_float() - random.next_float()) * random.next_float() * 2.0;
        y_rota += (random.next_float() - random.next_float()) * random.next_float() * 4.0;
        if current_step == split_point && thickness > 1.0 {
            let seed1 = random.next_long();
            // Java evaluates the two createTunnel arg lists in order, so the
            // draws interleave: long, float, long, float.
            let t1 = random.next_float() * 0.5 + 0.5;
            let seed2 = random.next_long();
            let t2 = random.next_float() * 0.5 + 0.5;
            create_tunnel(
                mask,
                chunk_pos,
                seed1,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t1,
                horizontal_rotation - 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            create_tunnel(
                mask,
                chunk_pos,
                seed2,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t2,
                horizontal_rotation + 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            return;
        }
        if random.next_int_bound(4) == 0 {
            continue;
        }
        if !can_reach(chunk_pos, x, z, current_step, dist, thickness) {
            return;
        }
        carve_ellipsoid(
            mask,
            chunk_pos,
            x,
            y,
            z,
            horizontal_radius * horizontal_radius_multiplier,
            vertical_radius * vertical_radius_multiplier,
            &skip,
        );
    }
}

// ------------------------------------------------------------- canyon carver

/// `CanyonWorldCarver.initWidthFactors` (26.3).
fn init_width_factors(
    width_smoothness: i32,
    gen_depth: i32,
    random: &mut WorldgenRandom,
) -> Vec<f32> {
    let mut out = vec![0.0f32; gen_depth as usize];
    let mut width_factor = 1.0f32;
    for (i, slot) in out.iter_mut().enumerate() {
        if i == 0 || random.next_int_bound(width_smoothness) == 0 {
            width_factor = 1.0 + random.next_float() * random.next_float();
        }
        *slot = width_factor * width_factor;
    }
    out
}

/// `CanyonWorldCarver.updateVerticalRadius` (26.3).
fn update_vertical_radius(
    shape: &CanyonShape,
    random: &mut WorldgenRandom,
    vertical_radius: f64,
    distance: f32,
    current_step: f32,
) -> f64 {
    let vertical_multiplier = 1.0 - (0.5 - current_step / distance).abs() * 2.0;
    let factor = shape.vertical_radius_default_factor
        + shape.vertical_radius_center_factor * vertical_multiplier;
    factor as f64 * vertical_radius * (0.75 + random.next_float() * 0.25) as f64
}

/// `CanyonWorldCarver.doCarve` (26.3).
#[allow(clippy::too_many_arguments)]
fn canyon_do_carve(
    ctx: WorldGenerationContext,
    shape: &CanyonShape,
    chunk_pos: (i32, i32),
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    thickness: f32,
    mut horizontal_rotation: f32,
    mut vertical_rotation: f32,
    step: i32,
    distance: i32,
    y_scale: f64,
    mask: &mut CarvingMask,
) {
    let mut random = WorldgenRandom::new(RandomSource::SingleThreaded(
        mc_random::SingleThreadedRandomSource::new(tunnel_seed),
    ));
    let width_factors = init_width_factors(shape.width_smoothness, ctx.gen_depth, &mut random);
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;

    for current_step in step..distance {
        let mut horizontal_radius = 1.5
            + (mth::sin((current_step as f32 * 3.141_592_7 / distance as f32) as f64) * thickness)
                as f64;
        let mut vertical_radius = horizontal_radius * y_scale;
        horizontal_radius *= shape.horizontal_radius_factor.sample(&mut random) as f64;
        vertical_radius = update_vertical_radius(
            shape,
            &mut random,
            vertical_radius,
            distance as f32,
            current_step as f32,
        );
        let xc = mth::cos(vertical_rotation as f64);
        let xs = mth::sin(vertical_rotation as f64);
        x += (mth::cos(horizontal_rotation as f64) * xc) as f64;
        y += xs as f64;
        z += (mth::sin(horizontal_rotation as f64) * xc) as f64;
        vertical_rotation *= 0.7;
        vertical_rotation += x_rota * 0.05;
        horizontal_rotation += y_rota * 0.05;
        x_rota *= 0.8;
        y_rota *= 0.5;
        x_rota += (random.next_float() - random.next_float()) * random.next_float() * 2.0;
        y_rota += (random.next_float() - random.next_float()) * random.next_float() * 4.0;
        if random.next_int_bound(4) == 0 {
            continue;
        }
        if !can_reach(chunk_pos, x, z, current_step, distance, thickness) {
            return;
        }
        let min_gen_y = ctx.min_gen_y;
        let wf = &width_factors;
        // `CanyonWorldCarver.shouldSkip` (26.3).
        carve_ellipsoid(
            mask,
            chunk_pos,
            x,
            y,
            z,
            horizontal_radius,
            vertical_radius,
            &move |xd: f64, yd: f64, zd: f64, world_y: i32| {
                let width = wf[(world_y - min_gen_y - 1) as usize] as f64;
                (xd * xd + zd * zd) * width + yd * yd / 6.0 >= 1.0
            },
        );
    }
}

/// `CanyonWorldCarver.carve` (26.3).
fn canyon_carve(
    config: &ConfiguredCarver,
    canyon: &CanyonCarver,
    ctx: WorldGenerationContext,
    random: &mut WorldgenRandom,
    chunk_pos: (i32, i32),
    source: (i32, i32),
    mask: &mut CarvingMask,
) -> bool {
    let max_distance = (RANGE * 2 - 1) * 16;
    let x = (source.0 * 16 + random.next_int_bound(16)) as f64;
    let y = config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
    let z = (source.1 * 16 + random.next_int_bound(16)) as f64;
    let horizontal_rotation = random.next_float() * 6.283_185_5;
    let vertical_rotation = canyon.vertical_rotation.sample(random);
    let y_scale = canyon.shape.y_scale.sample(random) as f64;
    let thickness = canyon.shape.thickness.sample(random);
    let distance = (max_distance as f32 * canyon.shape.distance_factor.sample(random)) as i32;
    let seed = random.next_long();
    canyon_do_carve(
        ctx,
        &canyon.shape,
        chunk_pos,
        seed,
        x,
        y,
        z,
        thickness,
        horizontal_rotation,
        vertical_rotation,
        0,
        distance,
        y_scale,
        mask,
    );
    true
}

impl ConfiguredCarver {
    /// `WorldCarver.isStartChunk`:
    /// `nextFloat <= probability`.
    pub fn is_start_chunk(&self, random: &mut WorldgenRandom) -> bool {
        random.next_float() <= self.probability
    }

    /// `WorldCarver.carve(context, random, chunkPos, sourceChunkPos, output)`.
    pub fn carve(
        &self,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
        chunk_pos: (i32, i32),
        source: (i32, i32),
        mask: &mut CarvingMask,
    ) -> bool {
        match &self.kind {
            CarverKind::Cave(cave) => {
                cave_carve(self, cave, ctx, random, chunk_pos, source, mask)
            }
            CarverKind::Canyon(canyon) => {
                canyon_carve(self, canyon, ctx, random, chunk_pos, source, mask)
            }
        }
    }

    /// Content fingerprint for [`CarverCache`] keys so different carvers or datapack
    /// overrides never collide.
    fn config_hash(&self) -> u64 {
        #[inline]
        fn hash_anchor(h: &mut FxHasher, a: VerticalAnchor) {
            match a {
                VerticalAnchor::Absolute(v) => { 0u8.hash(h); v.hash(h); }
                VerticalAnchor::AboveBottom(v) => { 1u8.hash(h); v.hash(h); }
                VerticalAnchor::BelowTop(v) => { 2u8.hash(h); v.hash(h); }
                VerticalAnchor::RelativeToSeaLevel(v) => { 3u8.hash(h); v.hash(h); }
            }
        }
        #[inline]
        fn hash_fp(h: &mut FxHasher, f: FloatProvider) {
            match f {
                FloatProvider::Constant(v) => { 0u8.hash(h); v.to_bits().hash(h); }
                FloatProvider::Uniform { min, max } => {
                    1u8.hash(h); min.to_bits().hash(h); max.to_bits().hash(h);
                }
                FloatProvider::ClampedNormal { mean, deviation, min, max } => {
                    2u8.hash(h);
                    mean.to_bits().hash(h);
                    deviation.to_bits().hash(h);
                    min.to_bits().hash(h);
                    max.to_bits().hash(h);
                }
                FloatProvider::Trapezoid { min, max, plateau } => {
                    3u8.hash(h);
                    min.to_bits().hash(h);
                    max.to_bits().hash(h);
                    plateau.to_bits().hash(h);
                }
            }
        }
        #[inline]
        fn hash_ip(h: &mut FxHasher, i: IntProvider) {
            match i {
                IntProvider::Constant(v) => { 0u8.hash(h); v.hash(h); }
                IntProvider::Uniform { min, max } => { 1u8.hash(h); min.hash(h); max.hash(h); }
                IntProvider::VeryBiasedToBottom { min, max } => {
                    2u8.hash(h); min.hash(h); max.hash(h);
                }
            }
        }
        let mut h = FxHasher::default();
        self.probability.to_bits().hash(&mut h);
        match self.y {
            HeightProvider::Constant(a) => { 0u8.hash(&mut h); hash_anchor(&mut h, a); }
            HeightProvider::Uniform { min, max } => {
                1u8.hash(&mut h);
                hash_anchor(&mut h, min);
                hash_anchor(&mut h, max);
            }
        }
        match &self.kind {
            CarverKind::Cave(c) => {
                0u8.hash(&mut h);
                hash_ip(&mut h, c.count);
                hash_fp(&mut h, c.thickness);
                c.weird_thickness_bias.hash(&mut h);
                hash_fp(&mut h, c.room_vertical_radius_multiplier);
                hash_fp(&mut h, c.horizontal_radius_multiplier);
                hash_fp(&mut h, c.vertical_radius_multiplier);
                hash_fp(&mut h, c.start_vertical_radius_multiplier);
                hash_fp(&mut h, c.floor_level);
            }
            CarverKind::Canyon(c) => {
                1u8.hash(&mut h);
                hash_fp(&mut h, c.vertical_rotation);
                hash_fp(&mut h, c.shape.distance_factor);
                hash_fp(&mut h, c.shape.thickness);
                c.shape.width_smoothness.hash(&mut h);
                hash_fp(&mut h, c.shape.horizontal_radius_factor);
                c.shape.vertical_radius_default_factor.to_bits().hash(&mut h);
                c.shape.vertical_radius_center_factor.to_bits().hash(&mut h);
                hash_fp(&mut h, c.shape.y_scale);
            }
        }
        h.finish()
    }
}

// --------------------------------------------------- EG8: cached carver plans

#[derive(Clone, Copy)]
struct ChunkAabb {
    min_cx: i32,
    max_cx: i32,
    min_cz: i32,
    max_cz: i32,
}

impl ChunkAabb {
    const EMPTY: Self = Self {
        min_cx: i32::MAX,
        max_cx: i32::MIN,
        min_cz: i32::MAX,
        max_cz: i32::MIN,
    };

    #[inline(always)]
    fn from_ellipsoid(x: f64, z: f64, h_rad: f64) -> Self {
        let min_cx = (mth::floor(x - h_rad) - 1) >> 4;
        let max_cx = mth::floor(x + h_rad) >> 4;
        let min_cz = (mth::floor(z - h_rad) - 1) >> 4;
        let max_cz = mth::floor(z + h_rad) >> 4;
        if min_cx > max_cx || min_cz > max_cz {
            Self::EMPTY
        } else {
            Self { min_cx, max_cx, min_cz, max_cz }
        }
    }

    #[inline(always)]
    fn union(&mut self, other: Self) {
        if other.min_cx <= other.max_cx {
            self.min_cx = self.min_cx.min(other.min_cx);
            self.max_cx = self.max_cx.max(other.max_cx);
            self.min_cz = self.min_cz.min(other.min_cz);
            self.max_cz = self.max_cz.max(other.max_cz);
        }
    }

    #[inline(always)]
    fn contains(&self, cx: i32, cz: i32) -> bool {
        cx >= self.min_cx && cx <= self.max_cx && cz >= self.min_cz && cz <= self.max_cz
    }
}

#[derive(Clone, Copy)]
struct CarverStep {
    current_step: i32,
    x: f64,
    y: f64,
    z: f64,
    h_rad: f64,
    v_rad: f64,
}

struct CaveRoomPlan {
    aabb: ChunkAabb,
    x: f64,
    y: f64,
    z: f64,
    h_rad: f64,
    v_rad: f64,
    floor_level: f64,
}

struct CaveTunnelPlan {
    aabb: ChunkAabb,
    thickness: f32,
    dist: i32,
    floor_level: f64,
    steps: Vec<CarverStep>,
    children: Option<Box<(CaveTunnelPlan, CaveTunnelPlan)>>,
}

impl CaveTunnelPlan {
    fn replay(&self, chunk_pos: (i32, i32), mask: &mut CarvingMask) {
        if !self.aabb.contains(chunk_pos.0, chunk_pos.1) {
            return;
        }
        let floor_level = self.floor_level;
        let skip = move |xd: f64, yd: f64, zd: f64, _y: i32| {
            yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
        };
        for s in &self.steps {
            if !can_reach(chunk_pos, s.x, s.z, s.current_step, self.dist, self.thickness) {
                return;
            }
            carve_ellipsoid(mask, chunk_pos, s.x, s.y, s.z, s.h_rad, s.v_rad, &skip);
        }
        if let Some(children) = &self.children {
            children.0.replay(chunk_pos, mask);
            children.1.replay(chunk_pos, mask);
        }
    }
}

enum CaveElem {
    Room(CaveRoomPlan),
    Tunnel(CaveTunnelPlan),
}

struct CanyonPlan {
    aabb: ChunkAabb,
    min_gen_y: i32,
    thickness: f32,
    distance: i32,
    width_factors: Box<[f32]>,
    steps: Vec<CarverStep>,
}

impl CanyonPlan {
    fn replay(&self, chunk_pos: (i32, i32), mask: &mut CarvingMask) {
        if !self.aabb.contains(chunk_pos.0, chunk_pos.1) {
            return;
        }
        let min_gen_y = self.min_gen_y;
        let wf = &self.width_factors;
        let skip = move |xd: f64, yd: f64, zd: f64, world_y: i32| {
            let width = wf[(world_y - min_gen_y - 1) as usize] as f64;
            (xd * xd + zd * zd) * width + yd * yd / 6.0 >= 1.0
        };
        for s in &self.steps {
            if !can_reach(chunk_pos, s.x, s.z, s.current_step, self.distance, self.thickness) {
                return;
            }
            carve_ellipsoid(mask, chunk_pos, s.x, s.y, s.z, s.h_rad, s.v_rad, &skip);
        }
    }
}

enum CarverPlanKind {
    Cave(Vec<CaveElem>),
    Canyon(CanyonPlan),
}

struct CarverPlan {
    aabb: ChunkAabb,
    kind: CarverPlanKind,
}

impl CarverPlan {
    #[inline(always)]
    fn overlaps(&self, cx: i32, cz: i32) -> bool {
        self.aabb.contains(cx, cz)
    }

    fn replay(&self, chunk_pos: (i32, i32), mask: &mut CarvingMask) {
        if !self.aabb.contains(chunk_pos.0, chunk_pos.1) {
            return;
        }
        match &self.kind {
            CarverPlanKind::Cave(elems) => {
                for elem in elems {
                    match elem {
                        CaveElem::Room(r) => {
                            if r.aabb.contains(chunk_pos.0, chunk_pos.1) {
                                let floor_level = r.floor_level;
                                carve_ellipsoid(
                                    mask,
                                    chunk_pos,
                                    r.x,
                                    r.y,
                                    r.z,
                                    r.h_rad,
                                    r.v_rad,
                                    &move |xd, yd, zd, _y| {
                                        yd <= floor_level || xd * xd + yd * yd + zd * zd >= 1.0
                                    },
                                );
                            }
                        }
                        CaveElem::Tunnel(t) => t.replay(chunk_pos, mask),
                    }
                }
            }
            CarverPlanKind::Canyon(c) => c.replay(chunk_pos, mask),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_tunnel_plan(
    tunnel_seed: i64,
    mut x: f64,
    mut y: f64,
    mut z: f64,
    horizontal_radius_multiplier: f64,
    vertical_radius_multiplier: f64,
    thickness: f32,
    mut horizontal_rotation: f32,
    mut vertical_rotation: f32,
    step: i32,
    dist: i32,
    y_scale: f64,
    floor_level: f64,
) -> CaveTunnelPlan {
    let mut random = WorldgenRandom::new(RandomSource::SingleThreaded(
        mc_random::SingleThreadedRandomSource::new(tunnel_seed),
    ));
    let split_point = random.next_int_bound(dist / 2) + dist / 4;
    let steep = random.next_int_bound(6) == 0;
    let mut y_rota = 0.0f32;
    let mut x_rota = 0.0f32;
    let mut steps = Vec::with_capacity(((dist - step).max(0) as usize * 3) / 4 + 4);
    let mut aabb = ChunkAabb::EMPTY;
    let mut children = None;

    for current_step in step..dist {
        let horizontal_radius = 1.5
            + (mth::sin((3.141_592_7_f32 * current_step as f32 / dist as f32) as f64) * thickness)
                as f64;
        let vertical_radius = horizontal_radius * y_scale;
        let cos_x = mth::cos(vertical_rotation as f64);
        x += (mth::cos(horizontal_rotation as f64) * cos_x) as f64;
        y += mth::sin(vertical_rotation as f64) as f64;
        z += (mth::sin(horizontal_rotation as f64) * cos_x) as f64;
        vertical_rotation *= if steep { 0.92 } else { 0.7 };
        vertical_rotation += x_rota * 0.1;
        horizontal_rotation += y_rota * 0.1;
        x_rota *= 0.9;
        y_rota *= 0.75;
        x_rota += (random.next_float() - random.next_float()) * random.next_float() * 2.0;
        y_rota += (random.next_float() - random.next_float()) * random.next_float() * 4.0;
        if current_step == split_point && thickness > 1.0 {
            let seed1 = random.next_long();
            let t1 = random.next_float() * 0.5 + 0.5;
            let seed2 = random.next_long();
            let t2 = random.next_float() * 0.5 + 0.5;
            let c0 = build_tunnel_plan(
                seed1,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t1,
                horizontal_rotation - 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            let c1 = build_tunnel_plan(
                seed2,
                x,
                y,
                z,
                horizontal_radius_multiplier,
                vertical_radius_multiplier,
                t2,
                horizontal_rotation + 1.570_796_4,
                vertical_rotation / 3.0,
                current_step,
                dist,
                1.0,
                floor_level,
            );
            aabb.union(c0.aabb);
            aabb.union(c1.aabb);
            children = Some(Box::new((c0, c1)));
            break;
        }
        if random.next_int_bound(4) == 0 {
            continue;
        }
        let h_rad = horizontal_radius * horizontal_radius_multiplier;
        let v_rad = vertical_radius * vertical_radius_multiplier;
        aabb.union(ChunkAabb::from_ellipsoid(x, z, h_rad));
        steps.push(CarverStep { current_step, x, y, z, h_rad, v_rad });
    }

    CaveTunnelPlan { aabb, thickness, dist, floor_level, steps, children }
}

fn build_carver_plan(
    config: &ConfiguredCarver,
    ctx: WorldGenerationContext,
    random: &mut WorldgenRandom,
    source: (i32, i32),
) -> CarverPlan {
    match &config.kind {
        CarverKind::Cave(cave) => {
            let max_distance = (RANGE * 2 - 1) * 16;
            let cave_count = cave.count.sample(random);
            let mut elems = Vec::with_capacity((cave_count.max(0) as usize) * 2);
            let mut union_aabb = ChunkAabb::EMPTY;
            for _ in 0..cave_count {
                let x = (source.0 * 16 + random.next_int_bound(16)) as f64;
                let y = config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
                let z = (source.1 * 16 + random.next_int_bound(16)) as f64;
                let horizontal_radius_multiplier =
                    cave.horizontal_radius_multiplier.sample(random) as f64;
                let vertical_radius_multiplier =
                    cave.vertical_radius_multiplier.sample(random) as f64;
                let start_vertical_radius_multiplier =
                    cave.start_vertical_radius_multiplier.sample(random) as f64;
                let floor_level = cave.floor_level.sample(random) as f64;
                let mut tunnels = 1;
                if random.next_int_bound(4) == 0 {
                    let y_scale = cave.room_vertical_radius_multiplier.sample(random) as f64;
                    let thickness = 1.0 + random.next_float() * 6.0;
                    let h_rad =
                        1.5 + (mth::sin(1.570_796_370_506_286_6) * thickness) as f64;
                    let v_rad = h_rad * y_scale;
                    let rx = x + 1.0;
                    let aabb = ChunkAabb::from_ellipsoid(rx, z, h_rad);
                    union_aabb.union(aabb);
                    elems.push(CaveElem::Room(CaveRoomPlan {
                        aabb,
                        x: rx,
                        y,
                        z,
                        h_rad,
                        v_rad,
                        floor_level,
                    }));
                    tunnels += random.next_int_bound(4);
                }
                for _ in 0..tunnels {
                    let horizontal_rotation = random.next_float() * 6.283_185_5;
                    let vertical_rotation = (random.next_float() - 0.5) / 4.0;
                    let thickness = cave_thickness(cave, random);
                    let distance = max_distance - random.next_int_bound(max_distance / 4);
                    let seed = random.next_long();
                    let t = build_tunnel_plan(
                        seed,
                        x,
                        y,
                        z,
                        horizontal_radius_multiplier,
                        vertical_radius_multiplier,
                        thickness,
                        horizontal_rotation,
                        vertical_rotation,
                        0,
                        distance,
                        start_vertical_radius_multiplier,
                        floor_level,
                    );
                    union_aabb.union(t.aabb);
                    elems.push(CaveElem::Tunnel(t));
                }
            }
            CarverPlan { aabb: union_aabb, kind: CarverPlanKind::Cave(elems) }
        }
        CarverKind::Canyon(canyon) => {
            let max_distance = (RANGE * 2 - 1) * 16;
            let mut x = (source.0 * 16 + random.next_int_bound(16)) as f64;
            let mut y =
                config.y.sample(random, ctx.min_gen_y, ctx.gen_depth, ctx.sea_level) as f64;
            let mut z = (source.1 * 16 + random.next_int_bound(16)) as f64;
            let mut horizontal_rotation = random.next_float() * 6.283_185_5;
            let mut vertical_rotation = canyon.vertical_rotation.sample(random);
            let y_scale = canyon.shape.y_scale.sample(random) as f64;
            let thickness = canyon.shape.thickness.sample(random);
            let distance =
                (max_distance as f32 * canyon.shape.distance_factor.sample(random)) as i32;
            let tunnel_seed = random.next_long();

            let mut t_rng = WorldgenRandom::new(RandomSource::SingleThreaded(
                mc_random::SingleThreadedRandomSource::new(tunnel_seed),
            ));
            let width_factors =
                init_width_factors(canyon.shape.width_smoothness, ctx.gen_depth, &mut t_rng)
                    .into_boxed_slice();
            let mut y_rota = 0.0f32;
            let mut x_rota = 0.0f32;
            let mut steps = Vec::with_capacity((distance.max(0) as usize * 3) / 4 + 4);
            let mut aabb = ChunkAabb::EMPTY;

            for current_step in 0..distance {
                let mut horizontal_radius = 1.5
                    + (mth::sin((current_step as f32 * 3.141_592_7 / distance as f32) as f64)
                        * thickness) as f64;
                let mut vertical_radius = horizontal_radius * y_scale;
                horizontal_radius *=
                    canyon.shape.horizontal_radius_factor.sample(&mut t_rng) as f64;
                vertical_radius = update_vertical_radius(
                    &canyon.shape,
                    &mut t_rng,
                    vertical_radius,
                    distance as f32,
                    current_step as f32,
                );
                let xc = mth::cos(vertical_rotation as f64);
                let xs = mth::sin(vertical_rotation as f64);
                x += (mth::cos(horizontal_rotation as f64) * xc) as f64;
                y += xs as f64;
                z += (mth::sin(horizontal_rotation as f64) * xc) as f64;
                vertical_rotation *= 0.7;
                vertical_rotation += x_rota * 0.05;
                horizontal_rotation += y_rota * 0.05;
                x_rota *= 0.8;
                y_rota *= 0.5;
                x_rota += (t_rng.next_float() - t_rng.next_float()) * t_rng.next_float() * 2.0;
                y_rota += (t_rng.next_float() - t_rng.next_float()) * t_rng.next_float() * 4.0;
                if t_rng.next_int_bound(4) == 0 {
                    continue;
                }
                aabb.union(ChunkAabb::from_ellipsoid(x, z, horizontal_radius));
                steps.push(CarverStep {
                    current_step,
                    x,
                    y,
                    z,
                    h_rad: horizontal_radius,
                    v_rad: vertical_radius,
                });
            }
            CarverPlan {
                aabb,
                kind: CarverPlanKind::Canyon(CanyonPlan {
                    aabb,
                    min_gen_y: ctx.min_gen_y,
                    thickness,
                    distance,
                    width_factors,
                    steps,
                }),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CarverPlanKey {
    seed: i64,
    config_hash: u64,
    source_x: i32,
    source_z: i32,
    index: u16,
    min_gen_y: i16,
    gen_depth: i16,
    sea_level: i16,
}

const CARVER_CACHE_SHARDS: usize = 64;
const CARVER_SHARD_GEN: usize = 16;

/// 64-shard cache of precomputed [`CarverPlan`]s keyed by source chunk (`EG8`).
/// Each source chunk's cave/canyon geometry is evaluated once and replayed for all
/// target chunks within `±8` chunks whose chunk-AABB overlaps the tunnel/canyon.
pub struct CarverCache {
    pages: index::Pages,
    shards: Box<[parking_lot::Mutex<GenerationalMemo<CarverPlanKey, Arc<CarverPlan>>>; CARVER_CACHE_SHARDS]>,
    id: u64,
    epoch: AtomicU64,
}

impl std::fmt::Debug for CarverCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CarverCache").finish_non_exhaustive()
    }
}

impl CarverCache {
    pub fn new() -> Self {
        let v: Vec<_> = (0..CARVER_CACHE_SHARDS)
            .map(|_| parking_lot::Mutex::new(GenerationalMemo::new(CARVER_SHARD_GEN)))
            .collect();
        Self {
            shards: v.into_boxed_slice().try_into().ok().expect("64 shards"),
            pages: index::Pages::default(),
            id: crate::random_state::next_shared_cache_id(),
            epoch: AtomicU64::new(0),
        }
    }

    /// Unique, never-reused identity of this cache instance. Worker-local
    /// front entries are tagged with it, so they can never alias a later
    /// cache that happens to reuse this one's address.
    pub fn cache_id(&self) -> u64 {
        self.id
    }

    /// Invalidation epoch: bumped by [`Self::clear_and_shrink`] before any
    /// shard is emptied. A [`CarverLocalCache`] entry tagged with an older
    /// epoch is stale and must miss.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// Retained replay records (indexed pages and individual fallback plans).
    /// Locks every shard; for reports and maintenance only, never the hot path.
    pub fn len(&self) -> usize {
        self.pages.len() + self.shards.iter().map(|s| s.lock().len()).sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Empties every shard (a fresh memo per shard, so the old buckets are
    /// freed rather than merely cleared) after bumping the epoch — the bump
    /// comes first, so a racing local-cache lookup can only observe the new
    /// epoch or already-stale entries, never a half-cleared cache. Returns
    /// the number of plans dropped. Plans are pure functions of
    /// seed/config/source and are rebuilt identically on the next miss.
    pub fn clear_and_shrink(&self) -> usize {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let mut dropped = self.pages.clear();
        for shard in self.shards.iter() {
            let mut guard = shard.lock();
            dropped += guard.len();
            *guard = GenerationalMemo::new(CARVER_SHARD_GEN);
        }
        dropped
    }

    #[inline(always)]
    fn shard_idx(source_x: i32, source_z: i32, index: u16) -> usize {
        let h = (source_x as u32)
            .wrapping_mul(0x9E37_79B1)
            ^ (source_z as u32).wrapping_mul(0x85EB_CA77)
            ^ (index as u32).wrapping_mul(0xC2B2_AE35);
        ((h ^ (h >> 16)) as usize) & (CARVER_CACHE_SHARDS - 1)
    }

    /// Shared lookup/build core: on a shard hit the stored `Arc` is cloned
    /// only when `want_plan` accepts the plan (checked by reference under
    /// the lock); on a build the new plan is stored in the shard (one clone
    /// into the shard) and the built `Arc` is returned only when `want_plan`
    /// accepts it. The build runs outside the shard lock, so a slow first
    /// build of one source chunk does not stall lookups of other chunks in
    /// the shard.
    fn fetch_plan(
        &self,
        key: CarverPlanKey,
        config: &ConfiguredCarver,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
        want_plan: impl Fn(&CarverPlan) -> bool,
    ) -> Option<Arc<CarverPlan>> {
        let shard = &self.shards[Self::shard_idx(key.source_x, key.source_z, key.index)];
        let timing = crate::chunkgen::cache::timing_enabled();
        let t0 = timing.then(Instant::now);
        let lock_ns = |t0: Option<Instant>| t0.map_or(0, |t| t.elapsed().as_nanos() as u64);
        {
            let mut guard = shard.lock();
            let waited_ns = lock_ns(t0);
            if let Some(plan) = guard.get(&key) {
                if timing {
                    crate::chunkgen::cache::record_carver_shared(true, waited_ns);
                }
                return want_plan(plan).then(|| Arc::clone(plan));
            }
            if timing {
                crate::chunkgen::cache::record_carver_shared(false, waited_ns);
            }
        }
        let plan = Arc::new(build_carver_plan(config, ctx, random, (key.source_x, key.source_z)));
        shard.lock().insert(key, Arc::clone(&plan));
        want_plan(&plan).then_some(plan)
    }

    /// Look up or build the plan for `key`, returning the plan whether or
    /// not it overlaps any particular target (the caller checks
    /// [`CarverPlan::overlaps`]).
    fn get_plan(
        &self,
        key: CarverPlanKey,
        config: &ConfiguredCarver,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
    ) -> Arc<CarverPlan> {
        self.fetch_plan(key, config, ctx, random, |_| true)
            .expect("fetch_plan with an always-true predicate returns the plan")
    }

    /// Look up or build the plan for `(source_x, source_z, index)` and return it
    /// ONLY if its union chunk-AABB overlaps `(pos_x, pos_z)`. The overlap
    /// test runs on the stored plan by reference, so a non-overlapping
    /// shared hit neither clones nor drops an `Arc`.
    #[cfg(test)]
    fn get_overlapping(
        &self,
        key: CarverPlanKey,
        pos_x: i32,
        pos_z: i32,
        config: &ConfiguredCarver,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
    ) -> Option<Arc<CarverPlan>> {
        self.fetch_plan(key, config, ctx, random, |plan| plan.overlaps(pos_x, pos_z))
    }
}

/// Bounded worker-local front cache for [`CarverCache`] (`RandomState` is
/// per worker thread, so this needs no lock).
///
/// `apply_carvers` replays the same source chunks' plans for up to 17×17
/// neighbouring targets, and the spatially-close targets a worker walks in
/// succession reuse the same sources again — each shared lookup used to pay
/// a shard mutex + hash. This direct-mapped front cache absorbs those
/// repeats: the slot index is only a placement hint, and a hit requires the
/// slot's full [`CarverPlanKey`] tag to equal the queried key *and* the
/// owning cache's id and epoch to match, so a hash collision, a swapped-in
/// cache, or a maintenance clear can never alias a stale plan into a
/// replay. A collision simply misses (and replaces the slot); correctness
/// never depends on the hash. `CARVER_LOCAL_SLOTS` bounds the memory at
/// ~1024 plans' `Arc`s per worker regardless of walk length.
#[derive(Clone)]
struct CarverLocalSlot {
    key: CarverPlanKey,
    cache_id: u64,
    epoch: u64,
    plan: Arc<CarverPlan>,
}

pub const CARVER_LOCAL_SLOTS: usize = 1024;

pub struct CarverLocalCache {
    pages: index::LocalPages,
    slots: Box<[Option<CarverLocalSlot>]>,
    hits: u64,
    misses: u64,
}

impl CarverLocalCache {
    pub fn new() -> Self {
        Self {
            slots: Box::default(),
            pages: index::LocalPages::default(),
            hits: 0,
            misses: 0,
        }
    }

    #[inline(always)]
    fn slot_idx(key: &CarverPlanKey) -> usize {
        // Mix every key field (seed and config fingerprint included) so
        // distinct carvers/seeds for one source chunk do not systematically
        // evict each other. Placement only — the full key is the tag.
        let mut h = (key.source_x as u32).wrapping_mul(0x9E37_79B1)
            ^ (key.source_z as u32).wrapping_mul(0x85EB_CA77)
            ^ (key.index as u32).wrapping_mul(0xC2B2_AE35)
            ^ (key.seed as u64).rotate_left(23) as u32
            ^ (key.config_hash as u64).rotate_left(41) as u32
            ^ ((key.min_gen_y as u16) as u32).wrapping_mul(0x27D4_EB2F)
            ^ ((key.gen_depth as u16) as u32).wrapping_mul(0x1656_667B)
            ^ ((key.sea_level as u16) as u32).wrapping_mul(0x85EB_CA77);
        h ^= h >> 16;
        (h as usize) & (CARVER_LOCAL_SLOTS - 1)
    }

    /// The locally held plan for `key` iff the slot's full tag matches and
    /// the entry belongs to `cache_id` at `epoch`. Any other outcome is a
    /// miss (counted); there is no partial/evicted distinction. Returns a
    /// reference into the slot: callers must test
    /// [`CarverPlan::overlaps`] on it before cloning, so a non-overlapping
    /// hit neither clones nor drops an `Arc`.
    fn get_ref(
        &mut self,
        key: &CarverPlanKey,
        cache_id: u64,
        epoch: u64,
    ) -> Option<&Arc<CarverPlan>> {
        let timing = crate::chunkgen::cache::timing_enabled();
        let slot = self.slots.get(Self::slot_idx(key)).and_then(Option::as_ref);
        match slot {
            Some(s) if s.key == *key && s.cache_id == cache_id && s.epoch == epoch => {
                self.hits += 1;
                if timing {
                    crate::chunkgen::cache::record_carver_local(true);
                }
                Some(&s.plan)
            }
            _ => {
                self.misses += 1;
                if timing {
                    crate::chunkgen::cache::record_carver_local(false);
                }
                None
            }
        }
    }

    fn insert(&mut self, key: CarverPlanKey, cache_id: u64, epoch: u64, plan: Arc<CarverPlan>) {
        if self.slots.is_empty() {
            self.slots = vec![None; CARVER_LOCAL_SLOTS].into_boxed_slice();
        }
        self.slots[Self::slot_idx(&key)] = Some(CarverLocalSlot { key, cache_id, epoch, plan });
    }

    /// Drops every local entry (counters kept). Maintenance does not need
    /// this — the epoch bump on the shared cache invalidates lazily — but a
    /// caller rotating caches wholesale can force it.
    pub fn clear(&mut self) {
        for slot in self.slots.iter_mut() {
            *slot = None;
        }
        self.pages = index::LocalPages::default();
    }

    /// `(hits, misses)` since construction.
    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    /// Occupied slots (scans the table; reports/tests only).
    pub fn len(&self) -> usize {
        self.pages.len() + self.slots.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Local front for [`CarverCache::get_plan`]: look up or build the plan
    /// for `key` and return it ONLY if its union chunk-AABB overlaps
    /// `(pos_x, pos_z)`. A tagged local hit tests overlap on the slot's plan
    /// by reference and clones the `Arc` only for an overlapping hit, so
    /// the (majority) non-overlapping hits in a 17x17 neighbourhood neither
    /// clone nor drop an `Arc`. A miss goes to the shared cache and stores
    /// the plan locally — whether or not it overlaps this target, so later
    /// targets still hit locally — under the shared cache's *current*
    /// id/epoch (re-read after the shared lookup, so the stored tag never
    /// predates a clear that raced the build).
    fn get_or_plan_overlapping(
        &mut self,
        cache: &CarverCache,
        key: CarverPlanKey,
        pos_x: i32,
        pos_z: i32,
        config: &ConfiguredCarver,
        ctx: WorldGenerationContext,
        random: &mut WorldgenRandom,
    ) -> Option<Arc<CarverPlan>> {
        if let Some(plan) = self.get_ref(&key, cache.cache_id(), cache.epoch()) {
            return plan.overlaps(pos_x, pos_z).then(|| Arc::clone(plan));
        }
        let plan = cache.get_plan(key, config, ctx, random);
        let overlapping = plan.overlaps(pos_x, pos_z);
        self.insert(key, cache.cache_id(), cache.epoch(), Arc::clone(&plan));
        overlapping.then_some(plan)
    }
}

impl Default for CarverLocalCache {
    fn default() -> Self {
        Self::new()
    }
}

impl Default for CarverCache {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------ apply_carvers

/// Everything `applyCarvingMask` needs from the generator, kept as plain
/// references so the borrow layout stays simple (`CarvingContext`, minus the registry access).
pub struct CarvingEnv<'a> {
    pub rs: &'a mut RandomState,
    pub system: &'a SurfaceSystem,
    /// The generator's already-compiled surface rule, shared with the
    /// SURFACE step. `topMaterial` resets it per call (vanilla compiles a
    /// fresh evaluator per call — — so every memo
    /// starts cold either way); compiling it per carved block cloned every
    /// noise stack and density sampler of the tree.
    pub compiled: &'a mut crate::surface_rules::CompiledSurfaceRule,
    pub biome_source: &'a BiomeSource,
    pub sampler: &'a Sampler,
    pub biome_cache: &'a mut BiomePaletteCache,
    pub noise_chunk: &'a mut NoiseChunk,
}

/// `NoiseBasedChunkGenerator.applyCarvingMask` (26.3): per masked column run, top-down; `#minecraft:uncarvable` blocks are kept;
/// the aquifer decides the substance (`null` keeps the block).
fn apply_carving_mask(
    env: &mut CarvingEnv<'_>,
    chunk: &mut ProtoChunkSections,
    mask: &CarvingMask,
) {
    let chunk_min_x = chunk.chunk_x * 16;
    let chunk_min_z = chunk.chunk_z * 16;
    // `#minecraft:uncarvable` as a hoisted dense bitset and the grass/mycelium/
    // dirt checks as pre-resolved block ids (`Blocks.GRASS_BLOCK`/`MYCELIUM`/
    // `DIRT`): the per-block forms
    // hashed the tag name and compared registry strings in the inner loop.
    let uncarvable = mc_data::tags::block_bitset("minecraft:uncarvable")
        .expect("minecraft:uncarvable block tag");
    let grass_block = mc_data::block::Block::from_name("minecraft:grass_block").expect("grass_block");
    let mycelium = mc_data::block::Block::from_name("minecraft:mycelium").expect("mycelium");
    let dirt = mc_data::block::Block::from_name("minecraft:dirt").expect("dirt");
    // `NoiseBasedChunkGenerator.applyCarvingMask`: a blended chunk
    // only carves where the blender's filter accepts the (chunk-local x, world y, chunk-local z) block.
    let filter = env.noise_chunk.carving_filter();
    for (x, z, bottom_y, top_y) in mask.column_runs() {
        let world_x = chunk_min_x + x;
        let world_z = chunk_min_z + z;
        let mut has_grass = false;
        for world_y in (bottom_y..=top_y).rev() {
            if filter.as_ref().is_some_and(|f| !f.test(x, world_y, z)) {
                continue;
            }
            let old = chunk.get(x as usize, world_y, z as usize);
            if mc_data::tags::bitset_contains(uncarvable, old.block().0) {
                continue;
            }
            if old.block() == grass_block || old.block() == mycelium {
                has_grass = true;
            }
            let Some(state) = env.noise_chunk.aquifer_substance(
                crate::density::FunctionContext::new(world_x, world_y, world_z),
                0.0,
            ) else {
                continue;
            };
            chunk.set_surface_block(world_x, world_y, world_z, state);
            if env.noise_chunk.should_schedule_fluid_update() && state.physics().has_fluid {
                chunk.post_processing.push((world_x, world_y, world_z));
            }
            if has_grass {
                let below_y = world_y - 1;
                let below = chunk.get(x as usize, below_y, z as usize);
                if below.block() == dirt {
                    // `SurfaceSystem.topMaterial`.
                    let under_fluid = state.physics().has_fluid;
                    if let Some(top) = env.system.top_material(
                        env.rs,
                        env.biome_source,
                        env.sampler,
                        chunk,
                        env.noise_chunk,
                        env.compiled,
                        world_x,
                        below_y,
                        world_z,
                        under_fluid,
                        env.biome_cache,
                    ) {
                        chunk.set_surface_block(world_x, below_y, world_z, top);
                        if top.physics().has_fluid {
                            chunk.post_processing.push((world_x, below_y, world_z));
                        }
                    }
                }
            }
        }
    }
}

/// `NoiseBasedChunkGenerator.applyCarvers` (226-306`, 26.3). `carvers_by_biome` is the per-biome carver table indexed
/// by (overlaid) synced biome id — `WorldgenData::carvers_table` — and
/// `compiled` the generator's already-compiled surface rule (reused by
/// `topMaterial`; see `CarvingEnv::compiled`).
#[allow(clippy::too_many_arguments)]
pub fn apply_carvers(
    rs: &mut RandomState,
    seed: i64,
    chunk: &mut ProtoChunkSections,
    noise_chunk: &mut NoiseChunk,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    compiled: &mut crate::surface_rules::CompiledSurfaceRule,
    system: &SurfaceSystem,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
) {
    apply_carvers_traced(
        rs,
        seed,
        chunk,
        noise_chunk,
        biome_source,
        sampler,
        compiled,
        system,
        biome_cache,
        carvers_by_biome,
        None,
    );
}

/// `apply_carvers` with per-run instrumentation for the probe diff: when
/// `trace` is provided each `(source chunk, carver index)` records whether
/// `isStartChunk` fired and which mask bits the run added (packed
/// `CarvingMask` indices, matching `Probe carve`'s `mask_added`).  Returns
/// the final mask as well (`ProtoChunk.getOrCreateCarvingMask` ownership).
#[allow(clippy::too_many_arguments)]
pub fn apply_carvers_traced(
    rs: &mut RandomState,
    seed: i64,
    chunk: &mut ProtoChunkSections,
    noise_chunk: &mut NoiseChunk,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    compiled: &mut crate::surface_rules::CompiledSurfaceRule,
    system: &SurfaceSystem,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
    trace: Option<&mut Vec<CarveRun>>,
) -> CarvingMask {
    let stage_t0 = crate::chunkgen::cache::timing_enabled().then(Instant::now);
    let ctx = WorldGenerationContext { min_gen_y: chunk.gen_min_y, gen_depth: chunk.gen_depth, sea_level: system.get_sea_level() };
    // `new CarvingMask(context.getMinGenY() + 1, maxY)` with
    // `maxY = minGenY + genDepth - 1 - protectedBlocksOnTop` and
    // `protectedBlocksOnTop = chunk.isUpgrading()? 0: 7`
    // (generated chunks are never upgrading).
    let max_y = ctx.min_gen_y + ctx.gen_depth - 1 - 7;
    let mut mask = CarvingMask::new(ctx.min_gen_y + 1, max_y);
    let pos = (chunk.chunk_x, chunk.chunk_z);
    if trace.is_none()
        && let Some((source, row)) = index::uniform_source(biome_source, carvers_by_biome)
    {
        let queries = index::prime_biomes(source, sampler, biome_cache, pos);
        if stage_t0.is_some() {
            crate::chunkgen::cache::record_indexed_carvers(queries);
        }
        rs.carver_local.pages.replay(&rs.carver_cache, seed, row, ctx, pos, &mut mask);
    } else {
        scan_sources(rs, seed, ctx, pos, biome_source, sampler, biome_cache, carvers_by_biome, trace, &mut mask);
    }
    if !mask.is_empty() {
        let mut env = CarvingEnv {
            rs,
            system,
            compiled,
            biome_source,
            sampler,
            biome_cache,
            noise_chunk,
        };
        apply_carving_mask(&mut env, chunk, &mask);
    }
    if let Some(t0) = stage_t0 {
        crate::chunkgen::cache::record_carver_stage(t0.elapsed().as_nanos() as u64);
    }
    mask
}

/// Original ordered scan for traces, overlays and biome-dependent lists.
/// The cached and direct variants also provide independent differential oracles.
#[allow(clippy::too_many_arguments)]
fn scan_sources(
    rs: &mut RandomState,
    seed: i64,
    ctx: WorldGenerationContext,
    (pos_x, pos_z): (i32, i32),
    biome_source: &BiomeSource,
    sampler: &Sampler,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
    mut trace: Option<&mut Vec<CarveRun>>,
    mask: &mut CarvingMask,
) {
    let mut random = WorldgenRandom::new(RandomSource::create(0));

    for dx in -8..=8 {
        for dz in -8..=8 {
            let source_x = pos_x + dx;
            let source_z = pos_z + dz;
            // `carverCenterChunk.carverBiome` (250-251`): biome at the source chunk's min-block quart, y=0.
            // The table is indexed directly by the (overlaid) synced biome id:
            // cloning the 17×17 lookups' lists cost one `Vec` (and the string
            // hash of the biome name) per source chunk.
            let biome = biome_cache.source_noise_biome(biome_source, sampler, source_x * 4, 0, source_z * 4);
            // The biome id indexes the dense table directly: it comes from the
            // same (overlaid) synced registry the table is sized to, so an
            // out-of-range id is an id-space mismatch — a port bug, not data.
            // Fail loudly in tests instead of silently carving nothing
            // ( reads the biome's own
            // list; vanilla's registry id space and biome source can never
            // disagree). Release output is unchanged.
            debug_assert!(
                (biome as usize) < carvers_by_biome.len(),
                "carver biome id {biome} outside the dense table of {} rows",
                carvers_by_biome.len()
            );
            let carvers = carvers_by_biome.get(biome as usize).map_or(&[][..], Vec::as_slice);
            for (index, carver) in carvers.iter().enumerate() {
                random.set_large_feature_seed(seed.wrapping_add(index as i64), source_x, source_z);
                if carver.is_start_chunk(&mut random) {
                    if trace.is_none() {
                        let key = CarverPlanKey {
                            seed,
                            config_hash: carver.config_hash(),
                            source_x,
                            source_z,
                            index: index as u16,
                            min_gen_y: ctx.min_gen_y as i16,
                            gen_depth: ctx.gen_depth as i16,
                            sea_level: ctx.sea_level as i16,
                        };
                        if let Some(plan) = rs.carver_local.get_or_plan_overlapping(
                            &rs.carver_cache,
                            key,
                            pos_x,
                            pos_z,
                            carver,
                            ctx,
                            &mut random,
                        ) {
                            plan.replay((pos_x, pos_z), mask);
                        }
                        continue;
                    }
                    let before = trace.as_ref().map(|_| mask.to_array());
                    mask.log = trace.as_ref().map(|_| Vec::new());
                    let carved = carver.carve(
                        ctx,
                        &mut random,
                        (pos_x, pos_z),
                        (source_x, source_z),
                        mask,
                    );
                    if let (Some(t), Some(before)) = (trace.as_mut(), before) {
                        let after = mask.to_array();
                        let mut added = Vec::new();
                        for (w, (b, a)) in before.iter().zip(after.iter()).enumerate() {
                            let mut diff = a & !b;
                            while diff != 0 {
                                let bit = diff.trailing_zeros() as i32;
                                diff &= diff - 1;
                                added.push((w * 64) as i32 + bit);
                            }
                        }
                        t.push(CarveRun {
                            source_x,
                            source_z,
                            index: index as i32,
                            carver: carver.id.clone(),
                            started: true,
                            carved,
                            mask_added: added,
                            mask_set_order: mask.log.take().unwrap_or_default(),
                        });
                    }
                } else if let Some(t) = trace.as_mut() {
                    t.push(CarveRun {
                        source_x,
                        source_z,
                        index: index as i32,
                        carver: carver.id.clone(),
                        started: false,
                        carved: false,
                        mask_added: Vec::new(),
                        mask_set_order: Vec::new(),
                    });
                }
            }
        }
    }
}

// --------------------------------------------------------- experimental Turbo ravines-only carver

/// Fast canyon-only carver pass (`minecraft:canyon` ravines, skipping legacy pre-1.18
/// worm cave carvers) used strictly by [`crate::WorldgenProfile::Turbo`] where 1.18+
/// cheese/spaghetti/noodle noise caves + aquifers already provide the cavern network.
///
/// Shares the exact `CarverCache` / `CarverLocalCache` and `apply_carving_mask` with
/// Vanilla while allocating [`CarvingMask`] lazily only on ravine-overlapping chunks.
#[allow(clippy::too_many_arguments)]
pub fn apply_canyon_carvers(
    rs: &mut RandomState,
    seed: i64,
    chunk: &mut ProtoChunkSections,
    noise_chunk: &mut NoiseChunk,
    biome_source: &BiomeSource,
    sampler: &Sampler,
    compiled: &mut crate::surface_rules::CompiledSurfaceRule,
    system: &SurfaceSystem,
    biome_cache: &mut BiomePaletteCache,
    carvers_by_biome: &[Vec<ConfiguredCarver>],
) -> Option<CarvingMask> {
    let stage_t0 = crate::chunkgen::cache::timing_enabled().then(Instant::now);

    let mut uniform_slot: Option<(usize, f32)> = None;
    let mut uniform_ok = true;
    let mut has_any_canyon = false;
    for row in carvers_by_biome {
        for (idx, carver) in row.iter().enumerate() {
            if matches!(carver.kind, CarverKind::Canyon(_)) {
                has_any_canyon = true;
                match uniform_slot {
                    None => uniform_slot = Some((idx, carver.probability)),
                    Some((u_idx, u_prob))
                        if u_idx == idx && u_prob.to_bits() == carver.probability.to_bits() => {}
                    Some(_) => {
                        uniform_ok = false;
                        break;
                    }
                }
            }
        }
        if !uniform_ok {
            break;
        }
    }
    if !has_any_canyon {
        if let Some(t0) = stage_t0 {
            crate::chunkgen::cache::record_carver_stage(t0.elapsed().as_nanos() as u64);
        }
        return None;
    }

    let mut random = WorldgenRandom::new(RandomSource::create(0));
    let ctx = WorldGenerationContext {
        min_gen_y: chunk.gen_min_y,
        gen_depth: chunk.gen_depth,
        sea_level: system.get_sea_level(),
    };
    let max_y = ctx.min_gen_y + ctx.gen_depth - 1 - 7;
    let mut mask: Option<CarvingMask> = None;
    let pos_x = chunk.chunk_x;
    let pos_z = chunk.chunk_z;
    let carver_cache = Arc::clone(&rs.carver_cache);

    if let (true, Some((slot_idx, slot_prob))) = (uniform_ok, uniform_slot) {
        let seed_offset = seed.wrapping_add(slot_idx as i64);
        for dx in -8..=8 {
            let source_x = pos_x + dx;
            for dz in -8..=8 {
                let source_z = pos_z + dz;
                random.set_large_feature_seed(seed_offset, source_x, source_z);
                if random.next_float() > slot_prob {
                    continue;
                }
                let biome = biome_cache.source_noise_biome(
                    biome_source,
                    sampler,
                    source_x * 4,
                    0,
                    source_z * 4,
                );
                let Some(carver) = carvers_by_biome
                    .get(biome as usize)
                    .and_then(|v| v.get(slot_idx))
                else {
                    continue;
                };
                if !matches!(carver.kind, CarverKind::Canyon(_)) {
                    continue;
                }
                let key = CarverPlanKey {
                    seed,
                    config_hash: carver.config_hash(),
                    source_x,
                    source_z,
                    index: slot_idx as u16,
                    min_gen_y: ctx.min_gen_y as i16,
                    gen_depth: ctx.gen_depth as i16,
                    sea_level: ctx.sea_level as i16,
                };
                if let Some(plan) = rs.carver_local.get_or_plan_overlapping(
                    &carver_cache,
                    key,
                    pos_x,
                    pos_z,
                    carver,
                    ctx,
                    &mut random,
                ) {
                    let m = mask.get_or_insert_with(|| CarvingMask::new(ctx.min_gen_y + 1, max_y));
                    plan.replay((pos_x, pos_z), m);
                }
            }
        }
    } else {
        for dx in -8..=8 {
            let source_x = pos_x + dx;
            for dz in -8..=8 {
                let source_z = pos_z + dz;
                let biome = biome_cache.source_noise_biome(
                    biome_source,
                    sampler,
                    source_x * 4,
                    0,
                    source_z * 4,
                );
                let carvers = carvers_by_biome
                    .get(biome as usize)
                    .map_or(&[][..], Vec::as_slice);
                for (index, carver) in carvers.iter().enumerate() {
                    if !matches!(carver.kind, CarverKind::Canyon(_)) {
                        continue;
                    }
                    random.set_large_feature_seed(seed.wrapping_add(index as i64), source_x, source_z);
                    if carver.is_start_chunk(&mut random) {
                        let key = CarverPlanKey {
                            seed,
                            config_hash: carver.config_hash(),
                            source_x,
                            source_z,
                            index: index as u16,
                            min_gen_y: ctx.min_gen_y as i16,
                            gen_depth: ctx.gen_depth as i16,
                            sea_level: ctx.sea_level as i16,
                        };
                        if let Some(plan) = rs.carver_local.get_or_plan_overlapping(
                            &carver_cache,
                            key,
                            pos_x,
                            pos_z,
                            carver,
                            ctx,
                            &mut random,
                        ) {
                            let m = mask
                                .get_or_insert_with(|| CarvingMask::new(ctx.min_gen_y + 1, max_y));
                            plan.replay((pos_x, pos_z), m);
                        }
                    }
                }
            }
        }
    }

    if let Some(ref m) = mask {
        if !m.is_empty() {
            let mut env = CarvingEnv {
                rs,
                system,
                compiled,
                biome_source,
                sampler,
                biome_cache,
                noise_chunk,
            };
            apply_carving_mask(&mut env, chunk, m);
        }
    }
    if let Some(t0) = stage_t0 {
        crate::chunkgen::cache::record_carver_stage(t0.elapsed().as_nanos() as u64);
    }
    mask
}

// --------------------------------------------------------- embedded table

/// `Biome.getCarvers` for every vanilla biome as a dense table indexed by
/// the synced biome id, from the embedded `worldgen/biome` +
/// `worldgen/carver` assets (the no-datapack case; a datapack overlay (W11)
/// builds the same dense table in `Overlay::from_set`). `applyCarvers` reads
/// the source biome's list for every chunk of the 17×17 neighborhood, so the
/// table is indexed, never re-cloned.
pub fn embedded_carver_table() -> &'static [Vec<ConfiguredCarver>] {
    static TABLE: std::sync::LazyLock<Vec<Vec<ConfiguredCarver>>> = std::sync::LazyLock::new(|| {
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced minecraft:worldgen/biome missing");
        let mut table = vec![Vec::new(); names.len()];
        for name in crate::biome_source::biome_ids() {
            let carvers = crate::biome_source::biome_carver_ids(name)
                .iter()
                .filter_map(|id| {
                    let json = crate::biome_source::configured_carver_json(id)?;
                    let v: Value = serde_json::from_str(json).ok()?;
                    // Embedded assets are build-time data: a parse failure
                    // here is a port bug, not a datapack error.
                    Some(parse_configured_carver(&v).unwrap_or_else(|why| {
                        panic!("embedded carver {id}: {why}")
                    }))
                })
                .collect::<Vec<_>>();
            let index = mc_data::synced::biome_id(name).expect("embedded biome in synced registry");
            table[index as usize] = carvers;
        }
        table
    });
    &TABLE
}

#[cfg(test)]
mod anchor_sea_level_tests {
    use super::*;
    use mc_random::RandomSource;

    /// A carver height written as `{"relative_to_sea_level": n}` samples
    /// `seaLevel() + n`; before the fix the
    /// parser panicked on it.
    #[test]
    fn relative_to_sea_level_height_provider_samples_sea_level() {
        let provider = HeightProvider::parse(&serde_json::json!({"relative_to_sea_level": 4}))
            .expect("anchor");
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        assert_eq!(provider.sample(&mut random, -64, 384, 63), 67);
    }

    /// `ConfiguredCarver` carries no `Debug`; a small helper reports the error.
    fn carver_error(doc: &serde_json::Value) -> String {
        match parse_configured_carver(doc) {
            Ok(_) => panic!("expected a load error, got a parsed carver"),
            Err(why) => why,
        }
    }

    /// A carver document with an unknown anchor shape is a reported error, not
    /// a panic.
    #[test]
    fn bad_anchor_in_a_carver_document_is_reported() {
        let doc = serde_json::json!({
            "type": "minecraft:cave",
            "probability": 0.15,
            "y": {"bogus_anchor": 5},
            "count": 2,
            "thickness": 1.0,
            "room_vertical_radius_multiplier": 1.0,
            "horizontal_radius_multiplier": 1.0,
            "vertical_radius_multiplier": 1.0,
            "floor_level": 0.7
        });
        let why = carver_error(&doc);
        assert!(why.contains("vertical anchor"), "reason names the field: {why}");
        assert!(why.contains("`y`"), "reason names the field: {why}");
    }

    /// A carver document missing a required field is reported, not asserted on
    /// (vanilla's codecs have no default).
    #[test]
    fn missing_carver_field_is_reported() {
        let doc = serde_json::json!({"type": "minecraft:cave", "probability": 0.15});
        let why = carver_error(&doc);
        assert!(why.contains("`y`") || why.contains("`count`"), "reason: {why}");
    }

    /// Item-2 regression: the dense `embedded_carver_table` answers exactly
    /// what the name-keyed lookup answered — for every synced biome id, the
    /// same carver ids in the same order as the biome's `carvers` JSON list.
    #[test]
    fn embedded_carver_table_matches_per_biome_json_lists() {
        let table = embedded_carver_table();
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced biome registry");
        assert_eq!(table.len(), names.len());
        let mut non_empty = 0;
        for (index, name) in names.iter().enumerate() {
            // Oracle: the biome's `carvers` id list re-parsed entry by entry
            // (`probability` is the one plain scalar every carver document
            // carries; `.to_bits()` equality pins row order and content).
            let expected: Vec<f32> = crate::biome_source::biome_carver_ids(name)
                .iter()
                .filter_map(|id| {
                    let json = crate::biome_source::configured_carver_json(id)?;
                    let v: Value = serde_json::from_str(json).ok()?;
                    Some(parse_configured_carver(&v).ok()?.probability)
                })
                .collect();
            let got: Vec<f32> = table[index].iter().map(|c| c.probability).collect();
            assert_eq!(
                got.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
                expected.iter().map(|p| p.to_bits()).collect::<Vec<_>>(),
                "biome {name}"
            );
            non_empty += usize::from(!got.is_empty());
        }
        assert!(non_empty > 10, "overworld biomes carry carvers: {non_empty} non-empty rows");
    }

    /// Item-2-note regression: every synced biome id — every value
    /// `source_noise_biome` can return in the vanilla id space — is inside the
    /// dense carver table, so the `debug_assert!` in `apply_carvers_traced`
    /// never fires for real data.
    #[test]
    fn every_synced_biome_id_is_inside_the_dense_carver_table() {
        let table = embedded_carver_table();
        let names = mc_data::synced::REGISTRIES
            .iter()
            .find(|(n, _)| *n == "minecraft:worldgen/biome")
            .map(|(_, entries)| *entries)
            .expect("synced biome registry");
        for name in crate::biome_source::biome_ids() {
            let id = mc_data::synced::biome_id(name).expect("embedded biome in synced registry");
            assert!(
                (id as usize) < table.len(),
                "biome {name} id {id} outside the dense table of {} rows",
                table.len()
            );
        }
        assert_eq!(table.len(), names.len(), "the table covers the whole synced id space");
    }

    /// `EG8` parity: cached `CarverPlan` replay produces the exact same `CarvingMask`
    /// words as direct `ConfiguredCarver::carve` across a 5×5 neighborhood of chunks.
    #[test]
    fn carver_plan_cache_matches_direct_carve_bit_exact() {
        let table = embedded_carver_table();
        let rs = RandomState::create("minecraft:overworld", 332303982);
        let sampler = Sampler::from_router(rs.router());
        let biome_source = BiomeSource::from_preset("minecraft:overworld");
        let mut biome_cache = BiomePaletteCache::new();
        let ctx = WorldGenerationContext { min_gen_y: -64, gen_depth: 384, sea_level: 63 };
        let max_y = ctx.min_gen_y + ctx.gen_depth - 1 - 7;
        let cache = CarverCache::new();
        let mut rng_direct = WorldgenRandom::new(RandomSource::create(0));
        let mut rng_cached = WorldgenRandom::new(RandomSource::create(0));
        let mut non_empty_chunks = 0usize;

        for pos_x in -2..=2 {
            for pos_z in -2..=2 {
                let mut mask_direct = CarvingMask::new(ctx.min_gen_y + 1, max_y);
                let mut mask_cached = CarvingMask::new(ctx.min_gen_y + 1, max_y);
                for dx in -8..=8 {
                    for dz in -8..=8 {
                        let source_x = pos_x + dx;
                        let source_z = pos_z + dz;
                        let biome = biome_cache.source_noise_biome(
                            &biome_source,
                            &sampler,
                            source_x * 4,
                            0,
                            source_z * 4,
                        );
                        let carvers = table.get(biome as usize).map_or(&[][..], Vec::as_slice);
                        for (index, carver) in carvers.iter().enumerate() {
                            rng_direct.set_large_feature_seed(rs.seed + index as i64, source_x, source_z);
                            if carver.is_start_chunk(&mut rng_direct) {
                                carver.carve(
                                    ctx,
                                    &mut rng_direct,
                                    (pos_x, pos_z),
                                    (source_x, source_z),
                                    &mut mask_direct,
                                );
                            }
                            rng_cached.set_large_feature_seed(rs.seed + index as i64, source_x, source_z);
                            if carver.is_start_chunk(&mut rng_cached) {
                                let key = CarverPlanKey {
                                    seed: rs.seed,
                                    config_hash: carver.config_hash(),
                                    source_x,
                                    source_z,
                                    index: index as u16,
                                    min_gen_y: ctx.min_gen_y as i16,
                                    gen_depth: ctx.gen_depth as i16,
                                    sea_level: ctx.sea_level as i16,
                                };
                                if let Some(plan) = cache.get_overlapping(
                                    key,
                                    pos_x,
                                    pos_z,
                                    carver,
                                    ctx,
                                    &mut rng_cached,
                                ) {
                                    plan.replay((pos_x, pos_z), &mut mask_cached);
                                }
                            }
                        }
                    }
                }
                if !mask_direct.is_empty() {
                    non_empty_chunks += 1;
                }
                assert_eq!(
                    mask_cached.words(),
                    mask_direct.words(),
                    "carver plan mismatch at chunk ({pos_x}, {pos_z})"
                );
            }
        }
        assert!(non_empty_chunks > 0, "expected at least one carved chunk");
    }
}

#[cfg(test)]
mod local_front_tests {
    use super::*;

    fn test_key(source_x: i32, source_z: i32, index: u16) -> CarverPlanKey {
        CarverPlanKey {
            seed: 332303982,
            config_hash: 0x1234_5678_9ABC_DEF0,
            source_x,
            source_z,
            index,
            min_gen_y: -64,
            gen_depth: 384,
            sea_level: 63,
        }
    }

    fn dummy_plan() -> Arc<CarverPlan> {
        Arc::new(CarverPlan {
            aabb: ChunkAabb { min_cx: 0, max_cx: 0, min_cz: 0, max_cz: 0 },
            kind: CarverPlanKind::Cave(Vec::new()),
        })
    }

    fn cave_test_config() -> ConfiguredCarver {
        let doc = serde_json::json!({
            "type": "minecraft:cave",
            "probability": 1.0,
            "y": {"type": "minecraft:uniform", "min_inclusive": {"absolute": -40},
                  "max_inclusive": {"absolute": 40}},
            "count": 30,
            "thickness": 1.0,
            "room_vertical_radius_multiplier": 1.0,
            "horizontal_radius_multiplier": 1.0,
            "vertical_radius_multiplier": 1.0,
            "floor_level": -0.7
        });
        parse_configured_carver(&doc).expect("cave carver doc parses")
    }

    const TEST_CTX: WorldGenerationContext =
        WorldGenerationContext { min_gen_y: -64, gen_depth: 384, sea_level: 63 };

    /// Two distinct keys placed in the same direct-mapped slot must never
    /// alias: the second insert evicts the first, and a lookup for the
    /// evicted key misses instead of returning the wrong plan.
    #[test]
    fn slot_collision_never_aliases_a_plan() {
        // Deterministic search for a colliding pair (1024 slots; a few
        // dozen probes by birthday).
        let mut seen: std::collections::HashMap<usize, CarverPlanKey> = std::collections::HashMap::new();
        let (a, b) = (0..100_000)
            .map(|x| test_key(x, 7, 0))
            .fold(None, |found, k| {
                if found.is_some() {
                    return found;
                }
                match seen.get(&CarverLocalCache::slot_idx(&k)) {
                    Some(&prev) if prev != k => Some((prev, k)),
                    _ => {
                        seen.insert(CarverLocalCache::slot_idx(&k), k);
                        None
                    }
                }
            })
            .expect("a colliding key pair exists within 100k probes");
        assert_eq!(CarverLocalCache::slot_idx(&a), CarverLocalCache::slot_idx(&b));
        assert_ne!(a, b);

        let plan_a = dummy_plan();
        let plan_b = dummy_plan();
        let mut local = CarverLocalCache::new();
        local.insert(a, 1, 0, Arc::clone(&plan_a));
        assert!(local.get_ref(&b, 1, 0).is_none(), "colliding key B must miss, not alias A's plan");
        local.insert(b, 1, 0, Arc::clone(&plan_b));
        assert!(local.get_ref(&a, 1, 0).is_none(), "evicted key A must miss after B took the slot");
        let hit = local.get_ref(&b, 1, 0).expect("B still resident");
        assert!(Arc::ptr_eq(hit, &plan_b), "hit returns B's own plan");
        assert_eq!(local.stats(), (1, 2));
    }

    /// Full-tag safety: a different seed/config/index with the same source
    /// chunk is a different plan — even if it lands in the same slot, the
    /// tag comparison is what decides, so a hand-placed entry under one
    /// key never satisfies a lookup for another.
    #[test]
    fn different_key_fields_never_hit() {
        let mut local = CarverLocalCache::new();
        let base = test_key(3, -5, 1);
        let plan = dummy_plan();
        local.insert(base, 1, 0, Arc::clone(&plan));
        for other in [
            CarverPlanKey { seed: base.seed + 1, ..base },
            CarverPlanKey { config_hash: base.config_hash ^ 1, ..base },
            CarverPlanKey { index: base.index + 1, ..base },
            CarverPlanKey { min_gen_y: base.min_gen_y + 1, ..base },
            CarverPlanKey { gen_depth: base.gen_depth - 1, ..base },
            CarverPlanKey { sea_level: base.sea_level + 1, ..base },
        ] {
            // Force the other key into base's slot to isolate the tag check
            // from placement: if it still misses, the tag did the work.
            let idx = CarverLocalCache::slot_idx(&other);
            local.slots[idx] = Some(CarverLocalSlot {
                key: base,
                cache_id: 1,
                epoch: 0,
                plan: Arc::clone(&plan),
            });
            assert!(local.get_ref(&other, 1, 0).is_none(), "{other:?} must not hit base's entry");
        }
    }

    /// Stale-epoch and wrong-owner entries miss: after the shared cache is
    /// cleared (epoch bump) or a different cache is asked about (id
    /// mismatch), a previously inserted local entry must not be served.
    #[test]
    fn stale_epoch_and_wrong_owner_miss() {
        let shared = CarverCache::new();
        let mut local = CarverLocalCache::new();
        let key = test_key(1, 2, 0);
        let plan = dummy_plan();
        local.insert(key, shared.cache_id(), shared.epoch(), Arc::clone(&plan));
        assert!(local.get_ref(&key, shared.cache_id(), shared.epoch()).is_some());

        // Wrong owner id (a different cache instance, same epoch number).
        assert!(local.get_ref(&key, shared.cache_id() + 1_000_000, shared.epoch()).is_none());

        // Maintenance clear bumps the epoch: the same entry is now stale.
        assert_eq!(shared.clear_and_shrink(), 0, "nothing was inserted into the shared cache");
        assert!(local.get_ref(&key, shared.cache_id(), shared.epoch()).is_none(), "pre-clear entry must miss");
        let (_, misses) = local.stats();
        assert_eq!(misses, 2);
    }

    /// End to end through a real carver config: first
    /// `get_or_plan_overlapping` builds into the shared cache, the second
    /// is a local hit (no rebuild), a shared clear forces a rebuild on
    /// the next lookup, and the rebuilt plan replays to the same mask as
    /// the direct carve.
    #[test]
    fn local_front_serves_rebuilds_and_replay_after_clear() {
        let doc = serde_json::json!({
            "type": "minecraft:cave",
            "probability": 1.0,
            "y": {"type": "minecraft:uniform", "min_inclusive": {"absolute": -40},
                  "max_inclusive": {"absolute": 40}},
            "count": 30,
            "thickness": 1.0,
            "room_vertical_radius_multiplier": 1.0,
            "horizontal_radius_multiplier": 1.0,
            "vertical_radius_multiplier": 1.0,
            "floor_level": -0.7
        });
        let config = parse_configured_carver(&doc).expect("cave carver doc parses");
        let ctx = WorldGenerationContext { min_gen_y: -64, gen_depth: 384, sea_level: 63 };
        let shared = CarverCache::new();
        let mut local = CarverLocalCache::new();
        let key = test_key(0, 0, 0);
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));

        // First lookup: local miss -> shared build.
        let p1 = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, ctx, &mut random)
            .expect("the plan overlaps its source chunk");
        assert_eq!(shared.len(), 1);
        assert_eq!(local.stats(), (0, 1));
        // Second: local hit, same Arc, shared untouched.
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let p2 = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, ctx, &mut random)
            .expect("the plan overlaps its source chunk");
        assert!(Arc::ptr_eq(&p1, &p2));
        assert_eq!(local.stats(), (1, 1));

        // Replay parity for the locally served plan at its source chunk.
        let max_y = ctx.min_gen_y + ctx.gen_depth - 1 - 7;
        let mut mask_local = CarvingMask::new(ctx.min_gen_y + 1, max_y);
        if p2.overlaps(0, 0) {
            p2.replay((0, 0), &mut mask_local);
        }

        // Shared clear: epoch bump makes the local entry stale; the next
        // lookup rebuilds (new Arc) and replays identically.
        assert_eq!(shared.clear_and_shrink(), 1);
        assert_eq!(shared.len(), 0);
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let p3 = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, ctx, &mut random)
            .expect("the rebuilt plan overlaps its source chunk");
        assert!(!Arc::ptr_eq(&p1, &p3), "post-clear plan is rebuilt, not the stale local Arc");
        assert_eq!(shared.len(), 1);
        let mut mask_rebuilt = CarvingMask::new(ctx.min_gen_y + 1, max_y);
        if p3.overlaps(0, 0) {
            p3.replay((0, 0), &mut mask_rebuilt);
        }
        assert_eq!(mask_rebuilt.words(), mask_local.words());
        assert!(!mask_local.is_empty(), "the test carver carves something at its source chunk");
    }

    /// The front cache is bounded: inserting many distinct keys never
    /// grows it past `CARVER_LOCAL_SLOTS` occupied slots.
    #[test]
    fn local_front_stays_bounded() {
        let mut local = CarverLocalCache::new();
        let plan = dummy_plan();
        for n in 0..(CARVER_LOCAL_SLOTS as i32 * 4) {
            local.insert(test_key(n, n * 3, (n % 5) as u16), 1, 0, Arc::clone(&plan));
        }
        assert!(local.len() <= CARVER_LOCAL_SLOTS);
        // Direct-mapped collisions may leave unused slots. Verify every
        // occupied slot against its last writer, not a fullness assumption.
        let mut expected = vec![None; CARVER_LOCAL_SLOTS];
        for n in 0..(CARVER_LOCAL_SLOTS as i32 * 4) {
            let key = test_key(n, n * 3, (n % 5) as u16);
            expected[CarverLocalCache::slot_idx(&key)] = Some(key);
        }
        assert_eq!(local.len(), expected.iter().flatten().count());
        for key in expected.into_iter().flatten() {
            assert!(Arc::ptr_eq(local.get_ref(&key, 1, 0).unwrap(), &plan));
        }
    }

    /// A non-overlapping local hit returns `None` without cloning or
    /// dropping the plan `Arc` (strong count unchanged), while still
    /// counting as a hit and leaving the shared cache untouched. An
    /// overlapping hit clones exactly once.
    #[test]
    fn non_overlapping_local_hit_neither_clones_nor_drops_the_plan() {
        let config = cave_test_config();
        let shared = CarverCache::new();
        let mut local = CarverLocalCache::new();
        let key = test_key(0, 0, 0);
        // The dummy plan's AABB covers only chunk (0, 0).
        let plan = dummy_plan();
        local.insert(key, shared.cache_id(), shared.epoch(), Arc::clone(&plan));
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));

        let before = Arc::strong_count(&plan);
        assert!(
            local
                .get_or_plan_overlapping(&shared, key, 9, -9, &config, TEST_CTX, &mut random)
                .is_none(),
            "chunk (9, -9) is outside the dummy plan's AABB"
        );
        assert_eq!(
            Arc::strong_count(&plan),
            before,
            "non-overlapping hit must not clone/drop the Arc"
        );
        assert_eq!(local.stats(), (1, 0), "counted as a local hit");
        assert_eq!(shared.len(), 0, "shared cache untouched on a local hit");

        let hit = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, TEST_CTX, &mut random)
            .expect("chunk (0, 0) overlaps the dummy plan's AABB");
        assert!(Arc::ptr_eq(&hit, &plan));
        assert_eq!(Arc::strong_count(&plan), before + 1, "overlapping hit clones once");
        drop(hit);
        assert_eq!(Arc::strong_count(&plan), before);
        assert_eq!(local.stats(), (2, 0));
    }

    /// A miss for a far-away target still builds and populates both caches
    /// (only the returned handle is withheld), so the next lookup for the
    /// same source is a local hit that neither rebuilds nor clones. After
    /// a shared clear (epoch bump) the stale local entry misses again and
    /// the rebuilt plan is a different `Arc` replaying the same mask.
    #[test]
    fn non_overlapping_miss_populates_caches_and_stale_epoch_misses() {
        let config = cave_test_config();
        let shared = CarverCache::new();
        let mut local = CarverLocalCache::new();
        let key = test_key(0, 0, 0);
        let mut random = WorldgenRandom::new(RandomSource::create(0));

        // First lookup from a far target: local miss -> shared build, but
        // the plan cannot reach chunk (1000, 1000) (tunnels are a few
        // hundred blocks long), so nothing is returned.
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        assert!(
            local
                .get_or_plan_overlapping(&shared, key, 1000, 1000, &config, TEST_CTX, &mut random)
                .is_none()
        );
        assert_eq!(local.stats(), (0, 1));
        assert_eq!(shared.len(), 1, "the build populated the shared cache");

        // The same source at its own chunk now hits locally (populated by
        // the non-overlapping miss above) and returns the built plan.
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let p1 = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, TEST_CTX, &mut random)
            .expect("the plan overlaps its source chunk");
        assert_eq!(local.stats(), (1, 1), "served from the local front, not rebuilt");
        assert_eq!(shared.len(), 1);

        // A further non-overlapping hit clones/drops nothing.
        let before = Arc::strong_count(&p1);
        assert!(
            local
                .get_or_plan_overlapping(&shared, key, 1000, 1000, &config, TEST_CTX, &mut random)
                .is_none()
        );
        assert_eq!(Arc::strong_count(&p1), before);
        assert_eq!(local.stats(), (2, 1));

        // Shared clear: epoch bump makes the local entry stale; the next
        // lookup misses, rebuilds under the new epoch, and returns a new
        // Arc (the stale local Arc is displaced, not served).
        assert_eq!(shared.clear_and_shrink(), 1);
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        assert!(
            local
                .get_or_plan_overlapping(&shared, key, 1000, 1000, &config, TEST_CTX, &mut random)
                .is_none(),
            "stale-epoch entry must miss even for a non-overlapping target"
        );
        assert_eq!(local.stats(), (2, 2));
        assert_eq!(shared.len(), 1, "rebuild repopulated the shared cache");
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let p2 = local
            .get_or_plan_overlapping(&shared, key, 0, 0, &config, TEST_CTX, &mut random)
            .expect("the rebuilt plan overlaps its source chunk");
        assert!(!Arc::ptr_eq(&p1, &p2), "post-clear plan is rebuilt, not the stale local Arc");
        assert_eq!(local.stats(), (3, 2));
    }

    /// The shared cache itself: a non-overlapping hit returns `None`
    /// without cloning/dropping the stored `Arc`.
    #[test]
    fn non_overlapping_shared_hit_neither_clones_nor_drops_the_plan() {
        let config = cave_test_config();
        let shared = CarverCache::new();
        let key = test_key(0, 0, 0);
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let p_origin = shared
            .get_overlapping(key, 0, 0, &config, TEST_CTX, &mut random)
            .expect("the plan overlaps its source chunk");
        assert_eq!(shared.len(), 1);

        let before = Arc::strong_count(&p_origin);
        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        assert!(
            shared.get_overlapping(key, 1000, 1000, &config, TEST_CTX, &mut random).is_none(),
            "the built plan cannot reach chunk (1000, 1000)"
        );
        assert_eq!(
            Arc::strong_count(&p_origin),
            before,
            "non-overlapping shared hit must not clone/drop the Arc"
        );

        random.set_large_feature_seed(key.seed, 0, 0);
        assert!(config.is_start_chunk(&mut random));
        let hit = shared
            .get_overlapping(key, 0, 0, &config, TEST_CTX, &mut random)
            .expect("the plan overlaps its source chunk");
        assert!(Arc::ptr_eq(&hit, &p_origin));
        assert_eq!(Arc::strong_count(&p_origin), before + 1, "overlapping hit clones once");
    }

    /// Cache identities are unique per instance (monotonic, never reused),
    /// which is what makes the owner tag collision-safe against address
    /// reuse after a cache is dropped.
    #[test]
    fn cache_ids_are_unique() {
        let a = CarverCache::new();
        let b = CarverCache::new();
        assert_ne!(a.cache_id(), b.cache_id());
        let p = crate::random_state::PrelimCache::new();
        assert_ne!(p.cache_id(), a.cache_id());
        assert_ne!(p.cache_id(), b.cache_id());
    }
}
