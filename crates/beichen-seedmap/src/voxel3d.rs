//! Shared 3D voxel mesh types, sky presets, camera, and headless perspective
//! software rasterizer for exact Minecraft 26.4 terrain.
//!
//! Shared between:
//! - `beichen-seedmap-viewer` (`eframe::glow` OpenGL 3.3 Core GPU renderer)
//! - `beichen-seedmap render3d` (headless CLI PNG renderer)

use crate::atlas::{self, ATLAS_COLS, TILE_PX};
use crate::biome::BiomeId;
use crate::render::RenderImage;

/// Compact 20-byte GPU-ready textured vertex emitted by the 3D voxel mesher.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VoxelVertex {
    /// World-space vertex position `(x, y, z)`.
    pub pos: [f32; 3],
    /// Pre-multiplied vertex tint RGBA (biome tint × face shade × 4-corner AO × sun shadow, alpha).
    pub color: [u8; 4],
    /// `[u_bit (0|1), v_bit (0|1), tile_id (0..=255), material_flags]`
    /// - `material_flags`: bit 0 = water, bit 1 = cutout (leaves/flora/glass/doors), bit 2 = emissive, bit 3 = untextured overlay
    pub meta: [u8; 4],
}

/// Meshed geometry for one `16×16` chunk.
///
/// `opaque` and `water` are quad lists: 4 consecutive [`VoxelVertex`] entries per
/// quad in winding order `[0, 1, 2, 3]`, expanded at rasterization into triangles
/// `[0, 1, 2]` and `[0, 2, 3]`. The mesher rotates each quad's vertex order to
/// select the ambient-occlusion diagonal.
#[derive(Clone, Debug, Default)]
pub struct ChunkMesh3D {
    pub cx: i32,
    pub cz: i32,
    pub opaque: Vec<VoxelVertex>,
    pub water: Vec<VoxelVertex>,
}

/// Configuration controlling what gets built into each 3D voxel chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Voxel3DConfig {
    /// Maximum world Y included (inclusive). Drag below surface to slice open 3D caves!
    pub y_cut: i32,
    /// Render translucent water surfaces.
    pub show_water: bool,
    /// Render baked 4-corner voxel ambient occlusion & local canopy/cliff sun shadows.
    pub ambient_occlusion: bool,
}

impl Default for Voxel3DConfig {
    fn default() -> Self {
        Self {
            y_cut: 320,
            show_water: true,
            ambient_occlusion: true,
        }
    }
}

/// Time-of-day lighting preset shared by GPU and software 3D renderers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkyPreset {
    Daylight,
    GoldenHour,
    Twilight,
}

impl SkyPreset {
    pub const ALL: [SkyPreset; 3] = [Self::Daylight, Self::GoldenHour, Self::Twilight];

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Daylight => "Daylight",
            Self::GoldenHour => "Golden Hour",
            Self::Twilight => "Twilight",
        }
    }

    pub const fn sky_zenith(self) -> [f32; 3] {
        match self {
            Self::Daylight => [0.35, 0.61, 0.96],
            Self::GoldenHour => [0.24, 0.33, 0.63],
            Self::Twilight => [0.06, 0.09, 0.20],
        }
    }

    pub const fn sky_horizon(self) -> [f32; 3] {
        match self {
            Self::Daylight => [0.74, 0.87, 0.99],
            Self::GoldenHour => [0.96, 0.64, 0.42],
            Self::Twilight => [0.16, 0.20, 0.34],
        }
    }

    pub const fn sun_dir(self) -> [f32; 3] {
        match self {
            Self::Daylight => [0.48, 0.78, 0.40],
            Self::GoldenHour => [0.84, 0.28, 0.46],
            Self::Twilight => [-0.45, 0.35, -0.82],
        }
    }

    pub const fn sun_tint(self) -> [f32; 3] {
        match self {
            Self::Daylight => [1.04, 1.02, 0.98],
            Self::GoldenHour => [1.14, 0.88, 0.68],
            Self::Twilight => [0.64, 0.72, 0.94],
        }
    }
}

