//! Native OpenGL 3.3 Core (`eframe::glow`) 3D voxel world renderer for
//! BeichenBiomes exact vanilla worldgen.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, mpsc};

use beichen_seedmap::atlas::{ATLAS_BYTES, build_mipmapped_levels, load_best_atlas_rgba};
use beichen_seedmap::structures::StructurePlacement;
use beichen_seedmap::voxel3d::{ChunkMesh3D, SkyPreset, VoxelVertex, camera_view_proj};
use beichen_seedmap::{RenderImage, SEA_LEVEL};
use eframe::glow::{self, HasContext};

/// 3D navigation control mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CameraMode3D {
    Orbit,
    FreeFly,
}

/// Interactive 3D camera supporting both Orbit/Drone and Minecraft Spectator Free-Fly.
#[derive(Clone, Debug)]
pub struct Camera3D {
    pub mode: CameraMode3D,
    /// Orbit focus point (or eye position in FreeFly mode).
    pub pos: [f32; 3],
    pub distance: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub fov_deg: f32,
    pub fly_speed: f32,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self {
            mode: CameraMode3D::Orbit,
            pos: [0.0, 72.0, 0.0],
            distance: 115.0,
            yaw_deg: 42.0,
            pitch_deg: -32.0,
            fov_deg: 58.0,
            fly_speed: 65.0,
        }
    }
}

impl Camera3D {
    /// World-space camera eye position.
    pub fn eye(&self) -> [f32; 3] {
        match self.mode {
            CameraMode3D::Orbit => {
                let yaw = self.yaw_deg.to_radians();
                let pitch = self.pitch_deg.clamp(-86.0, 86.0).to_radians();
                let horiz = self.distance * pitch.cos();
                [
                    self.pos[0] + horiz * yaw.cos(),
                    self.pos[1] - self.distance * pitch.sin(),
                    self.pos[2] + horiz * yaw.sin(),
                ]
            }
            CameraMode3D::FreeFly => self.pos,
        }
    }

    /// World-space look-at target point.
    pub fn target(&self) -> [f32; 3] {
        match self.mode {
            CameraMode3D::Orbit => self.pos,
            CameraMode3D::FreeFly => {
                let fwd = self.forward();
                [
                    self.pos[0] + fwd[0],
                    self.pos[1] + fwd[1],
                    self.pos[2] + fwd[2],
                ]
            }
        }
    }

    /// Unit forward vector from camera eye toward look target.
    pub fn forward(&self) -> [f32; 3] {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.clamp(-86.0, 86.0).to_radians();
        match self.mode {
            CameraMode3D::Orbit => [
                -pitch.cos() * yaw.cos(),
                pitch.sin(),
                -pitch.cos() * yaw.sin(),
            ],
            CameraMode3D::FreeFly => [
                pitch.cos() * yaw.cos(),
                pitch.sin(),
                pitch.cos() * yaw.sin(),
            ],
        }
    }

    /// Horizontal XZ forward unit vector.
    pub fn forward_xz(&self) -> [f32; 2] {
        let f = self.forward();
        let len = (f[0] * f[0] + f[2] * f[2]).sqrt().max(1e-5);
        [f[0] / len, f[2] / len]
    }

    /// Horizontal XZ right unit vector (`forward × up`).
    pub fn right_xz(&self) -> [f32; 2] {
        let f = self.forward_xz();
        [-f[1], f[0]]
    }

    /// Ground focus `(x, z)` used to stream chunks and sync with the 2D map.
    pub fn stream_center_xz(&self) -> (f32, f32) {
        (self.pos[0], self.pos[2])
    }

    /// Switch smoothly between Orbit and FreeFly without jarring camera jumps.
    pub fn set_mode(&mut self, next: CameraMode3D) {
        if self.mode == next {
            return;
        }
        match (self.mode, next) {
            (CameraMode3D::Orbit, CameraMode3D::FreeFly) => {
                let eye = self.eye();
                self.pos = eye;
                self.yaw_deg = (self.yaw_deg + 180.0).rem_euclid(360.0);
                self.mode = CameraMode3D::FreeFly;
            }
            (CameraMode3D::FreeFly, CameraMode3D::Orbit) => {
                let fwd = self.forward();
                let dist = self.distance.clamp(24.0, 220.0);
                self.pos = [
                    self.pos[0] + fwd[0] * dist,
                    (self.pos[1] + fwd[1] * dist).clamp(-62.0, 316.0),
                    self.pos[2] + fwd[2] * dist,
                ];
                self.yaw_deg = (self.yaw_deg + 180.0).rem_euclid(360.0);
                self.mode = CameraMode3D::Orbit;
            }
            _ => {}
        }
    }

