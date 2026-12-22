//! Entity metadata (`SynchedEntityData` / `ClientboundSetEntityDataPacket`)
//! and the 26.1 `EntityDataSerializers` table. Ports
//! `net.minecraft.network.syncher.EntityDataSerializers` (serializer
//! registration order = wire ids), `SynchedEntityData.DataItem`
//! (`u8 index | VarInt serializerId | value`, terminated by `u8 0xFF`),
//! and `ParticleTypes.STREAM_CODEC` with the parametrized option shapes.

use mc_data::math::{BlockPos, Vec3};
use uuid::Uuid;

use crate::item::{ItemStackTemplate, ResolvableProfile};
use crate::text::Text;
use crate::types::{Direction, VarInt, VarLong, read_utf8, write_utf8};
use crate::{Decode, DecodeError, Encode};

/// One metadata entry: `u8 index` + serializer id (`VarInt`) + value.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityDataItem {
    pub index: u8,
    pub value: EntityDataValue,
}

impl EntityDataItem {
    pub fn new(index: u8, value: EntityDataValue) -> Self {
        EntityDataItem { index, value }
    }
}

/// Serializer ids = registration order in `EntityDataSerializers` static
/// block (EntityDataSerializers). Values cover players, items,
/// arrows and common living entities; mob-specific cosmetic variants
/// (cat/wolf/frog/...) share one shape — a holder registry VarInt — and
/// decode as `VariantHolder`.
#[derive(Debug, Clone, PartialEq)]
pub enum EntityDataValue {
    /// 0 `BYTE`.
    Byte(i8),
    /// 1 `INT` (VarInt).
    Int(i32),
    /// 2 `LONG` (VarLong).
    Long(i64),
    /// 3 `FLOAT`.
    Float(f32),
    /// 4 `STRING` (UTF8, max 32767).
    String(String),
    /// 5 `COMPONENT` (trusted text).
    Component(Box<Text>),
    /// 6 `OPTIONAL_COMPONENT`.
    OptionalComponent(Option<Box<Text>>),
    /// 7 `ITEM_STACK` (optional stack).
    ItemStack(crate::item::Slot),
    /// 8 `BOOLEAN`.
    Boolean(bool),
    /// 9 `ROTATIONS` (3 floats).
    Rotations(f32, f32, f32),
    /// 10 `BLOCK_POS` (packed long).
    BlockPos(BlockPos),
    /// 11 `OPTIONAL_BLOCK_POS`.
    OptionalBlockPos(Option<BlockPos>),
    /// 12 `DIRECTION` (3d-data-order VarInt).
    Direction(Direction),
    /// 13 `OPTIONAL_LIVING_ENTITY_REFERENCE` (optional UUID).
    OptionalLivingEntity(u32, Option<Uuid>),
    /// 14 `BLOCK_STATE` (global id VarInt).
    BlockState(mc_data::block::BlockState),
    /// 15 `OPTIONAL_BLOCK_STATE` (`VarInt 0` = absent, else id).
    OptionalBlockState(Option<mc_data::block::BlockState>),
    /// 16 `PARTICLE`.
    Particle(ParticleOptions),
    /// 17 `PARTICLES` (list).
    Particles(Vec<ParticleOptions>),
    /// 18 `VILLAGER_DATA` (type/profession/level VarInts).
    VillagerData { villager_type: i32, profession: i32, level: i32 },
    /// 19 `OPTIONAL_UNSIGNED_INT` (`VarInt v`: 0 = absent, else v-1).
    OptionalUnsignedInt(Option<u32>),
    /// 20 `POSE` (idMapper VarInt).
    Pose(i32),
    /// 21-32 cosmetic variant holders (cat/chicken/cow/wolf/frog/pig/
    /// zombie-nautilus variants + sound variants): registry VarInts.
    /// `kind` is the serializer id; `holder` the raw registry value.
    VariantHolder { kind: u8, holder: i32 },
    /// 33 `OPTIONAL_GLOBAL_POS` (optional dimension Identifier + BlockPos).
    OptionalGlobalPos(Option<(crate::types::Identifier, BlockPos)>),
    /// 34 `PAINTING_VARIANT` (holder VarInt) — also the armadillo/sniffer/
    /// copper-golem/weathering-copper raw VarInt shapes below.
    PaintingVariant(i32),
    /// 35 `SNIFFER_STATE` (VarInt).
    SnifferState(i32),
    /// 36 `ARMADILLO_STATE` (VarInt).
    ArmadilloState(i32),
    /// 37 `COPPER_GOLEM_STATE` (VarInt).
    CopperGolemState(i32),
    /// 38 `WEATHERING_COPPER_STATE` (VarInt).
    WeatheringCopperState(i32),
    /// 39 `VECTOR3` (3 floats).
    Vector3(f32, f32, f32),
    /// 40 `QUATERNION` (4 floats).
    Quaternion(f32, f32, f32, f32),
    /// 41 `RESOLVABLE_PROFILE` (player head data).
    ResolvableProfile(Box<ResolvableProfile>),
    /// 42 `HUMANOID_ARM` (`0` left, `1` right).
    HumanoidArm(i32),
    /// 43 `DYE_COLOR` (`DyeColor.STREAM_CODEC`, idMapper VarInt, `0..=15`).
    DyeColor(i32),
}

