//! 26.3 carver documents and the `CarvingMask` run layout, checked against the
//! vanilla values in `data/worldgen/Carvers` (26.3) and `CarvingMask`.

use mc_worldgen::carver::{
    parse_configured_carver, CarverKind, CarvingMask, FloatProvider, HeightProvider, IntProvider,
    VerticalAnchor,
};

fn parse(id: &str) -> mc_worldgen::carver::ConfiguredCarver {
    let json = mc_worldgen::biome_source::configured_carver_json(id)
        .unwrap_or_else(|| panic!("embedded carver {id}"));
    match parse_configured_carver(&serde_json::from_str(json).unwrap()) {
        Ok(carver) => carver,
        Err(why) => panic!("embedded carver {id}: {why}"),
    }
}

fn is_const(p: FloatProvider, v: f32) -> bool {
    matches!(p, FloatProvider::Constant(c) if c == v)
}

fn is_trapezoid(p: FloatProvider, min: f32, max: f32, plateau: f32) -> bool {
    matches!(p, FloatProvider::Trapezoid { min: a, max: b, plateau: c } if a == min && b == max && c == plateau)
}

fn is_very_biased(p: IntProvider, min: i32, max: i32) -> bool {
    matches!(p, IntProvider::VeryBiasedToBottom { min: a, max: b } if a == min && b == max)
}

/// `Carvers.CAVE` (`Carvers` 26.3).
#[test]
fn cave_matches_vanilla_carvers_java() {
    let c = parse("cave");
    assert_eq!(c.probability, 0.15);
    assert!(matches!(
        c.y,
        HeightProvider::Uniform {
            min: VerticalAnchor::AboveBottom(8),
            max: VerticalAnchor::Absolute(180)
        }
    ));
    let CarverKind::Cave(cave) = c.kind else { panic!("cave kind") };
    assert!(is_very_biased(cave.count, 0, 14));
    assert!(is_trapezoid(cave.thickness, 0.0, 3.0, 1.0));
    assert!(cave.weird_thickness_bias);
    assert!(is_const(cave.start_vertical_radius_multiplier, 1.0));
    assert!(matches!(cave.room_vertical_radius_multiplier, FloatProvider::Uniform { min, max } if min == 0.1 && max == 0.9));
    assert!(matches!(cave.horizontal_radius_multiplier, FloatProvider::Uniform { min, max } if min == 0.7 && max == 1.4));
    assert!(matches!(cave.vertical_radius_multiplier, FloatProvider::Uniform { min, max } if min == 0.8 && max == 1.3));
    assert!(matches!(cave.floor_level, FloatProvider::Uniform { min, max } if min == -1.0 && max == -0.4));
}

/// `Carvers.CAVE_EXTRA_UNDERGROUND`.
#[test]
fn cave_extra_underground_matches_vanilla_carvers_java() {
    let c = parse("cave_extra_underground");
    assert_eq!(c.probability, 0.07);
    assert!(matches!(
        c.y,
        HeightProvider::Uniform {
            min: VerticalAnchor::AboveBottom(8),
            max: VerticalAnchor::Absolute(47)
        }
    ));
    let CarverKind::Cave(cave) = c.kind else { panic!("cave kind") };
    assert!(is_very_biased(cave.count, 0, 14));
    assert!(is_trapezoid(cave.thickness, 0.0, 3.0, 1.0));
    assert!(cave.weird_thickness_bias);
}

/// `Carvers.NETHER_CAVE`: 26.3 has no `nether_cave` type, it is `cave` with these fields.
#[test]
fn nether_cave_is_cave_type_with_vanilla_fields() {
    let c = parse("nether_cave");
    assert_eq!(c.probability, 0.2);
    assert!(matches!(
        c.y,
        HeightProvider::Uniform {
            min: VerticalAnchor::Absolute(0),
            max: VerticalAnchor::BelowTop(1)
        }
    ));
    let CarverKind::Cave(cave) = c.kind else { panic!("nether_cave must decode as cave") };
    assert!(is_very_biased(cave.count, 0, 9));
    assert!(is_trapezoid(cave.thickness, 0.0, 6.0, 2.0));
    assert!(!cave.weird_thickness_bias);
    assert!(is_const(cave.room_vertical_radius_multiplier, 0.5));
    assert!(is_const(cave.horizontal_radius_multiplier, 1.0));
    assert!(is_const(cave.vertical_radius_multiplier, 1.0));
    assert!(is_const(cave.start_vertical_radius_multiplier, 5.0));
    assert!(is_const(cave.floor_level, -0.7));
}

/// `Carvers.CANYON`: `y_scale` now lives under `shape`.
#[test]
fn canyon_matches_vanilla_carvers_java() {
    let c = parse("canyon");
    assert_eq!(c.probability, 0.01);
    assert!(matches!(
        c.y,
        HeightProvider::Uniform {
            min: VerticalAnchor::Absolute(10),
            max: VerticalAnchor::Absolute(67)
        }
    ));
    let CarverKind::Canyon(canyon) = c.kind else { panic!("canyon kind") };
    assert!(matches!(canyon.vertical_rotation, FloatProvider::Uniform { min, max } if min == -0.125 && max == 0.125));
    let s = canyon.shape;
    assert!(matches!(s.distance_factor, FloatProvider::Uniform { min, max } if min == 0.75 && max == 1.0));
    assert!(is_trapezoid(s.thickness, 0.0, 6.0, 2.0));
    assert_eq!(s.width_smoothness, 3);
    assert!(matches!(s.horizontal_radius_factor, FloatProvider::Uniform { min, max } if min == 0.75 && max == 1.0));
    assert_eq!(s.vertical_radius_default_factor, 1.0);
    assert_eq!(s.vertical_radius_center_factor, 0.0);
    assert!(is_const(s.y_scale, 3.0));
}

/// `CarvingMask.visit`: runs split per column, columns x-major, bits outside
/// the carvable band never produced.
#[test]
fn carving_mask_runs_split_per_column() {
    // `new CarvingMask(minGenY + 1, maxY)` with minGenY = -64, genDepth = 384.
    let mut mask = CarvingMask::new(-63, 319 - 7);
    assert!(mask.is_empty());
    let max_y = 312;
    // Column (x=0, z=15) reaches the top; column (x=1, z=0) starts at the bottom.
    mask.carve(0, max_y, 15);
    mask.carve(1, -63, 0);
    mask.carve(1, -62, 0);
    mask.carve(15, 10, 15);
    assert!(!mask.is_empty());
    let runs = mask.column_runs();
    assert_eq!(
        runs,
        vec![(0, 15, max_y, max_y), (1, 0, -63, -62), (15, 15, 10, 10)]
    );
    assert_eq!(mask.min_y(), -63);
    assert_eq!(mask.max_y(), max_y);
}