    /// Teleport camera focus cleanly over `(x, y, z)`.
    pub fn focus_on(&mut self, x: f32, y: f32, z: f32) {
        match self.mode {
            CameraMode3D::Orbit => {
                self.pos = [x, y, z];
            }
            CameraMode3D::FreeFly => {
                let lift = if y < 16.0 { 22.0 } else { 42.0 };
                self.pos = [x, (y + lift).clamp(-60.0, 316.0), z + 48.0];
                self.yaw_deg = -90.0;
                self.pitch_deg = -35.0;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// OpenGL 3.3 Core Hardware Renderer (`eframe::glow`)
// ---------------------------------------------------------------------------

/// Extra world-space margin kept around mesh bounds before frustum culling so
/// floating-point clipping at frustum planes can never drop a visible chunk.
const FRUSTUM_CULL_MARGIN: f32 = 0.5;
/// Maximum number of chunk meshes uploaded to the GPU per paint pass.
const UPLOAD_CHUNK_BUDGET: usize = 24;
/// Maximum vertex count uploaded per paint pass (at least one chunk is always
/// accepted so a very dense mesh still makes progress).
const UPLOAD_VERTEX_BUDGET: usize = 400_000;

/// Axis-aligned world-space bounds of one uploaded chunk mesh.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Aabb {
    min: [f32; 3],
    max: [f32; 3],
}

impl Aabb {
    fn from_vertices(verts: &[VoxelVertex]) -> Option<Self> {
        let first = verts.first()?;
        let mut min = first.pos;
        let mut max = first.pos;
        for v in &verts[1..] {
            for axis in 0..3 {
                min[axis] = min[axis].min(v.pos[axis]);
                max[axis] = max[axis].max(v.pos[axis]);
            }
        }
        Some(Self { min, max })
    }

    fn center(self) -> [f32; 3] {
        [
            (self.min[0] + self.max[0]) * 0.5,
            (self.min[1] + self.max[1]) * 0.5,
            (self.min[2] + self.max[2]) * 0.5,
        ]
    }
}

/// Normalized frustum clip plane: `normal · p + d >= 0` for visible points.
#[derive(Clone, Copy, Debug)]
struct Plane {
    normal: [f32; 3],
    d: f32,
}

/// Conservative view frustum extracted from a column-major `View * Projection`
/// matrix (`vp[column][row]`, matching `camera_view_proj` / GLSL uniforms).
#[derive(Clone, Copy, Debug)]
struct Frustum {
    planes: [Plane; 6],
}

impl Frustum {
    /// Returns `None` for degenerate or non-finite matrices so callers can
    /// safely fall back to drawing everything instead of culling visible work.
    fn from_view_proj(vp: &[[f32; 4]; 4]) -> Option<Self> {
        let row = |r: usize| [vp[0][r], vp[1][r], vp[2][r], vp[3][r]];
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);

        let make_plane = |a: [f32; 4], b: [f32; 4], sign: f32| -> Option<Plane> {
            let nx = a[0] + sign * b[0];
            let ny = a[1] + sign * b[1];
            let nz = a[2] + sign * b[2];
            let d = a[3] + sign * b[3];
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            if !len.is_finite() || len < 1e-6 || !d.is_finite() {
                return None;
            }
            Some(Plane {
                normal: [nx / len, ny / len, nz / len],
                d: d / len,
            })
        };

        Some(Self {
            planes: [
                make_plane(r3, r0, 1.0)?,  // left:   w + x >= 0
                make_plane(r3, r0, -1.0)?, // right:  w - x >= 0
                make_plane(r3, r1, 1.0)?,  // bottom: w + y >= 0
                make_plane(r3, r1, -1.0)?, // top:    w - y >= 0
                make_plane(r3, r2, 1.0)?,  // near:   w + z >= 0
                make_plane(r3, r2, -1.0)?, // far:    w - z >= 0
            ],
        })
    }

    /// Conservative AABB vs. frustum test using the positive vertex of the
    /// box for each plane. Returns `false` only when the box is fully outside
    /// at least one plane (with [`FRUSTUM_CULL_MARGIN`] safety padding).
    fn intersects(&self, bounds: &Aabb) -> bool {
        let min = [
            bounds.min[0] - FRUSTUM_CULL_MARGIN,
            bounds.min[1] - FRUSTUM_CULL_MARGIN,
            bounds.min[2] - FRUSTUM_CULL_MARGIN,
        ];
        let max = [
            bounds.max[0] + FRUSTUM_CULL_MARGIN,
            bounds.max[1] + FRUSTUM_CULL_MARGIN,
            bounds.max[2] + FRUSTUM_CULL_MARGIN,
        ];
        for plane in &self.planes {
            let px = if plane.normal[0] >= 0.0 {
                max[0]
            } else {
                min[0]
            };
            let py = if plane.normal[1] >= 0.0 {
                max[1]
            } else {
                min[1]
            };
            let pz = if plane.normal[2] >= 0.0 {
                max[2]
            } else {
                min[2]
            };
            let dist = plane.normal[0] * px + plane.normal[1] * py + plane.normal[2] * pz + plane.d;
            if dist < 0.0 {
                return false;
            }
        }
        true
    }
}

#[inline]
fn cull_allows(frustum: Option<&Frustum>, bounds: &Aabb) -> bool {
    frustum.map_or(true, |f| f.intersects(bounds))
}

#[inline]
fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// Chunk mesh buffers store quad lists (4 vertices per quad); each quad emits
/// two indexed triangles `[0, 1, 2, 0, 2, 3]`.
#[inline]
fn triangles_from_vertex_counts(opaque_verts: usize, water_verts: usize) -> usize {
    ((opaque_verts / 4) + (water_verts / 4)) * 2
}

/// GPU geometry for one indexed terrain list (opaque or water quads).
struct GpuMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    index_count: i32,
    bounds: Aabb,
}

impl GpuMesh {
    unsafe fn upload_quads(
        gl: &glow::Context,
        verts: &[VoxelVertex],
        quad_ebo: glow::Buffer,
    ) -> Option<Self> {
        let quad_count = verts.len() / 4;
        if quad_count == 0 {
            return None;
        }
        let used = &verts[..quad_count * 4];
        let bounds = Aabb::from_vertices(used)?;
        let (vao, vbo) = unsafe { create_voxel_vao_vbo(gl) }?;
        unsafe {
            gl.bind_vertex_array(Some(vao));
            // The shared EBO lives in the VAO's element binding; growing the
            // same buffer object later keeps every VAO valid.
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(quad_ebo));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes =
                std::slice::from_raw_parts(used.as_ptr() as *const u8, std::mem::size_of_val(used));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            configure_voxel_vertex_layout(gl);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
        }
        Some(Self {
            vao,
            vbo,
            index_count: (quad_count * 6) as i32,
            bounds,
        })
    }

    unsafe fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
        }
    }
}

/// GPU geometry for the non-indexed triangle-list overlay.
struct GpuOverlayMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    vert_count: i32,
}

impl GpuOverlayMesh {
    unsafe fn upload_triangles(gl: &glow::Context, verts: &[VoxelVertex]) -> Option<Self> {
        if verts.is_empty() {
            return None;
        }
        let (vao, vbo) = unsafe { create_voxel_vao_vbo(gl) }?;
        unsafe {
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes = std::slice::from_raw_parts(
                verts.as_ptr() as *const u8,
                std::mem::size_of_val(verts),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            configure_voxel_vertex_layout(gl);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
        }
        Some(Self {
            vao,
            vbo,
            vert_count: verts.len() as i32,
        })
    }

    unsafe fn destroy(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
        }
    }
}

unsafe fn create_voxel_vao_vbo(gl: &glow::Context) -> Option<(glow::VertexArray, glow::Buffer)> {
    unsafe {
        let vao = gl.create_vertex_array().ok()?;
        match gl.create_buffer() {
            Ok(vbo) => Some((vao, vbo)),
            Err(_) => {
                gl.delete_vertex_array(vao);
                None
            }
        }
    }
}

unsafe fn configure_voxel_vertex_layout(gl: &glow::Context) {
    unsafe {
        let stride = std::mem::size_of::<VoxelVertex>() as i32; // 20 bytes
        // loc 0: vec3 a_pos
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
        // loc 1: vec4 a_color (u8x4 normalized)
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 4, glow::UNSIGNED_BYTE, true, stride, 12);
        // loc 2: vec4 a_meta (u8x4 unnormalized: [u_bit, v_bit, tile_id, flags])
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, false, stride, 16);
    }
}

struct GpuChunk {
    opaque: Option<GpuMesh>,
    water: Option<GpuMesh>,
    tri_count: usize,
}

impl GpuChunk {
    unsafe fn destroy(&self, gl: &glow::Context) {
        if let Some(m) = &self.opaque {
            unsafe { m.destroy(gl) };
        }
        if let Some(m) = &self.water {
            unsafe { m.destroy(gl) };
        }
    }
}

/// Active streaming retention window; chunks and pending uploads outside it are
/// dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvictWindow {
    cx: i32,
    cz: i32,
    keep_radius: i32,
}

impl EvictWindow {
    fn contains(&self, cx: i32, cz: i32) -> bool {
        let dx = i64::from(cx) - i64::from(self.cx);
        let dz = i64::from(cz) - i64::from(self.cz);
        let r = i64::from(self.keep_radius.max(0)) + 2;
        dx * dx + dz * dz <= r * r
    }
}