impl EntityDataValue {
    /// The serializer id for this value (`EntityDataSerializers`
    /// registration order, EntityDataSerializers; generated
    /// as `mc_data::entity_data::serializer`).
    pub fn serializer_id(&self) -> u8 {
        use mc_data::entity_data::serializer;
        match self {
            Self::Byte(_) => serializer::BYTE as u8,
            Self::Int(_) => serializer::INT as u8,
            Self::Long(_) => serializer::LONG as u8,
            Self::Float(_) => serializer::FLOAT as u8,
            Self::String(_) => serializer::STRING as u8,
            Self::Component(_) => serializer::COMPONENT as u8,
            Self::OptionalComponent(_) => serializer::OPTIONAL_COMPONENT as u8,
            Self::ItemStack(_) => serializer::ITEM_STACK as u8,
            Self::Boolean(_) => serializer::BOOLEAN as u8,
            Self::Rotations(..) => serializer::ROTATIONS as u8,
            Self::BlockPos(_) => serializer::BLOCK_POS as u8,
            Self::OptionalBlockPos(_) => serializer::OPTIONAL_BLOCK_POS as u8,
            Self::Direction(_) => serializer::DIRECTION as u8,
            Self::OptionalLivingEntity(..) => serializer::OPTIONAL_LIVING_ENTITY_REFERENCE as u8,
            Self::BlockState(_) => serializer::BLOCK_STATE as u8,
            Self::OptionalBlockState(_) => serializer::OPTIONAL_BLOCK_STATE as u8,
            Self::Particle(_) => serializer::PARTICLE as u8,
            Self::Particles(_) => serializer::PARTICLES as u8,
            Self::VillagerData { .. } => serializer::VILLAGER_DATA as u8,
            Self::OptionalUnsignedInt(_) => serializer::OPTIONAL_UNSIGNED_INT as u8,
            Self::Pose(_) => serializer::POSE as u8,
            Self::VariantHolder { kind, .. } => *kind,
            Self::OptionalGlobalPos(_) => serializer::OPTIONAL_GLOBAL_POS as u8,
            Self::PaintingVariant(_) => serializer::PAINTING_VARIANT as u8,
            Self::SnifferState(_) => serializer::SNIFFER_STATE as u8,
            Self::ArmadilloState(_) => serializer::ARMADILLO_STATE as u8,
            Self::CopperGolemState(_) => serializer::COPPER_GOLEM_STATE as u8,
            Self::WeatheringCopperState(_) => serializer::WEATHERING_COPPER_STATE as u8,
            Self::Vector3(..) => serializer::VECTOR3 as u8,
            Self::Quaternion(..) => serializer::QUATERNION as u8,
            Self::ResolvableProfile(_) => serializer::RESOLVABLE_PROFILE as u8,
            Self::HumanoidArm(_) => serializer::HUMANOID_ARM as u8,
            Self::DyeColor(_) => serializer::DYE_COLOR as u8,
        }
    }
}

