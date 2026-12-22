use beichen_seedmap::SEA_LEVEL;
use beichen_seedmap::atlas;
use beichen_seedmap::biome::{ALL_BIOMES, BiomeCategory, BiomeId};
use beichen_seedmap::render::{MapLayer, MapRenderConfig, write_png};
use beichen_seedmap::search::{FilterCondition, FilterPreset, SearchProgress, SeedFilter};
use beichen_seedmap::structures::{ALL_STRUCTURES, StructureKind, StructureMask};
use beichen_seedmap::vanilla_engine::{
    VanillaWorldHandle, render_3d_vanilla_perspective, search_vanilla_seeds_with_progress,
};
use beichen_seedmap::voxel3d::{
    ChunkMesh3D, Render3DConfig, SkyPreset, Voxel3DConfig, VoxelVertex, rasterize_chunk_meshes_3d,
};

#[test]
fn java_text_seeds_are_signed_utf16_hashes_and_decimal_longs_take_precedence() {
    use beichen_seedmap::parse_seed;
    assert_eq!(parse_seed("  -9223372036854775808 "), Ok(i64::MIN));
    assert_eq!(parse_seed("+9223372036854775807"), Ok(i64::MAX));
    assert_eq!(parse_seed("18446744073709551615"), Ok(1_823_116_549));
    assert_eq!(parse_seed("Minecraft"), Ok(-1_595_926_131));
    assert_eq!(parse_seed("北辰"), Ok(696_185));
    assert_eq!(parse_seed("𐐷𐐷"), Ok(1_703_299_884));
    assert!(parse_seed("  ").is_err());
}

#[test]
fn biome_metadata_roundtrip_and_uniqueness() {
    let mut ids = std::collections::HashSet::new();
    for b in ALL_BIOMES {
        assert!(
            ids.insert(b.minecraft_id()),
            "duplicate id {}",
            b.minecraft_id()
        );
        assert_eq!(BiomeId::from_name(b.short_name()), Some(b));
        assert_eq!(BiomeId::from_name(b.minecraft_id()), Some(b));
    }
}

#[test]
fn all_overworld_climate_leaves_resolve_to_their_own_biome() {
    beichen_seedmap::vanilla_engine::init_vanilla_data().unwrap();
    let source = mc_worldgen::MultiNoiseBiomeSource::create_from_preset("overworld").unwrap();
    for &(_, id) in source.parameters().values() {
        let display = beichen_seedmap::vanilla_engine::mc_biome_to_seedmap(id);
        assert_eq!(display.minecraft_id(), mc_worldgen::biome_name(id));
        assert_eq!(BiomeId::from_index(display.index()), Some(display));
    }
}

#[test]
fn structure_metadata_roundtrip_and_mask_bits() {
    let mut names = std::collections::HashSet::new();
    for s in ALL_STRUCTURES {
        assert!(
            names.insert(s.name()),
            "duplicate structure name {}",
            s.name()
        );
        assert_eq!(StructureKind::from_name(s.name()), Some(s));
        assert_eq!(StructureKind::from_name(s.minecraft_id()), Some(s));
        assert!(!s.display_name().is_empty());
        assert!(!s.glyph().is_empty());
        assert!(StructureMask::ALL.contains(s));
        assert!(StructureMask::bit(s).contains(s));
        assert!(!StructureMask::NONE.contains(s));
    }
    assert_eq!(
        StructureMask::ALL
            .without(StructureKind::Stronghold)
            .with(StructureKind::Stronghold),
        StructureMask::ALL
    );
}