/// Parameters passed to the GL paint callback each frame.
#[derive(Clone)]
pub struct Frame3DParams {
    pub vp: [[f32; 4]; 4],
    pub eye: [f32; 3],
    pub forward: [f32; 3],
    pub sky: SkyPreset,
    pub fog_start: f32,
    pub fog_end: f32,
    pub time_sec: f32,
    pub block_edges: bool,
}

struct SkyUniforms {
    zenith: Option<glow::UniformLocation>,
    horizon: Option<glow::UniformLocation>,
    sun_dir: Option<glow::UniformLocation>,
    forward: Option<glow::UniformLocation>,
    time: Option<glow::UniformLocation>,
}

impl SkyUniforms {
    unsafe fn query(gl: &glow::Context, prog: glow::Program) -> Self {
        unsafe {
            Self {
                zenith: gl.get_uniform_location(prog, "u_zenith"),
                horizon: gl.get_uniform_location(prog, "u_horizon"),
                sun_dir: gl.get_uniform_location(prog, "u_sun_dir"),
                forward: gl.get_uniform_location(prog, "u_forward"),
                time: gl.get_uniform_location(prog, "u_time"),
            }
        }
    }
}

struct VoxelUniforms {
    atlas: Option<glow::UniformLocation>,
    vp: Option<glow::UniformLocation>,
    eye: Option<glow::UniformLocation>,
    horizon: Option<glow::UniformLocation>,
    sun_tint: Option<glow::UniformLocation>,
    fog_start: Option<glow::UniformLocation>,
    fog_end: Option<glow::UniformLocation>,
    time: Option<glow::UniformLocation>,
    block_edges: Option<glow::UniformLocation>,
}

impl VoxelUniforms {
    unsafe fn query(gl: &glow::Context, prog: glow::Program) -> Self {
        unsafe {
            Self {
                atlas: gl.get_uniform_location(prog, "u_atlas"),
                vp: gl.get_uniform_location(prog, "u_vp"),
                eye: gl.get_uniform_location(prog, "u_eye"),
                horizon: gl.get_uniform_location(prog, "u_horizon"),
                sun_tint: gl.get_uniform_location(prog, "u_sun_tint"),
                fog_start: gl.get_uniform_location(prog, "u_fog_start"),
                fog_end: gl.get_uniform_location(prog, "u_fog_end"),
                time: gl.get_uniform_location(prog, "u_time"),
                block_edges: gl.get_uniform_location(prog, "u_block_edges"),
            }
        }
    }
}

struct OverlayUniforms {
    vp: Option<glow::UniformLocation>,
    time: Option<glow::UniformLocation>,
}

impl OverlayUniforms {
    unsafe fn query(gl: &glow::Context, prog: glow::Program) -> Self {
        unsafe {
            Self {
                vp: gl.get_uniform_location(prog, "u_vp"),
                time: gl.get_uniform_location(prog, "u_time"),
            }
        }
    }
}

/// Shared OpenGL 3D state held inside `Arc<Mutex<Gl3DState>>` for `egui_glow::CallbackFn`.
pub struct Gl3DState {
    sky_prog: glow::Program,
    sky_vao: glow::VertexArray,
    voxel_prog: glow::Program,
    overlay_prog: glow::Program,
    sky_uniforms: SkyUniforms,
    voxel_uniforms: VoxelUniforms,
    overlay_uniforms: OverlayUniforms,
    atlas_tex: glow::Texture,
    pending_atlas: Option<Vec<u8>>,

    /// Shared growing index buffer holding `[0,1,2, 0,2,3]` for each quad.
    quad_ebo: glow::Buffer,
    quad_ebo_quads: usize,

    /// Map of loaded chunk key -> slot index in `slots`.
    chunks: HashMap<(i32, i32), usize>,
    slots: Vec<Option<GpuChunk>>,
    free_slots: Vec<usize>,
    pending_uploads: VecDeque<ChunkMesh3D>,
    clear_requested: bool,
    evict_window: Option<EvictWindow>,
    evict_dirty: bool,

    /// Per-frame visibility scratch (reused across frames, never reallocated in paint).
    opaque_draw: Vec<(f32, usize)>,
    water_draw: Vec<(f32, usize)>,
    evict_scratch: Vec<(i32, i32)>,
    sorted_view: Option<([[f32; 4]; 4], [f32; 3])>,
    capture: Option<mpsc::Sender<Result<RenderImage, String>>>,

    overlay_mesh: Option<GpuOverlayMesh>,
    pending_overlay: Option<Vec<VoxelVertex>>,

    pub loaded_chunks: usize,
    pub total_triangles: usize,
    pub official_textures: bool,
}

const SKY_VS: &str = r#"#version 330 core
out vec2 v_uv;
void main() {
    vec2 pos = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
    v_uv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.9999, 1.0);
}
"#;

const SKY_FS: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 FragColor;
uniform vec3 u_zenith;
uniform vec3 u_horizon;
uniform vec3 u_sun_dir;
uniform vec3 u_forward;
uniform float u_time;