/// `SynchedEntityData.packAll`: `u8 index | VarInt serializer | value`,
/// terminated by `u8 0xFF`. `pack` takes pre-sorted items; encode does not
/// sort (index >= 254 rejected — 0xFF is the terminator).
pub fn encode_packed(items: &[EntityDataItem], out: &mut Vec<u8>) {
    for it in items {
        debug_assert!(it.index < 254);
        out.push(it.index);
        VarInt(it.value.serializer_id() as i32).encode(out);
        encode_value(&it.value, out);
    }
    out.push(0xFF);
}

/// Decode a packed list (`SynchedEntityData.assignValuesFromBuffer`,
/// `ClientboundSetEntityDataPacket` body tail).
pub fn decode_packed(r: &mut &[u8]) -> Result<Vec<EntityDataItem>, DecodeError> {
    let mut items = Vec::new();
    loop {
        if r.is_empty() {
            return Err(DecodeError::UnexpectedEof { needed: 1, remaining: 0 });
        }
        let index = r[0];
        *r = &r[1..];
        if index == 0xFF {
            break;
        }
        // Vanilla reads the serializer id as a VarInt; ids used by the game
        // are all < 128, so reject multi-byte ids (unknown future serializers).
        let first = crate::take(r, 1)?[0];
        let serializer: u8 = if first & 0x80 == 0 {
            first
        } else {
            return Err(DecodeError::VarIntTooBig);
        };
        let value = decode_value(serializer, r)?;
        items.push(EntityDataItem { index, value });
    }
    Ok(items)
}

fn encode_value(v: &EntityDataValue, out: &mut Vec<u8>) {
    match v {
        EntityDataValue::Byte(b) => out.push(*b as u8),
        EntityDataValue::Int(i) => VarInt(*i).encode(out),
        EntityDataValue::Long(l) => VarLong(*l).encode(out),
        EntityDataValue::Float(f) => f.encode(out),
        EntityDataValue::String(s) => {
            let _ = write_utf8(out, s, 32767);
        }
        EntityDataValue::Component(t) => t.encode_wire(out),
        EntityDataValue::OptionalComponent(o) => match o {
            Some(t) => {
                true.encode(out);
                t.encode_wire(out);
            }
            None => false.encode(out),
        },
        EntityDataValue::ItemStack(s) => s.encode(out),
        EntityDataValue::Boolean(b) => b.encode(out),
        EntityDataValue::Rotations(x, y, z) => {
            x.encode(out);
            y.encode(out);
            z.encode(out);
        }
        EntityDataValue::BlockPos(p) => p.encode(out),
        EntityDataValue::OptionalBlockPos(o) => match o {
            Some(p) => {
                true.encode(out);
                p.encode(out);
            }
            None => false.encode(out),
        },
        EntityDataValue::Direction(d) => d.encode(out),
        EntityDataValue::OptionalLivingEntity(_, o) => match o {
            Some(u) => {
                true.encode(out);
                u.encode(out);
            }
            None => false.encode(out),
        },
        EntityDataValue::BlockState(s) => VarInt(s.0 as i32).encode(out),
        EntityDataValue::OptionalBlockState(o) => match o {
            Some(s) => VarInt(s.0 as i32).encode(out),
            None => VarInt(0).encode(out),
        },
        EntityDataValue::Particle(p) => p.encode(out),
        EntityDataValue::Particles(ps) => {
            VarInt(ps.len() as i32).encode(out);
            for p in ps {
                p.encode(out);
            }
        }
        EntityDataValue::VillagerData { villager_type, profession, level } => {
            VarInt(*villager_type).encode(out);
            VarInt(*profession).encode(out);
            VarInt(*level).encode(out);
        }
        EntityDataValue::OptionalUnsignedInt(o) => {
            VarInt(o.map(|v| v as i32 + 1).unwrap_or(0)).encode(out);
        }
        EntityDataValue::Pose(p)
        | EntityDataValue::SnifferState(p)
        | EntityDataValue::ArmadilloState(p)
        | EntityDataValue::CopperGolemState(p)
        | EntityDataValue::WeatheringCopperState(p)
        | EntityDataValue::HumanoidArm(p) => VarInt(*p).encode(out),
        EntityDataValue::DyeColor(p) => VarInt(*p).encode(out),
        // `EntityDataSerializers.PAINTING_VARIANT` is
        // `PaintingVariant.STREAM_CODEC` = `ByteBufCodecs.holder(registry,
        // DIRECT_STREAM_CODEC)` (`PaintingVariant`), whose encode
        // writes `VarInt(id + 1)` for a registry reference and
        // `0 + the inline variant` for a direct holder
        // (`ByteBufCodecs`). The variant is always a registry
        // reference here, so the wire value is the id PLUS ONE — a bare id
        // makes the client read the inline form and over-run the entry.
        EntityDataValue::PaintingVariant(p) => VarInt(*p + 1).encode(out),
        // The cosmetic variants (cat/chicken/cow/wolf/frog/pig + sound)
        // use `ByteBufCodecs.holderRegistry` instead
        // (`CatVariant`), which writes the BARE registry id
        // (`ByteBufCodecs`) — no `+1`.
        EntityDataValue::VariantHolder { holder, .. } => VarInt(*holder).encode(out),
        EntityDataValue::OptionalGlobalPos(o) => match o {
            Some((dim, pos)) => {
                true.encode(out);
                dim.encode(out);
                pos.encode(out);
            }
            None => false.encode(out),
        },
        EntityDataValue::Vector3(x, y, z) => {
            x.encode(out);
            y.encode(out);
            z.encode(out);
        }
        EntityDataValue::Quaternion(x, y, z, w) => {
            x.encode(out);
            y.encode(out);
            z.encode(out);
            w.encode(out);
        }
        EntityDataValue::ResolvableProfile(p) => p.encode(out),
    }
}

