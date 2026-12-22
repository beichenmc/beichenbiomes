//! `placement**` (409 lines):
//! structure set placement strategies and their frequency reducers.

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, WorldgenRandom};
use serde_json::Value;

use crate::structure::set::RingPositions;

/// `StructurePlacement.FrequencyReductionMethod` (`StructurePlacement`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrequencyReductionMethod {
    Default,
    LegacyType1,
    LegacyType2,
    LegacyType3,
}

impl FrequencyReductionMethod {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "default" => Self::Default,
            "legacy_type_1" => Self::LegacyType1,
            "legacy_type_2" => Self::LegacyType2,
            "legacy_type_3" => Self::LegacyType3,
            _ => return None,
        })
    }

    /// `FrequencyReductionMethod.shouldGenerate` (`StructurePlacement`).
    pub fn should_generate(
        self,
        seed: i64,
        salt: i32,
        source_x: i32,
        source_z: i32,
        probability: f32,
    ) -> bool {
        match self {
            // `probabilityReducer` (`StructurePlacement`).
            Self::Default => {
                let mut random = WorldgenRandom::new(RandomSource::create(0));
                random.set_large_feature_with_salt(seed, salt, source_x, source_z);
                random.next_float() < probability
            }
            // `legacyPillagerOutpostReducer` (`StructurePlacement`).
            Self::LegacyType1 => {
                let cx = source_x >> 4;
                let cz = source_z >> 4;
                let mut random = WorldgenRandom::new(RandomSource::create(0));
                // `cx ^ cz << 4 ^ seed` with a long seed (`StructurePlacement`).
                random.set_seed((cx as i64) ^ ((cz as i64) << 4) ^ seed);
                random.next_int();
                random.next_int_bound((1.0f32 / probability) as i32) == 0
            }
            // `legacyArbitrarySaltProbabilityReducer` (`StructurePlacement`).
            Self::LegacyType2 => {
                let mut random = WorldgenRandom::new(RandomSource::create(0));
                random.set_large_feature_with_salt(seed, source_x, source_z, 10387320);
                random.next_float() < probability
            }
            // `legacyProbabilityReducerWithDouble` (`StructurePlacement`).
            Self::LegacyType3 => {
                let mut random = WorldgenRandom::new(RandomSource::create(0));
                random.set_large_feature_seed(seed, source_x, source_z);
                random.next_double() < probability as f64
            }
        }
    }
}

/// `StructurePlacement.ExclusionZone` (`StructurePlacement`).
#[derive(Clone, Debug)]
pub struct ExclusionZone {
    /// `other_set` — the referenced structure set id.
    pub other_set: String,
    pub chunk_count: i32,
}

/// `RandomSpreadType` (`RandomSpreadType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RandomSpreadType {
    Linear,
    Triangular,
}

impl RandomSpreadType {
    /// `RandomSpreadType.evaluate` (`RandomSpreadType`).
    pub fn evaluate(self, random: &mut WorldgenRandom, limit: i32) -> i32 {
        match self {
            Self::Linear => random.next_int_bound(limit),
            Self::Triangular => {
                (random.next_int_bound(limit) + random.next_int_bound(limit)) / 2
            }
        }
    }
}

/// The fields shared by every `StructurePlacement` (`StructurePlacement`).
#[derive(Clone, Debug)]
pub struct PlacementBase {
    /// `locate_offset` (`Vec3i.offsetCodec(16)`).
    pub locate_offset: (i32, i32, i32),
    pub frequency_reduction_method: FrequencyReductionMethod,
    pub frequency: f32,
    pub salt: i32,
    pub exclusion_zone: Option<ExclusionZone>,
}