float cloud_hash(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

void main() {
    float h = clamp(v_uv.y, 0.0, 1.0);
    float k = smoothstep(0.08, 0.92, h);
    vec3 col = mix(u_horizon, u_zenith, k);
    // Soft sun glow on the upper horizon when facing toward the sun.
    vec3 right = normalize(cross(u_forward, vec3(0.0, 1.0, 0.0)));
    vec3 up = cross(right, u_forward);
    vec3 ray = normalize(u_forward + right * ((v_uv.x - 0.5) * 1.45) + up * ((v_uv.y - 0.5) * 0.95));
    float sun_dot = max(dot(ray, normalize(u_sun_dir)), 0.0);
    col += vec3(1.0, 0.93, 0.74) * pow(sun_dot, 32.0) * 0.36;

    // Subtle classic Minecraft blocky cloud deck high in the sky!
    if (ray.y > 0.045) {
        vec2 cp = (ray.xz / ray.y) * 1.9 + vec2(u_time * 0.025, 0.0);
        vec2 cell = floor(cp * 2.2);
        float c0 = cloud_hash(cell);
        float c1 = cloud_hash(cell + vec2(1.0, 0.0));
        float cloud = step(0.68, mix(c0, c1, 0.35));
        float fade = smoothstep(0.045, 0.24, ray.y) * (1.0 - smoothstep(0.75, 0.98, ray.y));
        vec3 cloud_col = mix(u_horizon * 1.06, vec3(0.98, 0.98, 1.0), 0.72);
        col = mix(col, cloud_col, cloud * fade * 0.52);
    }
    FragColor = vec4(col, 1.0);
}
"#;

const VOXEL_VS: &str = r#"#version 330 core
layout (location = 0) in vec3 a_pos;
layout (location = 1) in vec4 a_color;
layout (location = 2) in vec4 a_meta;

const vec2 TILE_SIZE = vec2(1.0 / 16.0, 1.0 / 16.0);
uniform mat4 u_vp;

out vec4 v_color;
out vec3 v_world_pos;
out vec2 v_uv;
flat out vec2 v_tile_origin;
flat out int v_flags;

void main() {
    v_color = a_color;
    v_world_pos = a_pos;
    v_uv = a_meta.xy;
    float tid = floor(a_meta.z + 0.5);
    v_tile_origin = vec2(mod(tid, 16.0), floor(tid / 16.0)) * TILE_SIZE;
    v_flags = int(a_meta.w + 0.5);
    gl_Position = u_vp * vec4(a_pos, 1.0);
}
"#;

const VOXEL_FS: &str = r#"#version 330 core
const vec2 TILE_SIZE = vec2(1.0 / 16.0, 1.0 / 16.0);

in vec4 v_color;
in vec3 v_world_pos;
in vec2 v_uv;
flat in vec2 v_tile_origin;
flat in int v_flags;

out vec4 FragColor;

uniform sampler2D u_atlas;
uniform vec3 u_eye;
uniform vec3 u_horizon;
uniform vec3 u_sun_tint;
uniform float u_fog_start;
uniform float u_fog_end;
uniform float u_time;
uniform int u_block_edges;

void main() {
    float dist = length(v_world_pos - u_eye);
    bool is_water = (v_flags & 1) != 0;
    bool is_cutout = (v_flags & 2) != 0;
    bool is_emissive = (v_flags & 4) != 0;

    // Replay-grade per-tile mipmapped UV sampling (textureGrad prevents cross-tile bleed!).
    vec2 ddx = dFdx(v_uv) * TILE_SIZE;
    vec2 ddy = dFdy(v_uv) * TILE_SIZE;
    vec2 tiled = clamp(v_uv, 0.0, 1.0);
    vec2 uv = v_tile_origin + (vec2(0.002) + tiled * vec2(0.996)) * TILE_SIZE;
    vec4 tex = textureGrad(u_atlas, uv, ddx, ddy);

    if (is_cutout && tex.a < 0.30) {
        discard;
    }

    vec3 col = tex.rgb * v_color.rgb;
    if (!is_emissive) {
        col *= u_sun_tint;
    } else {
        col *= 1.15;
    }

    // Optional subtle block-edge micro-definition up close.
    if (u_block_edges != 0 && !is_water && dist < 80.0) {
        vec3 f = abs(fract(v_world_pos + 0.0005) - 0.5);
        float edge = max(max(min(f.x, f.y), min(f.y, f.z)), min(f.x, f.z));
        float line = smoothstep(0.465, 0.495, edge);
        float fade = 1.0 - smoothstep(20.0, 80.0, dist);
        col *= (1.0 - line * fade * 0.06);
    }

    float alpha = v_color.a;
    if (is_water) {
        float wave = sin(v_world_pos.x * 0.8 + u_time * 2.2) * cos(v_world_pos.z * 0.8 - u_time * 1.8);
        col += vec3(0.03, 0.05, 0.07) * wave;
        vec3 view_dir = normalize(u_eye - v_world_pos);
        float fresnel = pow(1.0 - clamp(abs(view_dir.y), 0.0, 1.0), 3.0);
        col = mix(col, u_horizon * 1.04, fresnel * 0.42);
        alpha = clamp(tex.a * (v_color.a + fresnel * 0.22), 0.25, 0.94);
    }

    // Smooth atmospheric horizon distance fog.
    float fog_t = clamp((dist - u_fog_start) / max(u_fog_end - u_fog_start, 1.0), 0.0, 1.0);
    float fog = fog_t * fog_t;
    col = mix(col, u_horizon, fog);

    FragColor = vec4(col, alpha);
}
"#;

const OVERLAY_VS: &str = r#"#version 330 core
layout (location = 0) in vec3 a_pos;
layout (location = 1) in vec4 a_color;
layout (location = 2) in vec4 a_meta;

uniform mat4 u_vp;

out vec4 v_color;
out vec3 v_world_pos;

void main() {
    v_color = a_color;
    v_world_pos = a_pos;
    gl_Position = u_vp * vec4(a_pos, 1.0);
}
"#;

const OVERLAY_FS: &str = r#"#version 330 core
in vec4 v_color;
in vec3 v_world_pos;
out vec4 FragColor;
uniform float u_time;
void main() {
    // Gentle vertical animated shimmer on world border & structure beacons.
    float stripe = 0.85 + 0.15 * sin(v_world_pos.y * 0.35 - u_time * 3.0);
    FragColor = vec4(v_color.rgb * stripe, v_color.a);
}
"#;

unsafe fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
) -> Result<glow::Program, String> {
    unsafe {
        let prog = gl.create_program()?;
        let vs = gl.create_shader(glow::VERTEX_SHADER)?;
        gl.shader_source(vs, vs_src);
        gl.compile_shader(vs);
        if !gl.get_shader_compile_status(vs) {
            let log = gl.get_shader_info_log(vs);
            gl.delete_shader(vs);
            gl.delete_program(prog);
            return Err(format!("VS compile: {log}"));
        }
        let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
        gl.shader_source(fs, fs_src);
        gl.compile_shader(fs);
        if !gl.get_shader_compile_status(fs) {
            let log = gl.get_shader_info_log(fs);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            gl.delete_program(prog);
            return Err(format!("FS compile: {log}"));
        }
        gl.attach_shader(prog, vs);
        gl.attach_shader(prog, fs);
        gl.link_program(prog);
        gl.detach_shader(prog, vs);
        gl.detach_shader(prog, fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(format!("Program link: {log}"));
        }
        Ok(prog)
    }
}

unsafe fn upload_mipmapped_atlas(gl: &glow::Context, tex: glow::Texture, base_rgba: &[u8]) {
    let levels = build_mipmapped_levels(base_rgba);
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        for (lvl, (w, h, pixels)) in levels.iter().enumerate() {
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                lvl as i32,
                glow::RGBA as i32,
                *w as i32,
                *h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(pixels.as_slice())),
            );
        }
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_BASE_LEVEL, 0);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, 4);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::NEAREST_MIPMAP_LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::NEAREST as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