fn decode_value(serializer: u8, r: &mut &[u8]) -> Result<EntityDataValue, DecodeError> {
    Ok(match serializer {
        0 => EntityDataValue::Byte(crate::take(r, 1)?[0] as i8),
        1 => EntityDataValue::Int(VarInt::decode(r)?.0),
        2 => EntityDataValue::Long(VarLong::decode(r)?.0),
        3 => EntityDataValue::Float(f32::decode(r)?),
        4 => EntityDataValue::String(read_utf8(r, 32767)?),
        5 => EntityDataValue::Component(Box::new(Text::decode_wire(r)?)),
        6 => EntityDataValue::OptionalComponent(if bool::decode(r)? {
            Some(Box::new(Text::decode_wire(r)?))
        } else {
            None
        }),
        7 => EntityDataValue::ItemStack(crate::item::Slot::decode(r)?),
        8 => EntityDataValue::Boolean(bool::decode(r)?),
        9 => EntityDataValue::Rotations(f32::decode(r)?, f32::decode(r)?, f32::decode(r)?),
        10 => EntityDataValue::BlockPos(BlockPos::decode(r)?),
        11 => EntityDataValue::OptionalBlockPos(if bool::decode(r)? {
            Some(BlockPos::decode(r)?)
        } else {
            None
        }),
        12 => EntityDataValue::Direction(Direction::decode(r)?),
        // `OPTIONAL_LIVING_ENTITY_REFERENCE`: optional UUID
        // (`EntityReference.streamCodec` over UUIDUtil). The leading VarInt in
        // vanilla's DATA_VALUE id form is the *entity id*; SynchedEntityData
        // holds a resolved entity, but on the wire only the UUID survives —
        // decode keeps a placeholder entity id of -1.
        13 => EntityDataValue::OptionalLivingEntity(
            0xFFFF_FFFF,
            if bool::decode(r)? { Some(Uuid::decode(r)?) } else { None },
        ),
        14 => EntityDataValue::BlockState(decode_blockstate(VarInt::decode(r)?.0)?),
        15 => match VarInt::decode(r)?.0 {
            0 => EntityDataValue::OptionalBlockState(None),
            id => EntityDataValue::OptionalBlockState(Some(decode_blockstate(id)?)),
        },
        16 => EntityDataValue::Particle(ParticleOptions::decode(r)?),
        17 => {
            let n = VarInt::decode(r)?.0;
            if !(0..=1024).contains(&n) {
                return Err(DecodeError::InvalidLength { len: n, max: 1024 });
            }
            let mut v = Vec::with_capacity((n as usize).min(r.len()));
            for _ in 0..n {
                v.push(ParticleOptions::decode(r)?);
            }
            EntityDataValue::Particles(v)
        }
        18 => EntityDataValue::VillagerData {
            villager_type: VarInt::decode(r)?.0,
            profession: VarInt::decode(r)?.0,
            level: VarInt::decode(r)?.0,
        },
        19 => match VarInt::decode(r)?.0 {
            0 => EntityDataValue::OptionalUnsignedInt(None),
            v => {
                let id = v
                    .checked_sub(1)
                    .filter(|&id| id >= 0)
                    .ok_or(DecodeError::InvalidLength { len: v, max: i32::MAX })?;
                EntityDataValue::OptionalUnsignedInt(Some(id as u32))
            }
        },
        20 => EntityDataValue::Pose(VarInt::decode(r)?.0),
        21..=32 => EntityDataValue::VariantHolder {
            kind: serializer,
            holder: VarInt::decode(r)?.0,
        },
        33 => EntityDataValue::OptionalGlobalPos(if bool::decode(r)? {
            Some((crate::types::Identifier::decode(r)?, BlockPos::decode(r)?))
        } else {
            None
        }),
        // The decode side keeps the registry id (the `+1` above is the
        // wire form only).
        34 => {
            let raw = VarInt::decode(r)?.0;
            let id = raw
                .checked_sub(1)
                .filter(|&id| id >= 0)
                .ok_or(DecodeError::InvalidLength { len: raw, max: i32::MAX })?;
            EntityDataValue::PaintingVariant(id)
        }
        35 => EntityDataValue::SnifferState(VarInt::decode(r)?.0),
        36 => EntityDataValue::ArmadilloState(VarInt::decode(r)?.0),
        37 => EntityDataValue::CopperGolemState(VarInt::decode(r)?.0),
        38 => EntityDataValue::WeatheringCopperState(VarInt::decode(r)?.0),
        39 => EntityDataValue::Vector3(f32::decode(r)?, f32::decode(r)?, f32::decode(r)?),
        40 => EntityDataValue::Quaternion(
            f32::decode(r)?,
            f32::decode(r)?,
            f32::decode(r)?,
            f32::decode(r)?,
        ),
        41 => EntityDataValue::ResolvableProfile(Box::new(ResolvableProfile::decode(r)?)),
        42 => EntityDataValue::HumanoidArm(VarInt::decode(r)?.0),
        43 => EntityDataValue::DyeColor(VarInt::decode(r)?.0),
        other => return Err(DecodeError::UnknownSerializer(other)),
    })
}

