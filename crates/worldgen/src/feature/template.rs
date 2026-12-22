//! `TemplateFeature` (49 lines)
//! and `configurations/TemplateFeatureConfiguration` (41 lines): places one
//! structure template picked from a weighted list, in a random rotation.
//!
//! The placement goes through `StructureTemplate.placeInWorld`, which is typed on
//! `StructureLevel`; [`StructureFeatureLevel`] (the fossil feature's adapter)
//! bridges the feature write surface, as it does for `FossilFeature`.

use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::fossil::StructureFeatureLevel;
use crate::feature::providers::{parse_weighted_list, WeightedList};
use crate::feature::{Axis, Direction, FeaturePlaceContext, PosExt};
use crate::structure::piece::Rotation;
use crate::structure::template::StructurePlaceSettings;

/// `TemplateFeatureConfiguration` (`TemplateFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct TemplateFeatureConfiguration {
    /// `WeightedList.codec(TemplateEntry.CODEC)` `templates`
    /// (`TemplateFeatureConfiguration`).
    pub templates: WeightedList<TemplateEntry>,
}

/// `TemplateFeatureConfiguration.TemplateEntry` (`TemplateFeatureConfiguration`).
#[derive(Clone, Debug)]
pub struct TemplateEntry {
    /// `Identifier.CODEC` `id` (`TemplateFeatureConfiguration`).
    pub template: String,
    /// `Rotation.CODEC.listOf()` `rotations`, defaulting to every rotation
    /// (`TemplateFeatureConfiguration`).
    pub rotations: Vec<Rotation>,
}

impl TemplateFeatureConfiguration {
    /// `TemplateFeatureConfiguration.CODEC` (`TemplateFeatureConfiguration`).
    pub fn parse(v: &Value) -> Self {
        Self {
            templates: parse_weighted_list(&v["templates"], TemplateEntry::parse),
        }
    }
}

impl TemplateEntry {
    /// `TemplateEntry.CODEC` (`TemplateFeatureConfiguration`). The
    /// weighted-list wrapper (`{data, weight}`) is unwrapped by the caller.
    pub fn parse(v: &Value) -> Self {
        let id = v["id"].as_str().unwrap_or_else(|| panic!("template entry without id: {v}"));
        let template = if id.contains(':') {
            id.to_string()
        } else {
            format!("minecraft:{id}")
        };
        let rotations = match v.get("rotations").and_then(Value::as_array) {
            Some(list) => list
                .iter()
                .map(|r| {
                    let name = r.as_str().unwrap_or_else(|| panic!("rotation name: {r}"));
                    *Rotation::ALL
                        .iter()
                        .find(|rot| rot.get_serialized_name() == name)
                        .unwrap_or_else(|| panic!("unknown rotation {name}"))
                })
                .collect(),
            None => Rotation::ALL.to_vec(),
        };
        Self {
            template,
            rotations,
        }
    }
}

/// `TemplateFeature.getRotatedOffset` (`TemplateFeature`):
/// `rotation.rotate(axis.getNegative()).getUnitVec3i().multiply(size.get(axis) / 2)`.
fn rotated_offset(rotation: Rotation, axis: Axis, size_on_axis: i32) -> (i32, i32, i32) {
    let (dx, dy, dz) = rotation
        .rotate_direction(Direction::get(axis, false))
        .step();
    let half = size_on_axis / 2;
    (dx * half, dy * half, dz * half)
}

/// `TemplateFeature.place` (`TemplateFeature`).
pub fn place_template(
    ctx: &mut FeaturePlaceContext,
    config: &TemplateFeatureConfiguration,
) -> bool {
    // `config.templates().getRandomOrThrow(random)` (`TemplateFeature`).
    let entry = config.templates.get_random(ctx.random);
    // `Util.getRandom(templateEntry.rotations(), random)` (`TemplateFeature`,
    // `Util`).
    let pick = ctx.random.next_int_bound(entry.rotations.len() as i32) as usize;
    let rotation = entry.rotations[pick];
    // `level.getLevel().getServer().getStructureManager().getOrCreate(template)`
    // (`TemplateFeature`): the level's template manager, the datapack
    // overlay's when the world carries packs. `getOrCreate` never fails: an
    // unknown id is an empty template (`StructureTemplateManager`),
    // which `placeInWorld` answers with `false` below.
    let data = ctx.level.worldgen_data();
    let templates = match data.as_deref() {
        Some(d) => &d.structure_registry().templates,
        None => &crate::structure::registry::global().templates,
    };
    let template = templates
        .get_or_create(&entry.template)
        .expect("template manager: pack templates are validated at load, embedded assets are trusted");

    // `BlockPos pos = context.origin().offset(offsetX).offset(offsetZ)`
    // (`TemplateFeature`).
    let size = template.size;
    let (ox, oy, oz) = rotated_offset(rotation, Axis::X, size.0);
    let (ax, ay, az) = rotated_offset(rotation, Axis::Z, size.2);
    let origin: BlockPos = ctx.origin;
    let pos = origin.offset(ox, oy, oz).offset(ax, ay, az);

    // `new StructurePlaceSettings().setRotation(rotation).setRandom(random)`
    // (`TemplateFeature`). The feature random is shared with the template
    // in vanilla; here its state is copied in and back, as `place_fossil` does.
    let Some(live) = ctx.random.as_random_source() else {
        // A feature random that is not backed by a `RandomSource` cannot drive
        // template placement; the decoration path always is.
        return false;
    };
    let mut settings = StructurePlaceSettings::default();
    settings.set_rotation(rotation).set_random(*live);

    // `template.placeInWorld(level, pos, pos, settings, random, 3)`
    // (`TemplateFeature`).
    let mut level = StructureFeatureLevel::new(&mut *ctx.level, ctx.worldgen.seed);
    let mut template_random = *live;
    let placed = template.place_in_world(
        &mut level,
        pos,
        pos,
        &mut settings,
        &mut template_random,
        3,
    );
    // Copy the palette/processor stream back into the feature random.
    *live = *settings.get_random(None);
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_offset_follows_negative_axis_rotation() {
        // `TemplateFeature.getRotatedOffset` (`TemplateFeature`): the
        // half-size step runs along `rotation.rotate(axis.getNegative())`.
        assert_eq!(rotated_offset(Rotation::None, Axis::X, 7), (-3, 0, 0));
        assert_eq!(rotated_offset(Rotation::None, Axis::Z, 5), (0, 0, -2));
        // `Rotation.CLOCKWISE_90` maps WEST to NORTH (`Direction.getClockwise`).
        assert_eq!(rotated_offset(Rotation::Clockwise90, Axis::X, 7), (0, 0, -3));
    }

    #[test]
    fn entries_default_to_every_rotation() {
        // `TemplateEntry.CODEC` (`TemplateFeatureConfiguration`).
        let config = TemplateFeatureConfiguration::parse(&serde_json::json!({
            "templates": [
                {"data": {"id": "minecraft:spring/sulfur_spring_small_1"}, "weight": 1},
                {"data": {"id": "spring/sulfur_spring_large_1", "rotations": ["180"]}, "weight": 2}
            ]
        }));
        let entries = &config.templates.entries;
        assert_eq!(entries[0].0.template, "minecraft:spring/sulfur_spring_small_1");
        assert_eq!(entries[0].0.rotations, Rotation::ALL.to_vec());
        assert_eq!(entries[1].0.template, "minecraft:spring/sulfur_spring_large_1");
        assert_eq!(entries[1].0.rotations, vec![Rotation::Clockwise180]);
        assert_eq!(config.templates.total_weight, 3);
    }
}