#[test]
fn zoomed_pixels_match_independent_probes_across_negative_quart_boundaries() {
    let world = VanillaWorldHandle::new(-1).unwrap();
    // Includes repeated pixels, a partial last SIMD batch and distinct probes.
    for scale in [0.25, 1.75, 4.0, 8.5] {
        let cfg = MapRenderConfig {
            width: 73,
            height: 19,
            center_x: -3.25,
            center_z: -11.75,
            blocks_per_pixel: scale,
            layer: MapLayer::FlatBiomes,
            show_origin: false,
            ..Default::default()
        };
        let img = world.render_map(&cfg);
        for (i, pixel) in img.rgba.chunks_exact(4).enumerate() {
            let x = cfg.center_x + ((i % cfg.width) as f32 - 36.0) * scale;
            let z = cfg.center_z + ((i / cfg.width) as f32 - 9.0) * scale;
            let col = world.sample_column(x.floor() as i32, z.floor() as i32);
            assert_eq!(
                pixel[..3],
                col.biome.color_rgb(),
                "scale={scale}, x={x}, z={z}"
            );
            assert_eq!(pixel[3], 255);
        }
    }
}

#[test]
fn cave_queries_use_the_requested_depth_instead_of_the_surface_projection() {
    let world = VanillaWorldHandle::new(23559644).unwrap();
    let mut found = None;
    'grid: for z in (-2560..=2560).step_by(64) {
        for x in (-2560..=2560).step_by(64) {
            if world.biome_at(x + 8, 0, z + 8) == BiomeId::IceCaves {
                found = Some((x + 8, z + 8));
                break 'grid;
            }
        }
    }
    let (x, z) = found.expect("natural 26.4 ice caves in the worldgen fixture");
    assert_ne!(world.sample_column(x, z).biome, BiomeId::IceCaves);
    assert_eq!(world.biome_at(x + 3, 3, z + 3), BiomeId::IceCaves);
    assert_ne!(world.biome_at(x, 319, z), BiomeId::IceCaves);
}