fn decode_blockstate(id: i32) -> Result<mc_data::block::BlockState, DecodeError> {
    u16::try_from(id)
        .ok()
        .and_then(mc_data::block::BlockState::from_id)
        .ok_or_else(|| DecodeError::Other(format!("unknown block state id {id}")))
}

// ---------------------------------------------------------------------------
// ParticleOptions (`ParticleTypes.STREAM_CODEC`)
// ---------------------------------------------------------------------------

/// A particle (`VarInt particle_type` + type-specific payload, dispatched by
/// the `minecraft:particle_type` registry — ParticleTypes).
#[derive(Debug, Clone, PartialEq)]
pub struct ParticleOptions {
    /// Raw registry value for `minecraft:particle_type` (registry id).
    /// `mc_data::registry::protocol_id("minecraft:particle_type", name)`.
    pub particle_type: i32,
    pub data: ParticleData,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParticleData {
    /// Simple particles: no payload.
    None,
    /// `block`, `block_marker`, `falling_dust`, `dust_pillar`, `block_crumble`:
    /// global block state id (idMapper VarInt).
    BlockState(i32),
    /// `dust`: RGB int + scale float.
    Dust { color: i32, scale: f32 },
    /// `dust_color_transition`: from/to RGB + scale.
    DustTransition { from_color: i32, to_color: i32, scale: f32 },
    /// `entity_effect`, `effect` color part, `infested`? — `ColorParticleOption`
    /// (INT). `tinted_leaves`, `flash` share this shape.
    Color(i32),
    /// `effect`, `instant_effect` (`SpellParticleOption`): color + power.
    Spell { color: i32, power: f32 },
    /// `dragon_breath` and friends (`PowerParticleOption`): power float.
    Power(f32),
    /// `item`: full item template.
    Item(Box<ItemStackTemplate>),
    /// `sculk_charge`: roll float.
    SculkCharge(f32),
    /// `shriek`: delay VarInt.
    Shriek(i32),
    /// `trail`: target Vec3 + color int + duration VarInt.
    Trail { target: Vec3, color: i32, duration: i32 },
    /// `vibration`: position source + arrival VarInt.
    Vibration { source: PositionSource, arrival_in_ticks: i32 },
    /// `geyser`, `geyser_plume` (`GeyserParticleOptions`, GeyserParticleOptions):
    /// one `int waterBlocks` (`ByteBufCodecs.INT`, big-endian 4 bytes).
    Geyser { water_blocks: i32 },
    /// `geyser_base`, `geyser_poof` (`GeyserBaseParticleOptions`, GeyserBaseParticleOptions):
    /// `int waterBlocks` then `float burstImpulseBase`, both `ByteBufCodecs`, in codec field order.
    GeyserBase { water_blocks: i32, burst_impulse_base: f32 },
}

/// `PositionSource` (`PositionSource.STREAM_CODEC`): registry VarInt over
/// `minecraft:position_source_type` (`block` = 0, `entity` = 1 per
/// PositionSourceType registry order).
#[derive(Debug, Clone, PartialEq)]
pub enum PositionSource {
    Block(BlockPos),
    Entity { entity_id: i32, y_offset: f32 },
}

impl PositionSource {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            PositionSource::Block(pos) => {
                VarInt(0).encode(out);
                pos.encode(out);
            }
            PositionSource::Entity { entity_id, y_offset } => {
                VarInt(1).encode(out);
                VarInt(*entity_id).encode(out);
                y_offset.encode(out);
            }
        }
    }
    pub fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(match VarInt::decode(r)?.0 {
            0 => PositionSource::Block(BlockPos::decode(r)?),
            1 => PositionSource::Entity {
                entity_id: VarInt::decode(r)?.0,
                y_offset: f32::decode(r)?,
            },
            other => return Err(DecodeError::UnknownPositionSource(other)),
        })
    }
}