#[inline(always)]
pub const fn biome_grass_rgb(biome: BiomeId) -> [u8; 3] {
    match biome {
        BiomeId::Jungle | BiomeId::SparseJungle | BiomeId::BambooJungle => [89, 201, 60],
        BiomeId::Savanna | BiomeId::SavannaPlateau | BiomeId::WindsweptSavanna => [191, 183, 85],
        BiomeId::Swamp | BiomeId::MangroveSwamp => [106, 112, 57],
        BiomeId::Taiga
        | BiomeId::OldGrowthPineTaiga
        | BiomeId::OldGrowthSpruceTaiga
        | BiomeId::WindsweptHills
        | BiomeId::WindsweptGravellyHills
        | BiomeId::WindsweptForest => [134, 183, 131],
        BiomeId::SnowyPlains
        | BiomeId::SnowyTaiga
        | BiomeId::SnowySlopes
        | BiomeId::IceSpikes
        | BiomeId::Grove
        | BiomeId::FrozenPeaks => [128, 180, 151],
        BiomeId::Badlands | BiomeId::WoodedBadlands | BiomeId::ErodedBadlands => [144, 129, 77],
        BiomeId::Meadow | BiomeId::CherryGrove => [131, 187, 109],
        BiomeId::Forest
        | BiomeId::DarkForest
        | BiomeId::DappledForest
        | BiomeId::BirchForest
        | BiomeId::OldGrowthBirchForest => [121, 192, 90],
        _ => [145, 202, 92],
    }
}

#[inline(always)]
pub const fn biome_leaf_rgb(biome: BiomeId) -> [u8; 3] {
    match biome {
        BiomeId::Jungle | BiomeId::SparseJungle | BiomeId::BambooJungle => [58, 187, 24],
        BiomeId::Savanna | BiomeId::SavannaPlateau | BiomeId::WindsweptSavanna => [174, 164, 42],
        BiomeId::Swamp | BiomeId::MangroveSwamp => [106, 118, 57],
        BiomeId::DarkForest => [84, 150, 56],
        BiomeId::Badlands | BiomeId::WoodedBadlands | BiomeId::ErodedBadlands => [158, 129, 77],
        BiomeId::Taiga | BiomeId::OldGrowthPineTaiga | BiomeId::OldGrowthSpruceTaiga => {
            [104, 158, 104]
        }
        _ => [106, 178, 72],
    }
}

// ---------------------------------------------------------------------------
// Headless Software 3D Perspective Renderer (CLI `render3d` & AI-agent screenshots)
// ---------------------------------------------------------------------------

/// Camera & scene specification for headless 3D perspective PNG rendering.
#[derive(Clone, Debug)]
pub struct Render3DConfig {
    pub width: usize,
    pub height: usize,
    pub focus_x: f32,
    pub focus_y: Option<f32>,
    pub focus_z: f32,
    pub distance: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub chunk_radius: i32,
    pub fov_deg: f32,
    pub sky: SkyPreset,
    pub voxel: Voxel3DConfig,
}

impl Default for Render3DConfig {
    fn default() -> Self {
        Self {
            width: 1024,
            height: 640,
            focus_x: 0.0,
            focus_y: None,
            focus_z: 0.0,
            distance: 110.0,
            yaw_deg: 42.0,
            pitch_deg: -32.0,
            chunk_radius: 7,
            fov_deg: 55.0,
            sky: SkyPreset::Daylight,
            voxel: Voxel3DConfig::default(),
        }
    }
}