#[test]
fn exact_map_render_png_succeeds() {
    let handle = VanillaWorldHandle::new(20260930).expect("vanilla-data available");
    let cfg = MapRenderConfig {
        width: 128,
        height: 128,
        blocks_per_pixel: 32.0,
        layer: MapLayer::ShadedBiomes,
        draw_structures: StructureMask::ALL.without(StructureKind::Stronghold),
        border_radius: Some(500),
        show_grid: true,
        show_origin: true,
        ..Default::default()
    };
    let img = handle.render_map(&cfg);
    assert_eq!(img.rgba.len(), 128 * 128 * 4);
    let first = &img.rgba[0..4];
    assert!(img.rgba.chunks_exact(4).any(|px| px != first));

    let path = std::env::temp_dir().join(format!(
        "beichen-seedmap-test-render-{}.png",
        std::process::id()
    ));
    write_png(&path, &img).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn exact_metrics_and_structure_rect_agree() {
    let handle = VanillaWorldHandle::new(20260930).expect("vanilla-data available");
    let m = handle.evaluate_metrics(512, 64);
    assert_eq!(m.seed, 20260930);
    assert_eq!(m.radius, 512);
    assert!(!m.top_biomes.is_empty());
    assert!(m.top_biomes.iter().any(|e| e.samples > 0));
    for pct in [
        m.ocean_pct,
        m.river_pct,
        m.open_land_pct,
        m.forest_pct,
        m.mountain_pct,
        m.snowy_pct,
    ] {
        assert!(
            (0.0..=100.0).contains(&pct),
            "percentage out of range: {pct}"
        );
    }
    assert!(m.mean_land_y.is_finite());
    assert!(m.max_surface_y >= SEA_LEVEL as f32);
    assert_eq!(handle.sample_column(0, 0).biome, m.origin_biome);

    let villages = handle.structures_in_rect(
        -512,
        -512,
        512,
        512,
        StructureMask::bit(StructureKind::Village),
    );
    for s in &villages {
        assert_eq!(s.kind, StructureKind::Village);
        assert!(s.chunk_x >= -32 && s.chunk_x <= 32);
        assert!(s.chunk_z >= -32 && s.chunk_z <= 32);
        assert!(
            m.structures.contains(s),
            "village from rect query missing in metrics structures"
        );
    }
    assert!(
        handle
            .structures_in_rect(-512, -512, 512, 512, StructureMask::NONE)
            .is_empty()
    );
}

#[test]
fn exact_seed_search_is_bounded_and_filter_aware() {
    let any = FilterPreset::Any.build_filter(256);
    let stats = search_vanilla_seeds_with_progress(1, &any, 1, 1, 1, SearchProgress::new())
        .expect("vanilla-data available");
    assert_eq!(stats.matched, 1);
    assert_eq!(stats.matches.len(), 1);
    assert_eq!(stats.matches[0].seed, 1);
    assert_eq!(stats.matches[0].metrics.seed, 1);
    assert!(stats.evaluated >= 1);

    // Denying every biome category rejects every bounded candidate in the fast
    // center-biome stage without running full metrics.
    let impossible = SeedFilter {
        radius: 256,
        sample_step: 32,
        conditions: vec![FilterCondition::CenterBiomeDeny {
            biomes: vec![],
            categories: BiomeCategory::ALL.to_vec(),
            radius: 0,
        }],
    };
    let rejected =
        search_vanilla_seeds_with_progress(1, &impossible, 1, 4, 1, SearchProgress::new())
            .expect("vanilla-data available");
    assert_eq!(rejected.matched, 0);
    assert!(rejected.matches.is_empty());
    assert_eq!(rejected.evaluated, 4);
}

fn quad(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    z: f32,
    rgb: [u8; 3],
    alpha: u8,
    flags: u8,
    tile: u8,
) -> [VoxelVertex; 4] {
    let pos = [[x0, y0, z], [x1, y0, z], [x1, y1, z], [x0, y1, z]];
    let uv = [[0u8, 1u8], [1, 1], [1, 0], [0, 0]];
    let v = |i: usize| VoxelVertex {
        pos: pos[i],
        color: [rgb[0], rgb[1], rgb[2], alpha],
        meta: [uv[i][0], uv[i][1], tile, flags],
    };
    [v(0), v(1), v(2), v(3)]
}

fn pixel(img: &beichen_seedmap::RenderImage, x: usize, y: usize) -> [u8; 3] {
    let o = (y * img.width + x) * 4;
    [img.rgba[o], img.rgba[o + 1], img.rgba[o + 2]]
}

#[test]
fn software_rasterizer_expands_quads_and_sorts_water() {
    let cfg = Render3DConfig {
        width: 64,
        height: 64,
        distance: 10.0,
        fov_deg: 55.0,
        sky: SkyPreset::Daylight,
        ..Default::default()
    };
    let eye = [0.0, 0.0, 10.0];
    let target = [0.0, 0.0, 0.0];

    // A single 4-vertex opaque quad must cover both triangles [0,1,2] and [0,2,3].
    let mesh = ChunkMesh3D {
        cx: 0,
        cz: 0,
        opaque: quad(
            -2.0,
            -2.0,
            2.0,
            2.0,
            0.0,
            [255, 255, 255],
            255,
            0,
            atlas::T_STONE,
        )
        .to_vec(),
        water: Vec::new(),
    };
    let img = rasterize_chunk_meshes_3d(&[mesh], eye, target, &cfg);
    let empty = rasterize_chunk_meshes_3d(&[], eye, target, &cfg);
    assert_eq!(img.width, 64);
    assert_eq!(img.rgba.len(), 64 * 64 * 4);
    // One sample inside each of the two quad triangles, and one outside the quad.
    assert_ne!(pixel(&img, 23, 23), pixel(&empty, 23, 23));
    assert_ne!(pixel(&img, 40, 23), pixel(&empty, 40, 23));
    assert_ne!(pixel(&img, 23, 40), pixel(&empty, 23, 40));
    assert_ne!(pixel(&img, 40, 40), pixel(&empty, 40, 40));
    assert_eq!(pixel(&img, 3, 3), pixel(&empty, 3, 3));

    // Far white water quad listed after the near black water quad. Back-to-front
    // blending must composite the near black quad last, yielding a dark center.
    let far = quad(
        -2.0,
        -2.0,
        2.0,
        2.0,
        -2.0,
        [255, 255, 255],
        255,
        1,
        atlas::T_STONE,
    );
    let near = quad(-2.0, -2.0, 2.0, 2.0, 2.0, [0, 0, 0], 255, 1, atlas::T_STONE);
    let meshes = vec![
        ChunkMesh3D {
            cx: 0,
            cz: 0,
            opaque: Vec::new(),
            water: near.to_vec(),
        },
        ChunkMesh3D {
            cx: 1,
            cz: 0,
            opaque: Vec::new(),
            water: far.to_vec(),
        },
    ];
    let sorted = rasterize_chunk_meshes_3d(&meshes, eye, target, &cfg);
    let far_only_mesh = vec![ChunkMesh3D {
        cx: 0,
        cz: 0,
        opaque: Vec::new(),
        water: far.to_vec(),
    }];
    let far_only = rasterize_chunk_meshes_3d(&far_only_mesh, eye, target, &cfg);
    let sorted_center = pixel(&sorted, 32, 32);
    let far_center = pixel(&far_only, 32, 32);
    let sum = |rgb: [u8; 3]| rgb[0] as u32 + rgb[1] as u32 + rgb[2] as u32;
    assert!(
        sum(sorted_center) * 2 < sum(far_center),
        "near water should composite over far water: sorted={sorted_center:?} far_only={far_center:?}"
    );
}

#[test]
fn exact_3d_render_succeeds() {
    let handle = VanillaWorldHandle::new(274).expect("vanilla-data available");
    let cfg = Render3DConfig {
        width: 96,
        height: 64,
        chunk_radius: 2,
        voxel: Voxel3DConfig {
            y_cut: 96,
            ..Default::default()
        },
        ..Default::default()
    };
    let img = render_3d_vanilla_perspective(&handle, &cfg, 2).expect("3d render");
    assert_eq!(img.width, 96);
    assert_eq!(img.height, 64);
    assert_eq!(img.rgba.len(), 96 * 64 * 4);
    let first = &img.rgba[0..4];
    assert!(
        img.rgba.chunks_exact(4).any(|px| px != first),
        "3D view should not be flat sky"
    );
}

#[test]
fn decoupled_salt_and_experimental_turbo_profiles_isolate_and_render() {
    use beichen_seedmap::{WorldgenConfig, WorldgenProfile};

    let salt = WorldgenConfig::parse_salt("uhc-season-4");
    let vanilla = VanillaWorldHandle::new_with_config(20260930, WorldgenConfig::vanilla()).unwrap();
    let salted = VanillaWorldHandle::new_with_config(
        20260930,
        WorldgenConfig::new(WorldgenProfile::Vanilla, salt),
    )
    .unwrap();
    let turbo = VanillaWorldHandle::new_with_config(
        20260930,
        WorldgenConfig::new(WorldgenProfile::Turbo, 0),
    )
    .unwrap();

    assert_eq!(vanilla.generator_id(), "minecraft:normal");
    assert_eq!(salted.generator_id(), "minecraft:normal");
    assert_eq!(turbo.generator_id(), "beichen:turbo_experimental");
    assert_ne!(vanilla.effective_seed, salted.effective_seed);
    assert_eq!(vanilla.effective_seed, turbo.effective_seed);

    let cfg = MapRenderConfig {
        width: 64,
        height: 64,
        blocks_per_pixel: 16.0,
        layer: MapLayer::FlatBiomes,
        show_origin: false,
        ..Default::default()
    };
    let img_v = vanilla.render_map(&cfg);
    let img_s = salted.render_map(&cfg);
    let img_t = turbo.render_map(&cfg);
    assert_ne!(img_v.rgba, img_s.rgba, "salted vanilla must isolate from unsalted vanilla");
    assert_ne!(img_v.rgba, img_t.rgba, "turbo must differ from exact vanilla");

    let cfg3d = Render3DConfig {
        width: 64,
        height: 48,
        chunk_radius: 2,
        voxel: Voxel3DConfig {
            y_cut: 96,
            ..Default::default()
        },
        ..Default::default()
    };
    let img3d = render_3d_vanilla_perspective(&turbo, &cfg3d, 2).expect("turbo 3d render");
    let first = &img3d.rgba[0..4];
    assert!(img3d.rgba.chunks_exact(4).any(|px| px != first));
}