impl ParticleOptions {
    /// Named particle (`minecraft:particle_type` name -> registry id).
    pub fn named(name: &str, data: ParticleData) -> Self {
        let id = mc_data::registry::protocol_id("minecraft:particle_type", name).unwrap_or(-1);
        ParticleOptions { particle_type: id, data }
    }
}

impl Encode for ParticleOptions {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.particle_type).encode(out);
        match &self.data {
            ParticleData::None => {}
            ParticleData::BlockState(id) => VarInt(*id).encode(out),
            ParticleData::Dust { color, scale } => {
                color.encode(out);
                scale.encode(out);
            }
            ParticleData::DustTransition { from_color, to_color, scale } => {
                from_color.encode(out);
                to_color.encode(out);
                scale.encode(out);
            }
            ParticleData::Color(c) => c.encode(out),
            ParticleData::Spell { color, power } => {
                color.encode(out);
                power.encode(out);
            }
            ParticleData::Power(p) => p.encode(out),
            ParticleData::Item(t) => t.encode(out),
            ParticleData::SculkCharge(roll) => roll.encode(out),
            ParticleData::Shriek(delay) => VarInt(*delay).encode(out),
            ParticleData::Trail { target, color, duration } => {
                target.encode(out);
                color.encode(out);
                VarInt(*duration).encode(out);
            }
            ParticleData::Vibration { source, arrival_in_ticks } => {
                source.encode(out);
                VarInt(*arrival_in_ticks).encode(out);
            }
            ParticleData::Geyser { water_blocks } => water_blocks.encode(out),
            ParticleData::GeyserBase { water_blocks, burst_impulse_base } => {
                water_blocks.encode(out);
                burst_impulse_base.encode(out);
            }
        }
    }
}