impl PlacementBase {
    /// Parse the common `placementCodec` fields (`StructurePlacement`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let locate_offset = match v.get("locate_offset") {
            None | Some(Value::Null) => (0, 0, 0),
            Some(Value::Number(n)) => {
                let i = n.as_i64().ok_or("locate_offset must be an int")? as i32;
                (i, i, i)
            }
            Some(Value::Array(a)) if a.len() == 3 => {
                let mut o = [0i32; 3];
                for (i, e) in a.iter().enumerate() {
                    o[i] = e.as_i64().ok_or("locate_offset entry must be an int")? as i32;
                }
                (o[0], o[1], o[2])
            }
            Some(other) => return Err(format!("bad locate_offset {other}")),
        };
        let frequency_reduction_method = match v
            .get("frequency_reduction_method")
            .and_then(Value::as_str)
        {
            Some(name) => {
                FrequencyReductionMethod::from_name(name)
                    .ok_or_else(|| format!("unknown frequency_reduction_method {name}"))?
            }
            None => FrequencyReductionMethod::Default,
        };
        let frequency = v.get("frequency").and_then(Value::as_f64).unwrap_or(1.0) as f32;
        let salt = v
            .get("salt")
            .and_then(Value::as_i64)
            .ok_or("placement JSON without `salt`")? as i32;
        let exclusion_zone = match v.get("exclusion_zone") {
            None | Some(Value::Null) => None,
            Some(zone) => Some(ExclusionZone {
                other_set: zone
                    .get("other_set")
                    .and_then(Value::as_str)
                    .ok_or("exclusion_zone without `other_set`")?
                    .to_string(),
                chunk_count: zone
                    .get("chunk_count")
                    .and_then(Value::as_i64)
                    .ok_or("exclusion_zone without `chunk_count`")? as i32,
            }),
        };
        Ok(Self {
            locate_offset,
            frequency_reduction_method,
            frequency,
            salt,
            exclusion_zone,
        })
    }
}

/// `RandomSpreadStructurePlacement` (`RandomSpreadStructurePlacement`).
#[derive(Clone, Debug)]
pub struct RandomSpreadStructurePlacement {
    pub base: PlacementBase,
    pub spacing: i32,
    pub separation: i32,
    pub spread_type: RandomSpreadType,
}

/// `ConcentricRingsStructurePlacement` (`ConcentricRingsStructurePlacement`).
#[derive(Clone, Debug)]
pub struct ConcentricRingsStructurePlacement {
    pub base: PlacementBase,
    pub distance: i32,
    pub spread: i32,
    pub count: i32,
    /// `preferred_biomes` holder set, resolved to synced biome ids.
    pub preferred_biomes: Vec<u16>,
}

/// `StructurePlacement` dispatch (`StructurePlacement`).
#[derive(Clone, Debug)]
pub enum StructurePlacement {
    RandomSpread(RandomSpreadStructurePlacement),
    ConcentricRings(ConcentricRingsStructurePlacement),
}

impl StructurePlacement {
    pub fn base(&self) -> &PlacementBase {
        match self {
            Self::RandomSpread(p) => &p.base,
            Self::ConcentricRings(p) => &p.base,
        }
    }