/// Build an OpenGL-compatible column-major `View * Projection` matrix.
pub fn camera_view_proj(
    eye: [f32; 3],
    target: [f32; 3],
    aspect: f32,
    fov_deg: f32,
    near: f32,
    far: f32,
) -> [[f32; 4]; 4] {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let norm = |a: [f32; 3]| {
        let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-6);
        [a[0] / l, a[1] / l, a[2] / l]
    };

    let f = norm(sub(target, eye));
    let s = norm(cross(f, [0.0, 1.0, 0.0]));
    let u = cross(s, f);

    let view = [
        [s[0], u[0], -f[0], 0.0],
        [s[1], u[1], -f[1], 0.0],
        [s[2], u[2], -f[2], 0.0],
        [-dot(s, eye), -dot(u, eye), dot(f, eye), 1.0],
    ];

    let f_scale = 1.0 / (fov_deg.to_radians() * 0.5).tan();
    let nf = 1.0 / (near - far);
    let proj = [
        [f_scale / aspect, 0.0, 0.0, 0.0],
        [0.0, f_scale, 0.0, 0.0],
        [0.0, 0.0, (far + near) * nf, -1.0],
        [0.0, 0.0, 2.0 * far * near * nf, 0.0],
    ];

    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = proj[0][r] * view[c][0]
                + proj[1][r] * view[c][1]
                + proj[2][r] * view[c][2]
                + proj[3][r] * view[c][3];
        }
    }
    out
}