impl Decode<'_> for ParticleOptions {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let particle_type = VarInt::decode(r)?.0;
        let name = mc_data::registry::entry_name("minecraft:particle_type", particle_type)
            .unwrap_or("minecraft:unknown");
        let short = name.strip_prefix("minecraft:").unwrap_or(name);
        let data = match short {
            "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble" => {
                ParticleData::BlockState(VarInt::decode(r)?.0)
            }
            "dust" => ParticleData::Dust {
                color: i32::decode(r)?,
                scale: f32::decode(r)?,
            },
            "dust_color_transition" => ParticleData::DustTransition {
                from_color: i32::decode(r)?,
                to_color: i32::decode(r)?,
                scale: f32::decode(r)?,
            },
            "entity_effect" | "tinted_leaves" | "flash" => {
                ParticleData::Color(i32::decode(r)?)
            }
            "effect" | "instant_effect" => ParticleData::Spell {
                color: i32::decode(r)?,
                power: f32::decode(r)?,
            },
            "dragon_breath" => ParticleData::Power(f32::decode(r)?),
            "item" => ParticleData::Item(Box::new(ItemStackTemplate::decode(r)?)),
            "sculk_charge" => ParticleData::SculkCharge(f32::decode(r)?),
            "shriek" => ParticleData::Shriek(VarInt::decode(r)?.0),
            "trail" => ParticleData::Trail {
                target: Vec3::decode(r)?,
                color: i32::decode(r)?,
                duration: VarInt::decode(r)?.0,
            },
            "vibration" => ParticleData::Vibration {
                source: PositionSource::decode(r)?,
                arrival_in_ticks: VarInt::decode(r)?.0,
            },
            "geyser" | "geyser_plume" => ParticleData::Geyser {
                water_blocks: i32::decode(r)?,
            },
            "geyser_base" | "geyser_poof" => ParticleData::GeyserBase {
                water_blocks: i32::decode(r)?,
                burst_impulse_base: f32::decode(r)?,
            },
            _ => {
                let known_names = [
                    "block",
                    "block_marker",
                    "falling_dust",
                    "dust_pillar",
                    "block_crumble",
                    "dust",
                    "dust_color_transition",
                    "entity_effect",
                    "tinted_leaves",
                    "flash",
                    "effect",
                    "instant_effect",
                    "dragon_breath",
                    "item",
                    "sculk_charge",
                    "shriek",
                    "trail",
                    "vibration",
                    "geyser",
                    "geyser_plume",
                    "geyser_base",
                    "geyser_poof",
                ];
                if known_names.contains(&short) {
                    unreachable!("handled above");
                }
                // Unknown registry id entirely, or a known simple particle:
                // a simple particle has no payload; check the registry to tell
                // them apart.
                if mc_data::registry::entry_name("minecraft:particle_type", particle_type).is_some() {
                    ParticleData::None
                } else {
                    return Err(DecodeError::UnknownParticle(particle_type));
                }
            }
        };
        Ok(ParticleOptions { particle_type, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_unsigned_int_and_painting_variant_reject_underflow() {
        for raw in [i32::MIN, -1] {
            // Serializer 19: OptionalUnsignedInt
            let mut buf = vec![0u8];
            VarInt(19).encode(&mut buf);
            VarInt(raw).encode(&mut buf);
            buf.push(0xFF);
            assert!(
                decode_packed(&mut buf.as_slice()).is_err(),
                "OptionalUnsignedInt must reject raw={raw}"
            );
        }
        for raw in [i32::MIN, -1, 0] {
            // Serializer 34: PaintingVariant (wire = id + 1)
            let mut buf = vec![0u8];
            VarInt(34).encode(&mut buf);
            VarInt(raw).encode(&mut buf);
            buf.push(0xFF);
            assert!(
                decode_packed(&mut buf.as_slice()).is_err(),
                "PaintingVariant must reject raw={raw}"
            );
        }

        // Valid values still round-trip cleanly.
        let entries = vec![
            EntityDataItem { index: 19, value: EntityDataValue::OptionalUnsignedInt(None) },
            EntityDataItem { index: 20, value: EntityDataValue::OptionalUnsignedInt(Some(0)) },
            EntityDataItem { index: 21, value: EntityDataValue::OptionalUnsignedInt(Some(41)) },
            EntityDataItem { index: 8, value: EntityDataValue::PaintingVariant(0) },
            EntityDataItem { index: 9, value: EntityDataValue::PaintingVariant(5) },
        ];
        let mut encoded = Vec::new();
        encode_packed(&entries, &mut encoded);
        let decoded = decode_packed(&mut encoded.as_slice()).unwrap();
        assert_eq!(decoded, entries);
    }
}