impl Gl3DState {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let sky_prog = compile_program(gl, SKY_VS, SKY_FS)?;
            let sky_vao = match gl.create_vertex_array() {
                Ok(v) => v,
                Err(err) => {
                    gl.delete_program(sky_prog);
                    return Err(err);
                }
            };
            let voxel_prog = match compile_program(gl, VOXEL_VS, VOXEL_FS) {
                Ok(p) => p,
                Err(err) => {
                    gl.delete_vertex_array(sky_vao);
                    gl.delete_program(sky_prog);
                    return Err(err);
                }
            };
            let overlay_prog = match compile_program(gl, OVERLAY_VS, OVERLAY_FS) {
                Ok(p) => p,
                Err(err) => {
                    gl.delete_program(voxel_prog);
                    gl.delete_vertex_array(sky_vao);
                    gl.delete_program(sky_prog);
                    return Err(err);
                }
            };
            let atlas_tex = match gl.create_texture() {
                Ok(t) => t,
                Err(err) => {
                    gl.delete_program(overlay_prog);
                    gl.delete_program(voxel_prog);
                    gl.delete_vertex_array(sky_vao);
                    gl.delete_program(sky_prog);
                    return Err(err);
                }
            };
            let quad_ebo = match gl.create_buffer() {
                Ok(b) => b,
                Err(err) => {
                    gl.delete_texture(atlas_tex);
                    gl.delete_program(overlay_prog);
                    gl.delete_program(voxel_prog);
                    gl.delete_vertex_array(sky_vao);
                    gl.delete_program(sky_prog);
                    return Err(err);
                }
            };
            let sky_uniforms = SkyUniforms::query(gl, sky_prog);
            let voxel_uniforms = VoxelUniforms::query(gl, voxel_prog);
            let overlay_uniforms = OverlayUniforms::query(gl, overlay_prog);
            let (init_atlas, official) = load_best_atlas_rgba();
            upload_mipmapped_atlas(gl, atlas_tex, &init_atlas);
            Ok(Self {
                sky_prog,
                sky_vao,
                voxel_prog,
                overlay_prog,
                sky_uniforms,
                voxel_uniforms,
                overlay_uniforms,
                atlas_tex,
                pending_atlas: None,
                quad_ebo,
                quad_ebo_quads: 0,
                chunks: HashMap::new(),
                slots: Vec::new(),
                free_slots: Vec::new(),
                pending_uploads: VecDeque::new(),
                clear_requested: false,
                evict_window: None,
                evict_dirty: false,
                opaque_draw: Vec::new(),
                water_draw: Vec::new(),
                evict_scratch: Vec::new(),
                sorted_view: None,
                capture: None,
                overlay_mesh: None,
                pending_overlay: None,
                loaded_chunks: 0,
                total_triangles: 0,
                official_textures: official,
            })
        }
    }

    /// Hot-swap the 4-level mipmapped OpenGL block atlas on the next paint pass.
    pub fn queue_atlas_rgba(&mut self, rgba: Vec<u8>, official: bool) {
        if rgba.len() == ATLAS_BYTES {
            self.pending_atlas = Some(rgba);
            self.official_textures = official;
        }
    }

    /// Queue a full GPU chunk invalidation. Pending meshes are dropped now;
    /// GPU buffers are deleted on the next paint pass (when GL is current).
    /// Loaded keys/chunk counts are logically cleared immediately so callers
    /// never observe stale keys from the previous generation.
    pub fn queue_clear(&mut self) {
        self.capture = None;
        self.clear_requested = true;
        self.pending_uploads.clear();
        self.loaded_chunks = 0;
        self.total_triangles = 0;
        self.opaque_draw.clear();
        self.water_draw.clear();
        self.evict_scratch.clear();
        self.evict_dirty = false;
    }

    pub fn queue_uploads(&mut self, mut meshes: Vec<ChunkMesh3D>) {
        if meshes.is_empty() {
            return;
        }
        if let Some(win) = self.evict_window {
            meshes.retain(|m| win.contains(m.cx, m.cz));
        }
        self.pending_uploads.extend(meshes);
    }

    pub fn set_evict_window(&mut self, cx: i32, cz: i32, keep_radius: i32) {
        let win = EvictWindow {
            cx,
            cz,
            keep_radius: keep_radius.max(0),
        };
        if self.evict_window == Some(win) {
            return;
        }
        self.evict_window = Some(win);
        self.evict_dirty = true;
        self.pending_uploads.retain(|m| win.contains(m.cx, m.cz));
    }

    pub fn set_overlay_verts(&mut self, verts: Vec<VoxelVertex>) {
        self.pending_overlay = Some(verts);
    }

    pub fn loaded_keys(&self) -> HashSet<(i32, i32)> {
        let mut s = HashSet::with_capacity(self.chunks.len() + self.pending_uploads.len());
        if !self.clear_requested {
            s.extend(self.chunks.keys().copied());
        }
        s.extend(self.pending_uploads.iter().map(|m| (m.cx, m.cz)));
        s
    }

    pub fn pending_len(&self) -> usize {
        self.pending_uploads.len()
    }

    unsafe fn ensure_quad_index_capacity(&mut self, gl: &glow::Context, quad_count: usize) {
        if quad_count <= self.quad_ebo_quads {
            return;
        }
        let capacity = quad_count
            .checked_next_power_of_two()
            .unwrap_or(quad_count)
            .max(256);
        let mut indices: Vec<u32> = Vec::with_capacity(capacity * 6);
        for q in 0..capacity {
            let base = (q * 4) as u32;
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        unsafe {
            // ELEMENT_ARRAY_BUFFER binding is VAO state in core GL; use the
            // always-present sky VAO while growing the shared index storage.
            gl.bind_vertex_array(Some(self.sky_vao));
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.quad_ebo));
            let bytes = std::slice::from_raw_parts(
                indices.as_ptr() as *const u8,
                std::mem::size_of_val(indices.as_slice()),
            );
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
            gl.bind_vertex_array(None);
        }
        self.quad_ebo_quads = capacity;
    }

    unsafe fn upload_chunk(&mut self, gl: &glow::Context, mesh: ChunkMesh3D) {
        self.sorted_view = None;
        let opaque_quads = mesh.opaque.len() / 4;
        let water_quads = mesh.water.len() / 4;
        let max_quads = opaque_quads.max(water_quads);
        if max_quads > 0 {
            unsafe { self.ensure_quad_index_capacity(gl, max_quads) };
        }
        let quad_ebo = self.quad_ebo;
        let opaque = unsafe { GpuMesh::upload_quads(gl, &mesh.opaque, quad_ebo) };
        let water = unsafe { GpuMesh::upload_quads(gl, &mesh.water, quad_ebo) };
        let tri_count = triangles_from_vertex_counts(mesh.opaque.len(), mesh.water.len());
        let key = (mesh.cx, mesh.cz);
        let new_chunk = GpuChunk {
            opaque,
            water,
            tri_count,
        };

        if let Some(&slot_idx) = self.chunks.get(&key) {
            let old = self.slots[slot_idx]
                .replace(new_chunk)
                .expect("loaded chunk slot must exist");
            self.total_triangles = self.total_triangles - old.tri_count + tri_count;
            unsafe { old.destroy(gl) };
            return;
        }

        let slot_idx = match self.free_slots.pop() {
            Some(idx) => {
                self.slots[idx] = Some(new_chunk);
                idx
            }
            None => {
                let idx = self.slots.len();
                self.slots.push(Some(new_chunk));
                idx
            }
        };
        self.chunks.insert(key, slot_idx);
        self.total_triangles = self.total_triangles.saturating_add(tri_count);
    }

    unsafe fn remove_chunk(&mut self, gl: &glow::Context, key: (i32, i32)) {
        let Some(slot_idx) = self.chunks.remove(&key) else {
            return;
        };
        self.sorted_view = None;
        let chunk = self.slots[slot_idx]
            .take()
            .expect("loaded chunk slot must exist");
        self.total_triangles -= chunk.tri_count;
        unsafe { chunk.destroy(gl) };
        self.free_slots.push(slot_idx);
    }

    unsafe fn clear_chunks_gpu(&mut self, gl: &glow::Context) {
        self.sorted_view = None;
        self.chunks.clear();
        self.free_slots.clear();
        for slot in self.slots.drain(..) {
            if let Some(chunk) = slot {
                unsafe { chunk.destroy(gl) };
            }
        }
    }

    /// Capture the actual view before egui adds the HUD. Only a requested
    /// screenshot incurs a GPU readback; encoding runs off the render thread.
    pub fn capture_next_frame(&mut self) -> mpsc::Receiver<Result<RenderImage, String>> {
        let (tx, rx) = mpsc::channel();
        self.capture = Some(tx);
        rx
    }

    /// Execute deferred GL uploads/evictions and draw the complete 3D scene.
    pub fn paint(
        &mut self,
        gl: &glow::Context,
        info: &eframe::egui::PaintCallbackInfo,
        params: &Frame3DParams,
    ) {
        unsafe {
            // 1. Apply pending clears / evictions / bounded GPU uploads inside the active GL context.
            if self.clear_requested {
                self.clear_chunks_gpu(gl);
                self.loaded_chunks = 0;
                self.total_triangles = 0;
                self.evict_dirty = false;
                self.clear_requested = false;
            }

            if self.evict_dirty {
                self.evict_dirty = false;
                if let Some(win) = self.evict_window {
                    self.evict_scratch.clear();
                    {
                        let chunks = &self.chunks;
                        let scratch = &mut self.evict_scratch;
                        for &key in chunks.keys() {
                            if !win.contains(key.0, key.1) {
                                scratch.push(key);
                            }
                        }
                    }
                    for i in 0..self.evict_scratch.len() {
                        let key = self.evict_scratch[i];
                        self.remove_chunk(gl, key);
                    }
                }
            }

            // Upload a bounded number of chunk meshes per frame so UI stays
            // silky at 60–144 FPS without unbounded GPU burst work.
            let mut uploaded_count = 0usize;
            let mut uploaded_vertices = 0usize;
            while uploaded_count < UPLOAD_CHUNK_BUDGET {
                let vertex_work = match self.pending_uploads.front() {
                    Some(mesh) => mesh.opaque.len().saturating_add(mesh.water.len()),
                    None => break,
                };
                if uploaded_count > 0
                    && uploaded_vertices.saturating_add(vertex_work) > UPLOAD_VERTEX_BUDGET
                {
                    break;
                }
                let Some(mesh) = self.pending_uploads.pop_front() else {
                    break;
                };
                if let Some(win) = self.evict_window {
                    if !win.contains(mesh.cx, mesh.cz) {
                        continue;
                    }
                }
                uploaded_count += 1;
                uploaded_vertices = uploaded_vertices.saturating_add(vertex_work);
                self.upload_chunk(gl, mesh);
            }
            self.loaded_chunks = self.chunks.len();

            if let Some(atlas_rgba) = self.pending_atlas.take() {
                upload_mipmapped_atlas(gl, self.atlas_tex, &atlas_rgba);
            }

            if let Some(ov) = self.pending_overlay.take() {
                if let Some(old) = self.overlay_mesh.take() {
                    old.destroy(gl);
                }
                self.overlay_mesh = GpuOverlayMesh::upload_triangles(gl, &ov);
            }

            // 2. Configure viewport & scissor to exact 3D panel rect.
            let vp = info.viewport_in_pixels();
            let clip = info.clip_rect_in_pixels();
            gl.viewport(vp.left_px, vp.from_bottom_px, vp.width_px, vp.height_px);
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                clip.left_px,
                clip.from_bottom_px,
                clip.width_px,
                clip.height_px,
            );

            let horiz = params.sky.sky_horizon();
            let zenith = params.sky.sky_zenith();
            let sun_dir = params.sky.sun_dir();
            let sun_tint = params.sky.sun_tint();

            gl.clear_color(horiz[0], horiz[1], horiz[2], 1.0);
            gl.depth_mask(true);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);

            // 3. Draw procedural sky gradient + sun glow.
            gl.disable(glow::DEPTH_TEST);
            gl.depth_mask(false);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.sky_prog));
            {
                let u = &self.sky_uniforms;
                gl.uniform_3_f32(u.zenith.as_ref(), zenith[0], zenith[1], zenith[2]);
                gl.uniform_3_f32(u.horizon.as_ref(), horiz[0], horiz[1], horiz[2]);
                gl.uniform_3_f32(u.sun_dir.as_ref(), sun_dir[0], sun_dir[1], sun_dir[2]);
                gl.uniform_3_f32(
                    u.forward.as_ref(),
                    params.forward[0],
                    params.forward[1],
                    params.forward[2],
                );
                gl.uniform_1_f32(u.time.as_ref(), params.time_sec);
            }
            gl.bind_vertex_array(Some(self.sky_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // 4. Draw opaque 3D voxel terrain, trees, caves, and structures.
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.enable(glow::CULL_FACE);
            gl.cull_face(glow::BACK);
            gl.front_face(glow::CCW);

            let vp_flat: [f32; 16] = std::mem::transmute(params.vp);
            gl.use_program(Some(self.voxel_prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas_tex));
            {
                let u = &self.voxel_uniforms;
                gl.uniform_1_i32(u.atlas.as_ref(), 0);
                gl.uniform_matrix_4_f32_slice(u.vp.as_ref(), false, &vp_flat);
                gl.uniform_3_f32(u.eye.as_ref(), params.eye[0], params.eye[1], params.eye[2]);
                gl.uniform_3_f32(u.horizon.as_ref(), horiz[0], horiz[1], horiz[2]);
                gl.uniform_3_f32(u.sun_tint.as_ref(), sun_tint[0], sun_tint[1], sun_tint[2]);
                gl.uniform_1_f32(u.fog_start.as_ref(), params.fog_start);
                gl.uniform_1_f32(u.fog_end.as_ref(), params.fog_end);
                gl.uniform_1_f32(u.time.as_ref(), params.time_sec);
                gl.uniform_1_i32(u.block_edges.as_ref(), i32::from(params.block_edges));
            }

            // Frustum culling uses each mesh's actual vertex bounds (including
            // true vertical extents), so tall chunks are kept visible and
            // sliced (low Y-cut) geometry still culls correctly.
            let view = (params.vp, params.eye);
            if self.sorted_view != Some(view) {
                self.sorted_view = Some(view);
                let frustum = Frustum::from_view_proj(&params.vp);
                self.opaque_draw.clear();
                self.water_draw.clear();
                let slots = &self.slots;
                let opaque_draw = &mut self.opaque_draw;
                let water_draw = &mut self.water_draw;
                for (slot_idx, slot) in slots.iter().enumerate() {
                    let Some(chunk) = slot.as_ref() else {
                        continue;
                    };
                    if let Some(mesh) = &chunk.opaque {
                        if cull_allows(frustum.as_ref(), &mesh.bounds) {
                            let d = distance_sq(mesh.bounds.center(), params.eye);
                            opaque_draw.push((d, slot_idx));
                        }
                    }
                    if let Some(mesh) = &chunk.water {
                        if cull_allows(frustum.as_ref(), &mesh.bounds) {
                            let d = distance_sq(mesh.bounds.center(), params.eye);
                            water_draw.push((d, slot_idx));
                        }
                    }
                }
                // Near-first opaque, far-to-near translucent water.
                opaque_draw
                    .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                water_draw.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            }

            for &(_, slot_idx) in &self.opaque_draw {
                if let Some(chunk) = self.slots.get(slot_idx).and_then(|s| s.as_ref()) {
                    if let Some(mesh) = &chunk.opaque {
                        gl.bind_vertex_array(Some(mesh.vao));
                        gl.draw_elements(glow::TRIANGLES, mesh.index_count, glow::UNSIGNED_INT, 0);
                    }
                }
            }

            // 5. Draw translucent shimmering water pass.
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.depth_mask(false);
            gl.disable(glow::CULL_FACE);

            for &(_, slot_idx) in &self.water_draw {
                if let Some(chunk) = self.slots.get(slot_idx).and_then(|s| s.as_ref()) {
                    if let Some(mesh) = &chunk.water {
                        gl.bind_vertex_array(Some(mesh.vao));
                        gl.draw_elements(glow::TRIANGLES, mesh.index_count, glow::UNSIGNED_INT, 0);
                    }
                }
            }

            // 6. Draw translucent World Border walls + Structure/Origin/Spawn 3D beacons.
            if let Some(ov) = &self.overlay_mesh {
                gl.use_program(Some(self.overlay_prog));
                let u = &self.overlay_uniforms;
                gl.uniform_matrix_4_f32_slice(u.vp.as_ref(), false, &vp_flat);
                gl.uniform_1_f32(u.time.as_ref(), params.time_sec);
                gl.bind_vertex_array(Some(ov.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, ov.vert_count);
            }

            if let Some(tx) = self.capture.take() {
                let width = vp.width_px as usize;
                let height = vp.height_px as usize;
                let pixels = if self.loaded_chunks == 0 || width == 0 || height == 0 {
                    Err("Wait for terrain to load before saving".to_owned())
                } else {
                    let mut rgba = vec![0; width * height * 4];
                    gl.read_pixels(
                        vp.left_px,
                        vp.from_bottom_px,
                        vp.width_px,
                        vp.height_px,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut rgba)),
                    );
                    match gl.get_error() {
                        glow::NO_ERROR => Ok(RenderImage {
                            width,
                            height,
                            rgba,
                        }),
                        error => Err(format!("OpenGL framebuffer read failed ({error:#x})")),
                    }
                };
                let _ = tx.send(pixels);
            }

            // 7. Restore clean GL state for egui_glow.
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.depth_mask(true);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
        }
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            self.clear_chunks_gpu(gl);
            self.pending_uploads.clear();
            self.opaque_draw.clear();
            self.water_draw.clear();
            self.evict_scratch.clear();
            if let Some(ov) = self.overlay_mesh.take() {
                ov.destroy(gl);
            }
            self.pending_overlay = None;
            gl.delete_texture(self.atlas_tex);
            gl.delete_vertex_array(self.sky_vao);
            gl.delete_buffer(self.quad_ebo);
            gl.delete_program(self.sky_prog);
            gl.delete_program(self.voxel_prog);
            gl.delete_program(self.overlay_prog);
            self.loaded_chunks = 0;
            self.total_triangles = 0;
            self.clear_requested = false;
        }
    }
}