/// Software-rasterize an arbitrary set of [`ChunkMesh3D`] chunks with the
/// locally loaded or procedural atlas, mipmaps, cutout leaves/flora, sky gradient,
/// and atmospheric fog.
///
/// Opaque quads are depth-tested and depth-written first; translucent water
/// quads are then alpha-blended back-to-front against the opaque depth buffer.
pub fn rasterize_chunk_meshes_3d(
    meshes: &[ChunkMesh3D],
    eye: [f32; 3],
    target: [f32; 3],
    cfg: &Render3DConfig,
) -> RenderImage {
    let w = cfg.width.max(64);
    let h = cfg.height.max(64);
    let r = cfg.chunk_radius.clamp(2, 16);
    let aspect = w as f32 / h as f32;
    let far = ((r as f32 + 2.0) * 16.0 + cfg.distance).max(320.0);
    let vp = camera_view_proj(eye, target, aspect, cfg.fov_deg, 1.0, far);

    let zenith = cfg.sky.sky_zenith();
    let horizon = cfg.sky.sky_horizon();
    let sun_tint = cfg.sky.sun_tint();

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let t = (y as f32 / h as f32).clamp(0.0, 1.0);
        let k = (t * 1.45).clamp(0.0, 1.0);
        let r_c = ((zenith[0] + (horizon[0] - zenith[0]) * k) * 255.0) as u8;
        let g_c = ((zenith[1] + (horizon[1] - zenith[1]) * k) * 255.0) as u8;
        let b_c = ((zenith[2] + (horizon[2] - zenith[2]) * k) * 255.0) as u8;
        let row = y * w * 4;
        for x in 0..w {
            let p = row + x * 4;
            rgba[p] = r_c;
            rgba[p + 1] = g_c;
            rgba[p + 2] = b_c;
            rgba[p + 3] = 255;
        }
    }

    let (atlas_rgba, _) = atlas::load_best_atlas_rgba();
    let mip_levels = atlas::build_mipmapped_levels(&atlas_rgba);
    let mut zbuf = vec![f32::INFINITY; w * h];
    let fog_start = (r as f32 * 16.0) * 0.62 + cfg.distance * 0.45;
    let fog_end = (r as f32 * 16.0) * 1.08 + cfg.distance * 0.55;

    let project = |p: [f32; 3]| -> Option<[f32; 4]> {
        let cx = vp[0][0] * p[0] + vp[1][0] * p[1] + vp[2][0] * p[2] + vp[3][0];
        let cy = vp[0][1] * p[0] + vp[1][1] * p[1] + vp[2][1] * p[2] + vp[3][1];
        let cz = vp[0][2] * p[0] + vp[1][2] * p[1] + vp[2][2] * p[2] + vp[3][2];
        let cw = vp[0][3] * p[0] + vp[1][3] * p[1] + vp[2][3] * p[2] + vp[3][3];
        if cw <= 0.5 {
            return None;
        }
        let inv_w = 1.0 / cw;
        let sx = (cx * inv_w * 0.5 + 0.5) * w as f32;
        let sy = (0.5 - cy * inv_w * 0.5) * h as f32;
        Some([sx, sy, cz * inv_w, cw])
    };

    let mut raster_tri = |tri: [&VoxelVertex; 3], alpha_blend: bool| {
        let (Some(p0), Some(p1), Some(p2)) = (
            project(tri[0].pos),
            project(tri[1].pos),
            project(tri[2].pos),
        ) else {
            return;
        };
        let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
        if area >= 0.0 {
            return;
        }
        let wf = w as f32;
        let hf = h as f32;
        let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
        let max_x = p0[0].max(p1[0]).max(p2[0]).ceil().min(wf - 1.0) as usize;
        let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
        let max_y = p0[1].max(p1[1]).max(p2[1]).ceil().min(hf - 1.0) as usize;
        if min_x > max_x || min_y > max_y {
            return;
        }

        let inv_area = 1.0 / area;
        let flags = tri[0].meta[3];
        let emissive = (flags & 4) != 0;
        let cutout = (flags & 2) != 0;
        let tile = tri[0].meta[2] as usize;
        let avg_depth = (p0[3] + p1[3] + p2[3]) * (1.0 / 3.0);
        let mip_idx = if cutout || avg_depth < 42.0 {
            0usize
        } else if avg_depth < 96.0 {
            1usize
        } else {
            2usize
        };
        let (mip_w, _mip_h, mip_px) = &mip_levels[mip_idx];
        let mip_w = *mip_w;
        let mip_tile = TILE_PX >> mip_idx;
        let mip_tile_f = mip_tile as f32;
        let tx0 = (tile % ATLAS_COLS) * mip_tile;
        let ty0 = (tile / ATLAS_COLS) * mip_tile;

        let c0 = [
            tri[0].color[0] as f32 * if emissive { 1.0 } else { sun_tint[0] },
            tri[0].color[1] as f32 * if emissive { 1.0 } else { sun_tint[1] },
            tri[0].color[2] as f32 * if emissive { 1.0 } else { sun_tint[2] },
        ];
        let c1 = [
            tri[1].color[0] as f32 * if emissive { 1.0 } else { sun_tint[0] },
            tri[1].color[1] as f32 * if emissive { 1.0 } else { sun_tint[1] },
            tri[1].color[2] as f32 * if emissive { 1.0 } else { sun_tint[2] },
        ];
        let c2 = [
            tri[2].color[0] as f32 * if emissive { 1.0 } else { sun_tint[0] },
            tri[2].color[1] as f32 * if emissive { 1.0 } else { sun_tint[1] },
            tri[2].color[2] as f32 * if emissive { 1.0 } else { sun_tint[2] },
        ];
        let u0 = tri[0].meta[0] as f32;
        let v0 = tri[0].meta[1] as f32;
        let u1 = tri[1].meta[0] as f32;
        let v1 = tri[1].meta[1] as f32;
        let u2 = tri[2].meta[0] as f32;
        let v2 = tri[2].meta[1] as f32;
        let iw0 = 1.0 / p0[3];
        let iw1 = 1.0 / p1[3];
        let iw2 = 1.0 / p2[3];
        let a_vert = tri[0].color[3] as f32 / 255.0;

        for py in min_y..=max_y {
            let fy_p = py as f32 + 0.5;
            let row = py * w;
            for px in min_x..=max_x {
                let fx_p = px as f32 + 0.5;
                let w0 =
                    ((p1[0] - fx_p) * (p2[1] - fy_p) - (p1[1] - fy_p) * (p2[0] - fx_p)) * inv_area;
                if w0 < 0.0 {
                    continue;
                }
                let w1 =
                    ((p2[0] - fx_p) * (p0[1] - fy_p) - (p2[1] - fy_p) * (p0[0] - fx_p)) * inv_area;
                if w1 < 0.0 {
                    continue;
                }
                let w2 = 1.0 - w0 - w1;
                if w2 < 0.0 {
                    continue;
                }

                let inv_z = w0 * iw0 + w1 * iw1 + w2 * iw2;
                let depth = 1.0 / inv_z;
                let idx = row + px;
                if depth >= zbuf[idx] {
                    continue;
                }

                let u = ((w0 * u0 * iw0 + w1 * u1 * iw1 + w2 * u2 * iw2) * depth).clamp(0.0, 0.999);
                let v = ((w0 * v0 * iw0 + w1 * v1 * iw1 + w2 * v2 * iw2) * depth).clamp(0.0, 0.999);
                let ax = tx0 + (u * mip_tile_f) as usize;
                let ay = ty0 + (v * mip_tile_f) as usize;
                let tp = (ay * mip_w + ax) * 4;
                let ta = mip_px[tp + 3];
                if cutout && ta < 76 {
                    continue;
                }
                let tr = mip_px[tp] as f32 * (1.0 / 255.0);
                let tg = mip_px[tp + 1] as f32 * (1.0 / 255.0);
                let tb = mip_px[tp + 2] as f32 * (1.0 / 255.0);

                let fog = ((depth - fog_start) / (fog_end - fog_start).max(1.0)).clamp(0.0, 1.0);
                let fog2 = fog * fog;
                let mut rr = ((w0 * c0[0] + w1 * c1[0] + w2 * c2[0]) * tr).clamp(0.0, 255.0);
                let mut gg = ((w0 * c0[1] + w1 * c1[1] + w2 * c2[1]) * tg).clamp(0.0, 255.0);
                let mut bb = ((w0 * c0[2] + w1 * c1[2] + w2 * c2[2]) * tb).clamp(0.0, 255.0);
                rr = rr + (horizon[0] * 255.0 - rr) * fog2;
                gg = gg + (horizon[1] * 255.0 - gg) * fog2;
                bb = bb + (horizon[2] * 255.0 - bb) * fog2;

                let o = idx * 4;
                if alpha_blend {
                    let a_frac = (a_vert * (ta as f32 / 255.0)).clamp(0.0, 0.92);
                    let inv_a = 1.0 - a_frac;
                    rgba[o] = (rr * a_frac + rgba[o] as f32 * inv_a) as u8;
                    rgba[o + 1] = (gg * a_frac + rgba[o + 1] as f32 * inv_a) as u8;
                    rgba[o + 2] = (bb * a_frac + rgba[o + 2] as f32 * inv_a) as u8;
                } else {
                    zbuf[idx] = depth;
                    rgba[o] = rr as u8;
                    rgba[o + 1] = gg as u8;
                    rgba[o + 2] = bb as u8;
                }
            }
        }
    };

    // Opaque pass: depth test + depth write. Quads expand via indices [0,1,2] and [0,2,3].
    for m in meshes {
        for quad in m.opaque.chunks_exact(4) {
            raster_tri([&quad[0], &quad[1], &quad[2]], false);
            raster_tri([&quad[0], &quad[2], &quad[3]], false);
        }
    }

    // Transparent pass: sort water quads back-to-front by view-space depth before
    // alpha-blending them against the opaque depth buffer.
    let view_depth =
        |p: [f32; 3]| -> f32 { vp[0][3] * p[0] + vp[1][3] * p[1] + vp[2][3] * p[2] + vp[3][3] };
    let mut water_quads: Vec<(f32, &[VoxelVertex])> = Vec::new();
    for m in meshes {
        for quad in m.water.chunks_exact(4) {
            let cx = (quad[0].pos[0] + quad[1].pos[0] + quad[2].pos[0] + quad[3].pos[0]) * 0.25;
            let cy = (quad[0].pos[1] + quad[1].pos[1] + quad[2].pos[1] + quad[3].pos[1]) * 0.25;
            let cz = (quad[0].pos[2] + quad[1].pos[2] + quad[2].pos[2] + quad[3].pos[2]) * 0.25;
            water_quads.push((view_depth([cx, cy, cz]), quad));
        }
    }
    water_quads.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, quad) in water_quads {
        raster_tri([&quad[0], &quad[1], &quad[2]], true);
        raster_tri([&quad[0], &quad[2], &quad[3]], true);
    }

    RenderImage {
        width: w,
        height: h,
        rgba,
    }
}