    /// `StructurePlacement.CODEC` dispatch on `type`
    /// (`StructurePlacement`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .ok_or("placement JSON without `type`")?;
        match ty {
            "minecraft:random_spread" => {
                let base = PlacementBase::from_json(v)?;
                let spacing = v
                    .get("spacing")
                    .and_then(Value::as_i64)
                    .ok_or("random_spread without `spacing`")? as i32;
                let separation = v
                    .get("separation")
                    .and_then(Value::as_i64)
                    .ok_or("random_spread without `separation`")? as i32;
                // `RandomSpreadStructurePlacement.validate`
                // (`RandomSpreadStructurePlacement`).
                if spacing <= separation {
                    return Err("Spacing has to be larger than separation".to_string());
                }
                let spread_type = match v.get("spread_type").and_then(Value::as_str) {
                    Some("triangular") => RandomSpreadType::Triangular,
                    Some("linear") | None => RandomSpreadType::Linear,
                    Some(other) => return Err(format!("unknown spread_type {other}")),
                };
                Ok(Self::RandomSpread(RandomSpreadStructurePlacement {
                    base,
                    spacing,
                    separation,
                    spread_type,
                }))
            }
            "minecraft:concentric_rings" => {
                let base = PlacementBase::from_json(v)?;
                let distance = v
                    .get("distance")
                    .and_then(Value::as_i64)
                    .ok_or("concentric_rings without `distance`")? as i32;
                let spread = v
                    .get("spread")
                    .and_then(Value::as_i64)
                    .ok_or("concentric_rings without `spread`")? as i32;
                let count = v
                    .get("count")
                    .and_then(Value::as_i64)
                    .ok_or("concentric_rings without `count`")? as i32;
                let preferred_biomes = crate::structure::registry::resolve_biome_holder_set(
                    v.get("preferred_biomes")
                        .ok_or("concentric_rings without `preferred_biomes`")?,
                )?;
                Ok(Self::ConcentricRings(ConcentricRingsStructurePlacement {
                    base,
                    distance,
                    spread,
                    count,
                    preferred_biomes,
                }))
            }
            other => Err(format!("unknown structure placement type {other}")),
        }
    }

    /// `StructurePlacement.applyAdditionalChunkRestrictions`
    /// (`StructurePlacement`).
    pub fn apply_additional_chunk_restrictions(
        &self,
        source_x: i32,
        source_z: i32,
        level_seed: i64,
    ) -> bool {
        let base = self.base();
        base.frequency >= 1.0
            || base.frequency_reduction_method.should_generate(
                level_seed,
                base.salt,
                source_x,
                source_z,
                base.frequency,
            )
    }

    /// `StructurePlacement.isPlacementChunk` (`StructurePlacement`).
    ///
    /// The exclusion-zone interaction (`applyInteractionsWithOtherStructures`,
    /// `StructurePlacement`) lives on `StructureState` instead: it
    /// recursively evaluates other sets and needs the whole state.
    pub fn is_placement_chunk(
        &self,
        rings: &RingPositions,
        set_id: &str,
        level_seed: i64,
        source_x: i32,
        source_z: i32,
    ) -> bool {
        match self {
            Self::RandomSpread(p) => {
                let chunk_pos = p.get_potential_structure_chunk(level_seed, source_x, source_z);
                chunk_pos.x == source_x && chunk_pos.z == source_z
            }
            // `ConcentricRingsStructurePlacement.isPlacementChunk`
            // (`ConcentricRingsStructurePlacement`) looks the ring
            // list up by placement identity; here the ring cache is keyed by
            // the owning structure set id.
            Self::ConcentricRings(_) => rings.contains(set_id, source_x, source_z),
        }
    }

    /// `StructurePlacement.getLocatePos` (`StructurePlacement`).
    pub fn get_locate_pos(&self, chunk_pos: ChunkPos) -> BlockPos {
        let (ox, oy, oz) = self.base().locate_offset;
        BlockPos::new(chunk_pos.x * 16 + ox, oy, chunk_pos.z * 16 + oz)
    }
}

impl RandomSpreadStructurePlacement {
    /// Potential structure chunk inside an explicit spacing-grid cell `(spaced_grid_x, spaced_grid_z)`.
    #[inline]
    pub fn potential_chunk_in_grid(&self, seed: i64, spaced_grid_x: i32, spaced_grid_z: i32) -> ChunkPos {
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_with_salt(seed, spaced_grid_x, spaced_grid_z, self.base.salt);
        let limit = self.spacing - self.separation;
        let spread_x = self.spread_type.evaluate(&mut random, limit);
        let spread_z = self.spread_type.evaluate(&mut random, limit);
        ChunkPos::new(
            spaced_grid_x * self.spacing + spread_x,
            spaced_grid_z * self.spacing + spread_z,
        )
    }

    /// `RandomSpreadStructurePlacement.getPotentialStructureChunk`
    /// (`RandomSpreadStructurePlacement`).
    pub fn get_potential_structure_chunk(&self, seed: i64, source_x: i32, source_z: i32) -> ChunkPos {
        let spaced_grid_x = source_x.div_euclid(self.spacing);
        let spaced_grid_z = source_z.div_euclid(self.spacing);
        self.potential_chunk_in_grid(seed, spaced_grid_x, spaced_grid_z)
    }
}