/// Build translucent 3D geometry for the World Border walls, Origin `(0,0)` beam,
/// Spawn beam, and floating structure beacons.
pub fn build_overlay_verts(
    show_border: bool,
    border_radius: i32,
    show_origin: bool,
    spawn: Option<(i32, i32, i32)>,
    structures: &[StructurePlacement],
) -> Vec<VoxelVertex> {
    let mut out = Vec::new();
    let push_quad = |dst: &mut Vec<VoxelVertex>, p: [[f32; 3]; 4], color: [u8; 4]| {
        let v = |pos: [f32; 3]| VoxelVertex {
            pos,
            color,
            meta: [0, 255, 255, 4],
        };
        dst.push(v(p[0]));
        dst.push(v(p[1]));
        dst.push(v(p[2]));
        dst.push(v(p[0]));
        dst.push(v(p[2]));
        dst.push(v(p[3]));
    };

    let push_beacon = |dst: &mut Vec<VoxelVertex>,
                       x: f32,
                       y0: f32,
                       y1: f32,
                       z: f32,
                       half_w: f32,
                       rgb: [u8; 3],
                       a: u8| {
        let col = [rgb[0], rgb[1], rgb[2], a];
        let x0 = x - half_w;
        let x1 = x + half_w;
        let z0 = z - half_w;
        let z1 = z + half_w;
        push_quad(
            dst,
            [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            col,
        );
        push_quad(
            dst,
            [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            col,
        );
        push_quad(
            dst,
            [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            col,
        );
        push_quad(
            dst,
            [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            col,
        );
    };

    // World Border walls at ±border_radius (translucent red-cyan barrier).
    if show_border && border_radius > 0 {
        let r = border_radius as f32;
        let y0 = -64.0;
        let y1 = 320.0;
        let bcol = [235, 72, 82, 62];
        push_quad(
            &mut out,
            [[-r, y0, r], [r, y0, r], [r, y1, r], [-r, y1, r]],
            bcol,
        );
        push_quad(
            &mut out,
            [[r, y0, -r], [-r, y0, -r], [-r, y1, -r], [r, y1, -r]],
            bcol,
        );
        push_quad(
            &mut out,
            [[r, y0, r], [r, y0, -r], [r, y1, -r], [r, y1, r]],
            bcol,
        );
        push_quad(
            &mut out,
            [[-r, y0, -r], [-r, y0, r], [-r, y1, r], [-r, y1, -r]],
            bcol,
        );
    }

    if show_origin {
        push_beacon(&mut out, 0.5, -64.0, 260.0, 0.5, 0.45, [255, 224, 96], 115);
    }
    if let Some((sx, sy, sz)) = spawn {
        push_beacon(
            &mut out,
            sx as f32 + 0.5,
            sy as f32,
            sy as f32 + 95.0,
            sz as f32 + 0.5,
            0.45,
            [90, 245, 130],
            120,
        );
    }

    for st in structures {
        let rgb = st.kind.color_rgb();
        let y0 = (st.y as f32).max(SEA_LEVEL as f32);
        push_beacon(
            &mut out,
            st.x as f32 + 0.5,
            y0,
            y0 + 75.0,
            st.z as f32 + 0.5,
            0.55,
            rgb,
            125,
        );
    }

    out
}

/// Build the OpenGL VP matrix from `Camera3D` and viewport aspect ratio.
pub fn build_camera_vp(cam: &Camera3D, aspect: f32, chunk_radius: i32) -> [[f32; 4]; 4] {
    let far = ((chunk_radius as f32 + 4.0) * 16.0 + cam.distance + 400.0).max(900.0);
    camera_view_proj(
        cam.eye(),
        cam.target(),
        aspect.max(0.1),
        cam.fov_deg,
        0.6,
        far,
    )
}

/// Convenience wrapper for constructing the shared GL state Mutex.
pub type SharedGl3D = Arc<Mutex<Gl3DState>>;

#[cfg(test)]
mod tests {
    use super::*;

    const EYE_Y: f32 = 70.0;

    fn frustum_looking(eye: [f32; 3], target: [f32; 3], aspect: f32) -> Frustum {
        let vp = camera_view_proj(eye, target, aspect, 58.0, 0.6, 900.0);
        Frustum::from_view_proj(&vp).expect("valid camera VP should produce frustum planes")
    }

    fn box3(min: [f32; 3], max: [f32; 3]) -> Aabb {
        Aabb { min, max }
    }

    fn vertex(x: f32, y: f32, z: f32) -> VoxelVertex {
        VoxelVertex {
            pos: [x, y, z],
            color: [255; 4],
            meta: [0; 4],
        }
    }

    #[test]
    fn frustum_culls_behind_far_and_side_boxes_but_keeps_front_and_inside() {
        let f = frustum_looking([0.0, EYE_Y, 0.0], [0.0, EYE_Y, -1.0], 1.5);

        assert!(f.intersects(&box3([-8.0, 62.0, -40.0], [8.0, 78.0, -24.0])));
        assert!(!f.intersects(&box3([-8.0, 62.0, 24.0], [8.0, 78.0, 40.0])));
        assert!(!f.intersects(&box3([-8.0, 62.0, -1200.0], [8.0, 78.0, -1184.0])));
        assert!(!f.intersects(&box3([200.0, 62.0, -40.0], [216.0, 78.0, -24.0])));
        assert!(f.intersects(&box3([-8.0, 62.0, -8.0], [8.0, 78.0, 8.0])));
    }

    #[test]
    fn near_plane_straddle_is_conservatively_kept() {
        let f = frustum_looking([0.0, 80.0, 0.0], [0.0, 80.0, -1.0], 1.2);

        // Crosses the near plane while most of the box is in front of the eye.
        assert!(f.intersects(&box3([-4.0, 76.0, -2.0], [4.0, 84.0, 4.0])));
        // Clearly behind the eye/near plane.
        assert!(!f.intersects(&box3([-4.0, 76.0, 4.0], [4.0, 84.0, 20.0])));
    }

    #[test]
    fn tall_chunk_spanning_camera_height_is_not_culled() {
        let f = frustum_looking([0.0, EYE_Y, 0.0], [0.0, EYE_Y, -1.0], 1.6);
        // Full-height terrain column (caves to build limit) ahead of the camera.
        let tall = box3([-8.0, -64.0, -40.0], [8.0, 320.0, -24.0]);
        assert!(f.intersects(&tall));
    }

    #[test]
    fn overhead_geometry_uses_actual_vertical_bounds_and_culls() {
        let f = frustum_looking([0.0, EYE_Y, 0.0], [0.0, EYE_Y, -1.0], 1.6);
        // Same X/Z footprint as the tall chunk, but the actual mesh only exists
        // high above the horizontal view frustum.
        let overhead = box3([-8.0, 220.0, -40.0], [8.0, 320.0, -24.0]);
        assert!(!f.intersects(&overhead));
    }

    #[test]
    fn sliced_low_geometry_and_buried_geometry_cull_cleanly() {
        let f = frustum_looking([0.0, 80.0, 0.0], [0.0, 80.0, -1.0], 1.6);
        // Sliced low Y-cut terrain below the view frustum.
        assert!(!f.intersects(&box3([-8.0, -64.0, -40.0], [8.0, -40.0, -24.0])));
        // Directly beneath the camera, under the near/lower plane.
        assert!(!f.intersects(&box3([-8.0, -64.0, -8.0], [8.0, -30.0, 8.0])));

        // A sliced chunk whose remaining vertical span reaches the view frustum.
        assert!(f.intersects(&box3([-8.0, 55.0, -40.0], [8.0, 64.0, -24.0])));
    }

    #[test]
    fn rotated_camera_orientation_matches_world_geometry() {
        let f = frustum_looking([0.0, EYE_Y, 0.0], [30.0, EYE_Y, -30.0], 1.5);
        // Ahead along the diagonal view direction.
        assert!(f.intersects(&box3([22.0, 62.0, -38.0], [38.0, 78.0, -22.0])));
        // Behind the rotated camera.
        assert!(!f.intersects(&box3([-38.0, 62.0, 22.0], [-22.0, 78.0, 38.0])));
    }

    #[test]
    fn degenerate_or_non_finite_view_proj_disables_culling() {
        let zero = [[0.0f32; 4]; 4];
        assert!(Frustum::from_view_proj(&zero).is_none());

        let mut nan = camera_view_proj([0.0, 70.0, 0.0], [0.0, 70.0, -1.0], 1.5, 58.0, 0.6, 900.0);
        nan[1][2] = f32::NAN;
        let frustum = Frustum::from_view_proj(&nan);
        assert!(frustum.is_none());
        // When plane extraction fails, culling must keep everything visible.
        let behind = box3([-8.0, 62.0, 24.0], [8.0, 78.0, 40.0]);
        assert!(cull_allows(frustum.as_ref(), &behind));
    }

    #[test]
    fn bounds_from_vertices_cover_actual_mesh_height_and_width() {
        let verts = [
            vertex(2.0, 64.0, -1.0),
            vertex(18.0, 72.5, 3.0),
            vertex(2.0, 190.0, -1.0),
            vertex(10.0, 72.5, 15.0),
        ];
        let bounds = Aabb::from_vertices(&verts).expect("non-empty mesh has bounds");
        assert_eq!(bounds, box3([2.0, 64.0, -1.0], [18.0, 190.0, 15.0]));
        assert!(Aabb::from_vertices(&[]).is_none());
    }

    #[test]
    fn quad_list_triangle_count_is_two_triangles_per_quad() {
        // 3 opaque quads (12 verts) + 2 water quads (8 verts) => 10 triangles.
        assert_eq!(triangles_from_vertex_counts(12, 8), 10);
        assert_eq!(triangles_from_vertex_counts(4, 0), 2);
        assert_eq!(triangles_from_vertex_counts(0, 0), 0);
        // Partial trailing vertices are not drawn as quads.
        assert_eq!(triangles_from_vertex_counts(7, 3), 2);
    }
}
