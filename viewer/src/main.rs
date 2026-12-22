//! BeichenBiomes — native Rust 2D & OpenGL 3D voxel seed viewer and
//! Cubiomes-style multi-threaded seed finder powered by exact `mc-worldgen`
//! (`Vanilla 26.4`).

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod gl3d;
mod i18n;
mod minimap;
mod stream;
mod textures;
mod theme;
mod updater;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use beichen_seedmap::bank::client::{
    BankClient, BankConfig, BankListResponse, BankQuery, BankStatsResponse, DesktopOAuthResult,
    start_desktop_oauth,
};
use beichen_seedmap::bank::{
    AncientPolicy, CenterVariant, SUPPORTED_BORDER_SIZES, SeedBankRecord,
};
use beichen_seedmap::biome::{ALL_BIOMES, BiomeCategory, BiomeId};
use beichen_seedmap::render::{MapLayer, MapRenderConfig, RenderImage, write_png};
use beichen_seedmap::search::{
    FilterCondition, FilterPreset, GpuDeviceInfo, SearchBackend, SearchProgress, SearchStats,
    SeedFilter, SeedMatch, SeedMetrics, default_step_for_radius,
};
use beichen_seedmap::structures::{
    ALL_STRUCTURES, StructureKind, StructureMask, StructurePlacement,
};
use beichen_seedmap::vanilla_engine::{
    VanillaColumnInfo, VanillaWorldHandle, default_user_vanilla_data_dir, detect_gpu_device,
    looks_like_vanilla_data, render_3d_vanilla_perspective, search_vanilla_seeds_with_options,
    set_preferred_vanilla_data_dir,
};
use beichen_seedmap::voxel3d::{Render3DConfig, SkyPreset, Voxel3DConfig, VoxelVertex};
use beichen_seedmap::{SEA_LEVEL, SaltSource, WorldgenConfig, WorldgenProfile, parse_seed};
use beichen_vanilla_extract::{ExtractOptions, extract_to_runtime_dir, has_jdk_compiler};
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense,
    Stroke, TextureHandle, TextureOptions, Vec2,
};
use gl3d::{
    Camera3D, CameraMode3D, Frame3DParams, Gl3DState, SharedGl3D, build_camera_vp,
    build_overlay_verts,
};
use i18n::Lang;
use minimap::Minimap3D;
use stream::ChunkStreamer3D;
use textures::{LoadedAtlas, find_local_minecraft_264_jar, load_official_atlas};
use theme::{
    BG_OBSIDIAN, CHROME_BG, CRIMSON, CYAN, EMERALD, GLASS_BORDER, GLASS_PANEL, GOLD, GOLD_BRIGHT,
    TEXT_DIM, TEXT_MUTED, TEXT_PRIMARY, apply_beichen_theme, chip_toggle, glass_card_frame,
    glass_pill_frame, gold_button, inner_card_frame, section_label, seg_pill,
};
use updater::{
    CURRENT_VERSION, FIRST_CHECK_DELAY, InstallProgress, RECHECK_INTERVAL, UpdateInfo,
    check_for_update, cleanup_old_update_binary, download_and_install, is_auto_check_disabled,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    World3D,
    Map2D,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawerTab {
    Search,
    Bank,
    Info,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NewCondKind {
    MaxOceanPct,
    BiomeCoverage,
    CategoryCoverage,
    CenterAllowBiome,
    CenterDenyCategory,
    RequireStructure,
    MinDiversity,
}

type StructKey = (i64, WorldgenConfig, i32, i32, i32, i32, u32);

struct Structs2DRequest {
    key: StructKey,
    handle: Arc<VanillaWorldHandle>,
    min_x: i32,
    min_z: i32,
    max_x: i32,
    max_z: i32,
    mask: StructureMask,
}

struct Structs2DResponse {
    key: StructKey,
    structs: Vec<StructurePlacement>,
}

struct RenderRequest {
    job_id: u64,
    handle: Arc<VanillaWorldHandle>,
    cfg: MapRenderConfig,
}

struct RenderResponse {
    job_id: u64,
    seed: i64,
    config: WorldgenConfig,
    center_x: f32,
    center_z: f32,
    blocks_per_pixel: f32,
    width: usize,
    height: usize,
    image: RenderImage,
    render_ms: f64,
}

type OverlayKey = (i64, WorldgenConfig, bool, i32, bool, bool, bool, u32, i32, i32, i32);

struct OverlayRequest {
    key: OverlayKey,
    handle: Arc<VanillaWorldHandle>,
    show_border: bool,
    border_radius: i32,
    show_origin: bool,
    show_spawn: Option<(i32, i32, i32)>,
    show_beacons: bool,
    structure_mask: StructureMask,
    bx: i32,
    bz: i32,
    reach: i32,
}

struct OverlayResponse {
    key: OverlayKey,
    verts: Vec<VoxelVertex>,
}

struct MetricsResponse {
    key: (i64, WorldgenConfig, i32, i32),
    metrics: SeedMetrics,
}

/// SplitMix64 finalizer for random seed / search-start generation.
fn mix_seed64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

struct BeichenBiomesApp {
    seed: i64,
    seed_input: String,
    worldgen_config: WorldgenConfig,
    salt_input: String,
    salt_source: SaltSource,
    handle: Option<Arc<VanillaWorldHandle>>,
    vanilla_error: Option<String>,
    metrics: Option<SeedMetrics>,
    metrics_dirty: bool,
    metrics_rx: Option<Receiver<MetricsResponse>>,
    cached_spawn: (i32, i32, i32),

    // View mode & UI drawers/popovers
    view_mode: ViewMode,
    finder_open: bool,
    options_open: bool,
    drawer_tab: DrawerTab,
    theme_applied: bool,

    // 2D Map viewport state
    center_x: f32,
    center_z: f32,
    blocks_per_pixel: f32,
    layer: MapLayer,
    show_grid: bool,
    show_origin: bool,
    show_spawn: bool,
    show_border: bool,
    border_radius: i32,
    show_structure_labels: bool,
    structure_mask: StructureMask,
    jump_x: String,
    jump_z: String,

    // 2D Async rendering
    render_tx: Sender<RenderRequest>,
    render_rx: Receiver<RenderResponse>,
    latest_job_id: Arc<AtomicU64>,
    map_texture: Option<TextureHandle>,
    rendered_view: Option<(i64, WorldgenConfig, f32, f32, f32, usize, usize)>,
    last_render_ms: f64,
    viewport_dirty: bool,
    needs_frame: bool,
    map_job_pending: bool,
    last_canvas_size: (usize, usize),
    structs_tx: Sender<Structs2DRequest>,
    structs_rx: Receiver<Structs2DResponse>,
    structs_job_pending: bool,
    cached_structs_key: Option<StructKey>,
    cached_structs: Vec<StructurePlacement>,

    // Native OpenGL 3D world + Minimap + Official Texture Loader
    gl3d: Option<SharedGl3D>,
    gl3d_error: Option<String>,
    streamer_3d: ChunkStreamer3D,
    cam3d: Camera3D,
    voxel_cfg: Voxel3DConfig,
    chunk_radius_3d: i32,
    sky_3d: SkyPreset,
    block_edges_3d: bool,
    show_beacons_3d: bool,
    overlay_tx: Sender<OverlayRequest>,
    overlay_rx: Receiver<OverlayResponse>,
    overlay_3d_key: Option<OverlayKey>,
    pending_overlay_verts: Option<Vec<VoxelVertex>>,
    minimap: Minimap3D,
    focus_biome: Option<([i32; 3], BiomeId)>,
    telemetry_sample: Option<(i64, WorldgenConfig, i32, i32, VanillaColumnInfo)>,
    telemetry_sampled_at: Instant,
    telemetry_stale: bool,
    start_time: Instant,
    last_frame: Instant,
    fps_since: Instant,
    frame_count: u32,
    fps: f32,
    png_result: Option<Receiver<Result<PathBuf, String>>>,

    // Async official texture streaming
    tex_rx: Option<Receiver<Result<LoadedAtlas, String>>>,
    tex_loading: bool,
    tex_official: bool,
    tex_status: String,

    // Cubiomes-style Seed Finder
    preset: FilterPreset,
    filter: SeedFilter,
    start_seed_input: String,
    target_matches: usize,
    max_candidates: u64,
    search_threads: usize,
    search_backend: SearchBackend,
    detected_gpu: Option<GpuDeviceInfo>,
    gpu_probing: bool,
    gpu_detect_rx: Option<Receiver<Option<GpuDeviceInfo>>>,
    searching: bool,
    search_progress: Option<Arc<SearchProgress>>,
    search_started: Option<Instant>,
    search_rx: Option<Receiver<(WorldgenConfig, Result<SearchStats, String>)>>,
    last_search_stats: Option<SearchStats>,
    matches: Vec<SeedMatch>,
    matches_config: Option<WorldgenConfig>,

    // Add-condition builder state
    new_cond_kind: NewCondKind,
    new_cond_biome: BiomeId,
    new_cond_category: BiomeCategory,
    new_cond_structure: StructureKind,
    new_cond_min_pct: f32,
    new_cond_max_pct: f32,
    new_cond_radius: i32,
    new_cond_count: usize,

    // Remote Seed Bank (generic HTTP/Discord OAuth client; URL configured by user at runtime)
    bank_cfg: BankConfig,
    bank_border_size: i32,
    bank_ancients: AncientPolicy,
    bank_center: CenterVariant,
    bank_unused_only: bool,
    bank_sort: String,
    bank_loading: bool,
    bank_error: Option<String>,
    bank_stats: Option<BankStatsResponse>,
    bank_results: Vec<SeedBankRecord>,
    bank_total: u64,
    bank_oauth_rx: Option<Receiver<Result<DesktopOAuthResult, String>>>,
    bank_query_rx: Option<Receiver<Result<BankListResponse, String>>>,
    bank_stats_rx: Option<Receiver<Result<BankStatsResponse, String>>>,
    bank_claim_rx: Option<Receiver<Result<(String, i32), String>>>,

    // First-run standalone setup (EULA-gated MC 26.4 extraction / folder drop)
    setup_eula_accepted: bool,
    setup_jdk_available: bool,
    setup_folder_input: String,
    setup_extracting: bool,
    setup_status: String,
    setup_error: Option<String>,
    setup_rx: Option<Receiver<Result<PathBuf, String>>>,

    // Localization & built-in auto-updater
    lang: Lang,
    update_available: Option<UpdateInfo>,
    update_checking: bool,
    update_manual_check: bool,
    update_check_rx: Option<Receiver<Result<Option<UpdateInfo>, String>>>,
    update_next_check_at: Option<Instant>,
    update_installing: bool,
    update_progress: Option<f32>,
    update_stage: String,
    update_error: Option<String>,
    update_install_rx: Option<Receiver<InstallProgress>>,
    update_popover_open: bool,

    // Toast notification
    toast_msg: String,
    toast_until: Option<Instant>,
}

/// Background worker for the 2D map's structure pins, decoupled from map
/// rasterization so panning never blocks on structure scans.
fn spawn_structs2d_worker(req_rx: Receiver<Structs2DRequest>, res_tx: Sender<Structs2DResponse>) {
    std::thread::Builder::new()
        .name("beichen-structs2d".into())
        .spawn(move || {
            while let Ok(mut req) = req_rx.recv() {
                while let Ok(newer) = req_rx.try_recv() {
                    req = newer;
                }
                let structs = if req.mask.0 != 0 {
                    req.handle
                        .structures_in_rect(req.min_x, req.min_z, req.max_x, req.max_z, req.mask)
                } else {
                    Vec::new()
                };
                if res_tx
                    .send(Structs2DResponse {
                        key: req.key,
                        structs,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn 2D structures worker");
}

/// Background worker computing 3D overlay geometry (world border, beams, beacons)
/// without doing structure queries on the render/UI thread or under the GL lock.
fn spawn_overlay_worker(req_rx: Receiver<OverlayRequest>, res_tx: Sender<OverlayResponse>) {
    std::thread::Builder::new()
        .name("beichen-overlay".into())
        .spawn(move || {
            while let Ok(mut req) = req_rx.recv() {
                while let Ok(newer) = req_rx.try_recv() {
                    req = newer;
                }
                let structs = if req.show_beacons && req.structure_mask.0 != 0 {
                    req.handle.structures_in_rect(
                        req.bx - req.reach,
                        req.bz - req.reach,
                        req.bx + req.reach,
                        req.bz + req.reach,
                        req.structure_mask,
                    )
                } else {
                    Vec::new()
                };
                let verts = build_overlay_verts(
                    req.show_border,
                    req.border_radius,
                    req.show_origin,
                    req.show_spawn,
                    &structs,
                );
                if res_tx
                    .send(OverlayResponse {
                        key: req.key,
                        verts,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn overlay worker");
}

impl BeichenBiomesApp {
    fn new(
        initial_seed: i64,
        initial_config: WorldgenConfig,
        initial_salt_text: String,
        initial_salt_source: SaltSource,
        initial_radius: i32,
        preset: FilterPreset,
        initial_mode: ViewMode,
        initial_jar: Option<PathBuf>,
        view: &Render3DConfig,
        gl: Option<&Arc<eframe::glow::Context>>,
    ) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<RenderRequest>();
        let (resp_tx, resp_rx) = mpsc::channel::<RenderResponse>();
        let latest_job_id = Arc::new(AtomicU64::new(0));
        let worker_latest = latest_job_id.clone();

        std::thread::Builder::new()
            .name("beichen-map2d".into())
            .spawn(move || {
                while let Ok(mut req) = req_rx.recv() {
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    if req.job_id < worker_latest.load(Ordering::Relaxed) {
                        continue;
                    }
                    let t0 = Instant::now();
                    let image = req.handle.render_map(&req.cfg);
                    let render_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let _ = resp_tx.send(RenderResponse {
                        job_id: req.job_id,
                        seed: req.handle.seed,
                        config: req.handle.config,
                        center_x: req.cfg.center_x,
                        center_z: req.cfg.center_z,
                        blocks_per_pixel: req.cfg.blocks_per_pixel,
                        width: req.cfg.width,
                        height: req.cfg.height,
                        image,
                        render_ms,
                    });
                }
            })
            .expect("spawn 2D render worker");

        let (handle, vanilla_error) =
            match VanillaWorldHandle::new_with_config(initial_seed, initial_config) {
                Ok(h) => (Some(h), None),
                Err(e) => (None, Some(e)),
            };

        let filter = preset.build_filter(initial_radius);
        let cached_spawn = handle.as_ref().map_or((0, 72, 0), |h| h.find_spawn_point());

        let mut already_official = false;
        let (gl3d, gl3d_error) = match gl {
            Some(ctx) => match Gl3DState::new(ctx) {
                Ok(state) => {
                    already_official = state.official_textures;
                    (Some(Arc::new(Mutex::new(state))), None)
                }
                Err(e) => (None, Some(e)),
            },
            None => (None, Some("OpenGL 3.3 context unavailable".into())),
        };

        let (structs_tx, structs_req_rx) = mpsc::channel::<Structs2DRequest>();
        let (structs_res_tx, structs_rx) = mpsc::channel::<Structs2DResponse>();
        spawn_structs2d_worker(structs_req_rx, structs_res_tx);

        let (overlay_tx, overlay_req_rx) = mpsc::channel::<OverlayRequest>();
        let (overlay_res_tx, overlay_rx) = mpsc::channel::<OverlayResponse>();
        spawn_overlay_worker(overlay_req_rx, overlay_res_tx);

        // Probe Vulkan compute GPU asynchronously so a slow/stalled Vulkan ICD never
        // blocks OpenGL window creation on startup.
        let (gpu_tx, gpu_rx) = mpsc::channel();
        let gpu_probing = std::thread::Builder::new()
            .name("beichen-gpu-probe".into())
            .spawn(move || {
                let info = std::panic::catch_unwind(detect_gpu_device).unwrap_or(None);
                let _ = gpu_tx.send(info);
            })
            .is_ok();
        let setup_jdk_available = if handle.is_none() {
            has_jdk_compiler()
        } else {
            true
        };

        let mut app = Self {
            seed: initial_seed,
            seed_input: initial_seed.to_string(),
            worldgen_config: initial_config,
            salt_input: initial_salt_text,
            salt_source: initial_salt_source,
            handle,
            vanilla_error,
            metrics: None,
            metrics_dirty: true,
            metrics_rx: None,
            cached_spawn,

            view_mode: initial_mode,
            finder_open: false,
            options_open: false,
            drawer_tab: DrawerTab::Search,
            theme_applied: false,

            center_x: view.focus_x,
            center_z: view.focus_z,
            blocks_per_pixel: ((initial_radius as f32 * 2.3) / 860.0).clamp(0.5, 32.0),
            layer: MapLayer::ShadedBiomes,
            show_grid: true,
            show_origin: true,
            show_spawn: true,
            show_border: true,
            border_radius: initial_radius,
            show_structure_labels: true,
            structure_mask: StructureMask::ALL,
            jump_x: view.focus_x.to_string(),
            jump_z: view.focus_z.to_string(),

            render_tx: req_tx,
            render_rx: resp_rx,
            latest_job_id,
            map_texture: None,
            rendered_view: None,
            last_render_ms: 0.0,
            viewport_dirty: true,
            needs_frame: false,
            map_job_pending: false,
            last_canvas_size: (960, 720),
            structs_tx,
            structs_rx,
            structs_job_pending: false,
            cached_structs_key: None,
            cached_structs: Vec::new(),

            gl3d,
            gl3d_error,
            streamer_3d: ChunkStreamer3D::new(),
            cam3d: Camera3D::default(),
            voxel_cfg: view.voxel,
            chunk_radius_3d: 9,
            sky_3d: view.sky,
            block_edges_3d: false,
            show_beacons_3d: false,
            overlay_tx,
            overlay_rx,
            overlay_3d_key: None,
            pending_overlay_verts: None,
            minimap: Minimap3D::default(),
            focus_biome: None,
            telemetry_sample: None,
            telemetry_sampled_at: Instant::now(),
            telemetry_stale: false,
            start_time: Instant::now(),
            last_frame: Instant::now(),
            fps_since: Instant::now(),
            frame_count: 0,
            fps: 0.0,
            png_result: None,

            tex_rx: None,
            tex_loading: false,
            tex_official: already_official,
            tex_status: if already_official {
                "Local atlas".into()
            } else {
                "Procedural".into()
            },

            preset,
            filter,
            start_seed_input: "1".into(),
            target_matches: 25,
            max_candidates: 500_000,
            search_threads: 0,
            search_backend: SearchBackend::Auto,
            detected_gpu: None,
            gpu_probing,
            gpu_detect_rx: gpu_probing.then_some(gpu_rx),
            searching: false,
            search_progress: None,
            search_started: None,
            search_rx: None,
            last_search_stats: None,
            matches: Vec::new(),
            matches_config: None,

            new_cond_kind: NewCondKind::BiomeCoverage,
            new_cond_biome: BiomeId::Plains,
            new_cond_category: BiomeCategory::Ocean,
            new_cond_structure: StructureKind::Village,
            new_cond_min_pct: 0.0,
            new_cond_max_pct: 15.0,
            new_cond_radius: 750,
            new_cond_count: 1,

            bank_cfg: BankConfig::load(),
            bank_border_size: 3000,
            bank_ancients: AncientPolicy::Any,
            bank_center: CenterVariant::Any,
            bank_unused_only: true,
            bank_sort: "score".to_string(),
            bank_loading: false,
            bank_error: None,
            bank_stats: None,
            bank_results: Vec::new(),
            bank_total: 0,
            bank_oauth_rx: None,
            bank_query_rx: None,
            bank_stats_rx: None,
            bank_claim_rx: None,

            setup_eula_accepted: false,
            setup_jdk_available,
            setup_folder_input: String::new(),
            setup_extracting: false,
            setup_status: String::new(),
            setup_error: None,
            setup_rx: None,

            lang: Lang::load_or_detect(),
            update_available: None,
            update_checking: false,
            update_manual_check: false,
            update_check_rx: None,
            update_next_check_at: (!is_auto_check_disabled())
                .then(|| Instant::now() + FIRST_CHECK_DELAY),
            update_installing: false,
            update_progress: None,
            update_stage: String::new(),
            update_error: None,
            update_install_rx: None,
            update_popover_open: false,

            toast_msg: String::new(),
            toast_until: None,
        };

        if initial_mode == ViewMode::World3D {
            app.jump_to_xz(view.focus_x, view.focus_z);
        }

        // Load official block textures offline: explicit --texture-jar first, else auto-detect
        // a locally installed Minecraft 26.4 client.jar when no cached official atlas exists yet.
        if let Some(jar) = initial_jar {
            app.start_texture_load(jar);
        } else if !already_official {
            if let Some(local_jar) = find_local_minecraft_264_jar() {
                app.start_texture_load(local_jar);
            }
        }
        app
    }

    #[inline]
    fn t<'a>(&self, en: &'a str, es: &'a str) -> &'a str {
        self.lang.t(en, es)
    }

    fn set_lang(&mut self, lang: Lang) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        lang.save();
        self.show_toast(self.t("Language: English", "Idioma: Español").to_string());
    }

    fn start_update_check(&mut self, manual: bool) {
        if self.update_checking || self.update_installing {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.update_check_rx = Some(rx);
        self.update_checking = true;
        self.update_manual_check = manual;
        if manual {
            self.update_error = None;
        }
        let spawned = std::thread::Builder::new()
            .name("beichen-update-check".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(check_for_update)
                    .unwrap_or_else(|_| Err("update checker panicked".to_string()));
                let _ = tx.send(res);
            });
        if spawned.is_err() {
            self.update_checking = false;
            self.update_check_rx = None;
        }
    }

    fn start_update_install(&mut self) {
        if self.update_installing {
            return;
        }
        let Some(info) = self.update_available.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.update_install_rx = Some(rx);
        self.update_installing = true;
        self.update_progress = Some(0.0);
        self.update_error = None;
        self.update_stage = self
            .t("Downloading update…", "Descargando actualización…")
            .to_string();
        let spawned = std::thread::Builder::new()
            .name("beichen-update-install".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    download_and_install(&info, &tx);
                }));
                if res.is_err() {
                    let _ = tx.send(InstallProgress::Failed(
                        "Updater thread panicked unexpectedly".to_string(),
                    ));
                }
            });
        if let Err(e) = spawned {
            self.update_installing = false;
            self.update_install_rx = None;
            self.update_error = Some(format!("Failed to start updater: {e}"));
        }
    }

    fn draw_update_popover(&mut self, ctx: &egui::Context, stage_rect: Rect) {
        if !self.update_popover_open {
            return;
        }
        let Some(info) = self.update_available.clone() else {
            self.update_popover_open = false;
            return;
        };
        let pop_w = 340.0_f32;
        let anchor_x = (stage_rect.right() - pop_w - 14.0).max(stage_rect.left() + 14.0);
        let anchor_y = stage_rect.top() + 14.0;
        let lang = self.lang;

        egui::Area::new(egui::Id::new("beichen_update_popover"))
            .fixed_pos(Pos2::new(anchor_x, anchor_y))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                glass_card_frame()
                    .stroke(Stroke::new(1.5_f32, EMERALD))
                    .show(ui, |ui| {
                        ui.set_width(pop_w);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.t("Update Available", "Actualización Disponible"))
                                    .size(13.5)
                                    .strong()
                                    .color(EMERALD),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if !self.update_installing
                                    && ui
                                        .add(
                                            egui::Button::new(RichText::new("×").color(TEXT_MUTED))
                                                .frame(false),
                                        )
                                        .clicked()
                                {
                                    self.update_popover_open = false;
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("v{CURRENT_VERSION}  →  v{}", info.version))
                                .font(FontId::monospace(12.5))
                                .strong()
                                .color(GOLD_BRIGHT),
                        );
                        if !info.notes.trim().is_empty() {
                            ui.add_space(4.0);
                            inner_card_frame().show(ui, |ui| {
                                let preview: String = info.notes.chars().take(280).collect();
                                ui.label(RichText::new(preview).size(11.0).color(TEXT_MUTED));
                            });
                        }
                        ui.add_space(8.0);
                        if self.update_installing {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(&self.update_stage)
                                        .size(11.5)
                                        .color(GOLD_BRIGHT),
                                );
                            });
                            if let Some(frac) = self.update_progress {
                                ui.add(
                                    egui::ProgressBar::new(frac.clamp(0.0, 1.0))
                                        .fill(EMERALD)
                                        .text(format!("{:.0}%", frac * 100.0)),
                                );
                            }
                        } else {
                            ui.horizontal(|ui| {
                                if gold_button(
                                    ui,
                                    lang.t("Update & Restart", "Actualizar y reiniciar"),
                                )
                                .clicked()
                                {
                                    self.start_update_install();
                                }
                                if chip_toggle(ui, false, lang.t("Release Notes ↗", "Notas ↗"))
                                    .clicked()
                                {
                                    ctx.open_url(egui::OpenUrl::new_tab(info.release_url.clone()));
                                }
                            });
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(lang.t(
                                    "Downloads & verifies SHA-256 before replacing the executable.",
                                    "Descarga y verifica SHA-256 antes de reemplazar el ejecutable.",
                                ))
                                .size(10.0)
                                .color(TEXT_DIM),
                            );
                        }
                        if let Some(err) = &self.update_error {
                            ui.add_space(4.0);
                            ui.label(RichText::new(err).size(10.5).color(CRIMSON));
                        }
                    });
            });
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = msg.into();
        self.toast_until = Some(Instant::now() + std::time::Duration::from_secs(4));
    }

    fn start_texture_load(&mut self, local_jar: PathBuf) {
        if self.tex_loading {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.tex_rx = Some(rx);
        self.tex_loading = true;
        self.tex_status = "Reading .jar…".into();
        let spawned = std::thread::Builder::new()
            .name("beichen-texload".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    load_official_atlas(Some(local_jar.as_path()))
                }))
                .unwrap_or_else(|_| Err("texture archive could not be decoded".to_string()));
                let _ = tx.send(res);
            });
        if let Err(e) = spawned {
            self.tex_loading = false;
            self.tex_rx = None;
            self.tex_status = if self.tex_official {
                "Local atlas".into()
            } else {
                "Procedural".into()
            };
            self.show_toast(format!("Texture loader failed to start: {e}"));
        }
    }

    fn start_vanilla_extract(&mut self) {
        if self.setup_extracting || !self.setup_eula_accepted {
            return;
        }
        let target_dir = default_user_vanilla_data_dir();
        let (tx, rx) = mpsc::channel();
        self.setup_rx = Some(rx);
        self.setup_extracting = true;
        self.setup_error = None;
        self.setup_status = format!(
            "Downloading & extracting Minecraft 26.4.1 data into {} (~15–30s)…",
            target_dir.display()
        );
        let spawned = std::thread::Builder::new()
            .name("beichen-vanilla-extract".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let opts = ExtractOptions {
                        out_dir: target_dir.clone(),
                        accept_eula: true,
                        ..Default::default()
                    };
                    extract_to_runtime_dir(&opts)?;
                    // Reclaim ~150 MB of temporary unbundled server JAR / library cache once
                    // the verified runtime assets + stamp are written.
                    let _ = std::fs::remove_dir_all(target_dir.join(".cache"));
                    Ok(target_dir)
                }))
                .unwrap_or_else(|_| Err("vanilla extractor panicked unexpectedly".to_string()));
                let _ = tx.send(res);
            });
        if let Err(e) = spawned {
            self.setup_extracting = false;
            self.setup_rx = None;
            self.setup_error = Some(format!("Failed to start extractor thread: {e}"));
        }
    }

    fn install_vanilla_data_folder(&mut self, raw_path: PathBuf) {
        if self.setup_extracting {
            return;
        }
        let src = if looks_like_vanilla_data(&raw_path) {
            raw_path
        } else if looks_like_vanilla_data(&raw_path.join("vanilla-data")) {
            raw_path.join("vanilla-data")
        } else {
            let msg = format!(
                "{} is not a valid vanilla-data folder (missing worldgen/ or data/blocks.json)",
                raw_path.display()
            );
            self.setup_error = Some(msg.clone());
            self.show_toast(msg);
            return;
        };

        let target = default_user_vanilla_data_dir();
        let same_dir = std::fs::canonicalize(&src)
            .ok()
            .zip(std::fs::canonicalize(&target).ok())
            .is_some_and(|(a, b)| a == b);
        if same_dir {
            set_preferred_vanilla_data_dir(src);
            self.setup_error = None;
            self.rebuild_world_handle();
            self.jump_to_xz(0.0, 0.0);
            self.show_toast("Loaded Minecraft 26.4 vanilla-data!");
            return;
        }

        let (tx, rx) = mpsc::channel();
        self.setup_rx = Some(rx);
        self.setup_extracting = true;
        self.setup_error = None;
        self.setup_status = format!(
            "Installing vanilla-data into {}…",
            target.display()
        );
        let spawned = std::thread::Builder::new()
            .name("beichen-data-install".into())
            .spawn(move || {
                let res = match copy_dir_recursive(&src, &target) {
                    Ok(()) if looks_like_vanilla_data(&target) => Ok(target),
                    // Fall back to loading directly from the source directory if copying fails.
                    _ => Ok(src),
                };
                let _ = tx.send(res);
            });
        if let Err(e) = spawned {
            self.setup_extracting = false;
            self.setup_rx = None;
            self.setup_error = Some(format!("Failed to install folder: {e}"));
        }
    }

    fn draw_vanilla_setup_card(&mut self, ctx: &egui::Context, stage_rect: Rect) {
        let card_w = 500.0_f32.min((stage_rect.width() - 32.0).max(320.0));
        // Shift right if the Seed Bank / Finder drawer is open so hosts can sign in at any time.
        let left_bound = if self.finder_open {
            stage_rect.left() + 360.0
        } else {
            stage_rect.left()
        };
        let avail_center_x = ((left_bound + stage_rect.right()) * 0.5)
            .clamp(stage_rect.left() + card_w * 0.5 + 12.0, stage_rect.right() - card_w * 0.5 - 12.0);
        let pos = Pos2::new(
            avail_center_x - card_w * 0.5,
            (stage_rect.center().y - 185.0).max(stage_rect.top() + 56.0),
        );

        let lang = self.lang;
        egui::Area::new(egui::Id::new("beichen_vanilla_setup_card"))
            .fixed_pos(pos)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                glass_card_frame().show(ui, |ui| {
                    ui.set_width(card_w);
                    ui.label(
                        RichText::new(lang.t(
                            "Minecraft 26.4 Runtime Data Setup",
                            "Configuración de Datos de Minecraft 26.4",
                        ))
                        .size(16.0)
                        .strong()
                        .color(GOLD_BRIGHT),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(lang.t(
                            "BeichenBiomes ships with zero Mojang assets to comply with the Minecraft EULA. \
                             Extract official 26.4.1 data once into your local profile — after that, the app \
                             launches from any folder.",
                            "BeichenBiomes no incluye archivos de Mojang para cumplir el EULA de Minecraft. \
                             Extrae los datos oficiales 26.4.1 una sola vez en tu perfil local; después la app \
                             se abrirá desde cualquier carpeta.",
                        ))
                        .size(11.5)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);

                    // Option 1: Automatic EULA-gated extraction
                    section_label(
                        ui,
                        lang.t(
                            "Option 1 — Extract Official MC 26.4.1 Data (Once)",
                            "Opción 1 — Extraer Datos Oficiales MC 26.4.1 (Una vez)",
                        ),
                    );
                    inner_card_frame().show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.setup_eula_accepted,
                                lang.t("I accept the Minecraft EULA", "Acepto el EULA de Minecraft"),
                            );
                            ui.hyperlink_to(
                                RichText::new("aka.ms/MinecraftEULA").size(11.0).color(CYAN),
                                "https://aka.ms/MinecraftEULA",
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.setup_jdk_available {
                                ui.label(
                                    RichText::new(lang.t(
                                        "● JDK compiler (java + javac) detected",
                                        "● Compilador JDK (java + javac) detectado",
                                    ))
                                    .size(11.0)
                                    .color(EMERALD),
                                );
                            } else {
                                ui.label(
                                    RichText::new(lang.t(
                                        "▲ JDK 25 (javac) not found — required for auto-extract.",
                                        "▲ No se encontró JDK 25 (javac) — necesario para extraer.",
                                    ))
                                    .size(11.0)
                                    .color(GOLD_BRIGHT),
                                );
                                ui.hyperlink_to(
                                    RichText::new(lang.t(
                                        "Download Temurin JDK 25",
                                        "Descargar Temurin JDK 25",
                                    ))
                                    .size(11.0)
                                    .color(CYAN),
                                    "https://adoptium.net/temurin/releases/?version=25",
                                );
                                if ui
                                    .small_button(lang.t("Recheck", "Reintentar"))
                                    .clicked()
                                {
                                    self.setup_jdk_available = has_jdk_compiler();
                                }
                            }
                        });
                        ui.add_space(6.0);
                        if self.setup_extracting {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(&self.setup_status)
                                        .size(11.5)
                                        .color(GOLD_BRIGHT),
                                );
                            });
                        } else {
                            let can_extract = self.setup_eula_accepted;
                            ui.add_enabled_ui(can_extract, |ui| {
                                if gold_button(
                                    ui,
                                    lang.t(
                                        "Download & Extract MC 26.4.1 Data",
                                        "Descargar y Extraer Datos MC 26.4.1",
                                    ),
                                )
                                .clicked()
                                {
                                    self.start_vanilla_extract();
                                }
                            });
                        }
                    });

                    ui.add_space(8.0);

                    // Option 2: Drop or paste an existing vanilla-data folder
                    section_label(
                        ui,
                        lang.t(
                            "Option 2 — Already Have a vanilla-data Folder?",
                            "Opción 2 — ¿Ya tienes una carpeta vanilla-data?",
                        ),
                    );
                    inner_card_frame().show(ui, |ui| {
                        ui.label(
                            RichText::new(lang.t(
                                "Drag & drop a vanilla-data folder directly onto this window, \
                                 place vanilla-data/ next to BeichenBiomes, or enter its path below:",
                                "Arrastra una carpeta vanilla-data directamente a esta ventana, \
                                 coloca vanilla-data/ junto a BeichenBiomes o pega su ruta abajo:",
                            ))
                            .size(11.0)
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.setup_folder_input)
                                    .hint_text(r"C:\path\to\vanilla-data")
                                    .font(FontId::monospace(11.0))
                                    .desired_width(card_w - 130.0),
                            );
                            let enter = resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if (ui
                                .small_button(lang.t("Load Folder", "Cargar carpeta"))
                                .clicked()
                                || enter)
                                && !self.setup_folder_input.trim().is_empty()
                            {
                                let cleaned = self
                                    .setup_folder_input
                                    .trim()
                                    .trim_matches('"')
                                    .to_string();
                                self.install_vanilla_data_folder(PathBuf::from(cleaned));
                            }
                        });
                    });

                    if let Some(err) = &self.setup_error {
                        ui.add_space(6.0);
                        ui.label(RichText::new(err).size(11.0).color(CRIMSON));
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            lang.t("Install location", "Ubicación"),
                            default_user_vanilla_data_dir().display()
                        ))
                        .font(FontId::monospace(10.0))
                        .color(TEXT_DIM),
                    );
                });
            });
    }

    fn invalidate_3d(&mut self) {
        self.streamer_3d.invalidate();
        if let Some(g) = &self.gl3d {
            if let Ok(mut guard) = g.lock() {
                guard.queue_clear();
            }
        }
        self.overlay_3d_key = None;
        self.pending_overlay_verts = None;
    }

    fn set_y_cut(&mut self, y: i32) {
        let y = y.clamp(-64, 320);
        if self.voxel_cfg.y_cut == y {
            return;
        }
        self.voxel_cfg.y_cut = y;
        if self.cam3d.mode == CameraMode3D::Orbit {
            self.cam3d.pos[1] = self.sample_surface_y(self.cam3d.pos[0], self.cam3d.pos[2]);
        }
        self.invalidate_3d();
    }

    fn sample_surface_y(&self, x: f32, z: f32) -> f32 {
        // Keep the focus inside the visible volume when jumping or
        // changing cuts. Below sea level we don't need a surface query.
        let cut = self.voxel_cfg.y_cut;
        let ceiling = if cut < 320 { (cut - 6).max(-60) } else { 320 };
        if ceiling <= SEA_LEVEL {
            return ceiling as f32;
        }
        self.handle
            .as_ref()
            .map_or(72, |h| {
                h.sample_column(x.floor() as i32, z.floor() as i32)
                    .surface_y
                    .max(SEA_LEVEL)
            })
            .min(ceiling) as f32
    }

    /// Cached/throttled column telemetry so hovering or flying never runs a
    /// vanilla 2D scan on every frame.
    fn sample_telemetry(
        &mut self,
        handle: &VanillaWorldHandle,
        x: i32,
        z: i32,
    ) -> VanillaColumnInfo {
        let seed = handle.seed;
        let cfg = handle.config;
        let now = Instant::now();
        if let Some((s, c, cx, cz, col)) = self.telemetry_sample {
            if s == seed && c == cfg && cx == x && cz == z {
                self.telemetry_stale = false;
                return col;
            }
            if s == seed
                && c == cfg
                && now.duration_since(self.telemetry_sampled_at)
                    < std::time::Duration::from_millis(80)
            {
                self.telemetry_stale = true;
                return col;
            }
        }
        let col = handle.sample_column(x, z);
        self.telemetry_sample = Some((seed, cfg, x, z, col));
        self.telemetry_sampled_at = now;
        self.telemetry_stale = false;
        col
    }

    fn update_structure_mask(&mut self, mask: StructureMask) {
        if self.structure_mask == mask {
            return;
        }
        self.structure_mask = mask;
        self.cached_structs.clear();
        self.cached_structs_key = None;
        self.structs_job_pending = self.view_mode == ViewMode::Map2D
            && self.handle.is_some()
            && self.structure_mask.0 != 0
            && self.blocks_per_pixel <= 24.0;
        self.needs_frame = true;
    }

    fn set_view_mode(&mut self, next: ViewMode) {
        if self.view_mode == next {
            return;
        }
        match next {
            ViewMode::World3D => {
                let sy = self.sample_surface_y(self.center_x, self.center_z);
                self.cam3d.focus_on(self.center_x, sy, self.center_z);
            }
            ViewMode::Map2D => {
                let (cx, cz) = self.cam3d.stream_center_xz();
                self.center_x = cx;
                self.center_z = cz;
                self.cached_structs.clear();
                self.cached_structs_key = None;
                self.structs_job_pending = false;
                self.viewport_dirty = true;
            }
        }
        self.view_mode = next;
    }

    fn jump_to_xz(&mut self, x: f32, z: f32) {
        self.center_x = x;
        self.center_z = z;
        self.cached_structs.clear();
        self.cached_structs_key = None;
        self.structs_job_pending = false;
        self.viewport_dirty = true;
        let sy = self.sample_surface_y(x, z);
        self.cam3d.focus_on(x, sy, z);
    }

    fn rebuild_world_handle(&mut self) {
        match VanillaWorldHandle::new_with_config(self.seed, self.worldgen_config) {
            Ok(h) => {
                self.cached_spawn = h.find_spawn_point();
                self.handle = Some(h);
                self.vanilla_error = None;
                if let Some(g) = &self.gl3d {
                    if let Ok(mut guard) = g.lock() {
                        let base = build_overlay_verts(
                            self.show_border,
                            self.border_radius,
                            self.show_beacons_3d && self.show_origin,
                            (self.show_beacons_3d && self.show_spawn).then_some(self.cached_spawn),
                            &[],
                        );
                        guard.set_overlay_verts(base);
                    }
                }
            }
            Err(e) => {
                self.handle = None;
                self.vanilla_error = Some(e);
            }
        }
        self.metrics = None;
        self.metrics_dirty = true;
        self.metrics_rx = None;
        self.viewport_dirty = true;
        self.map_job_pending = false;
        self.rendered_view = None;
        self.map_texture = None;
        self.cached_structs.clear();
        self.cached_structs_key = None;
        self.structs_job_pending = false;
        self.focus_biome = None;
        self.telemetry_sample = None;
        self.telemetry_stale = false;
        self.minimap.invalidate();
        self.invalidate_3d();
        let sy = self.sample_surface_y(self.cam3d.pos[0], self.cam3d.pos[2]);
        if self.cam3d.mode == CameraMode3D::Orbit {
            self.cam3d.pos[1] = sy;
        }
    }

    fn set_seed(&mut self, new_seed: i64) {
        self.seed = new_seed;
        self.seed_input = new_seed.to_string();
        self.rebuild_world_handle();
    }

    fn cancel_search_on_config_change(&mut self) {
        if let Some(p) = &self.search_progress {
            p.cancel.store(true, Ordering::Relaxed);
        }
        self.searching = false;
        self.search_rx = None;
        self.search_progress = None;
        self.search_started = None;
        self.last_search_stats = None;
        self.matches.clear();
        self.matches_config = None;
    }

    fn set_profile(&mut self, profile: WorldgenProfile) {
        if self.worldgen_config.profile == profile {
            return;
        }
        self.worldgen_config.profile = profile;
        self.cancel_search_on_config_change();
        self.rebuild_world_handle();
        let msg = match profile {
            WorldgenProfile::Vanilla => "Switched to Exact Vanilla 26.4 profile",
            WorldgenProfile::Turbo => "Switched to Turbo (Experimental — non-vanilla approximation)",
        };
        self.show_toast(msg);
    }

    fn apply_salt_input(&mut self) {
        // When an env salt is active and the input box is untouched/empty, require explicit
        // Clear rather than silently wiping BEICHEN_WORLDGEN_SALT on accidental Enter/Apply.
        if self.salt_source == SaltSource::Env && self.salt_input.trim().is_empty() {
            return;
        }
        let parsed = WorldgenConfig::parse_salt(&self.salt_input);
        let new_source = if parsed == 0 {
            SaltSource::None
        } else {
            SaltSource::Explicit
        };
        if self.worldgen_config.seed_salt == parsed && self.salt_source == new_source {
            return;
        }
        self.worldgen_config.seed_salt = parsed;
        self.salt_source = new_source;
        self.cancel_search_on_config_change();
        self.rebuild_world_handle();
        if parsed == 0 {
            self.show_toast("Cleared private seed salt (unsalted)");
        } else {
            self.show_toast("Applied private seed salt (seed space isolated)");
        }
    }

    fn clear_salt(&mut self) {
        self.salt_input.clear();
        if self.worldgen_config.seed_salt == 0 && self.salt_source == SaltSource::None {
            return;
        }
        self.worldgen_config.seed_salt = 0;
        self.salt_source = SaltSource::None;
        self.cancel_search_on_config_change();
        self.rebuild_world_handle();
        self.show_toast("Cleared private seed salt (unsalted)");
    }

    fn parse_seed_input(&mut self) {
        match parse_seed(&self.seed_input) {
            Ok(seed) if seed != self.seed => self.set_seed(seed),
            Ok(_) => self.seed_input = self.seed.to_string(),
            Err(message) => self.show_toast(message),
        }
    }

    fn randomize_seed(&mut self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let next = mix_seed64(now ^ (self.seed as u64).wrapping_mul(0x9e37_79b9)) as i64;
        self.set_seed(next);
    }

    fn request_render_2d(&mut self, w: usize, h: usize) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        let w = w.clamp(64, 2048);
        let h = h.clamp(64, 2048);
        let job_id = self.latest_job_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cfg = MapRenderConfig {
            width: w,
            height: h,
            center_x: self.center_x,
            center_z: self.center_z,
            blocks_per_pixel: self.blocks_per_pixel,
            layer: self.layer,
            draw_structures: StructureMask::NONE,
            border_radius: None,
            show_grid: self.show_grid,
            show_origin: false,
        };
        let sent = self
            .render_tx
            .send(RenderRequest {
                job_id,
                handle,
                cfg,
            })
            .is_ok();
        self.viewport_dirty = false;
        self.map_job_pending = sent;
        self.last_canvas_size = (w, h);
    }

    fn start_search(&mut self) {
        if self.searching {
            return;
        }
        if self.handle.is_none() {
            self.show_toast("Cannot search: vanilla-data not loaded");
            return;
        }
        let Ok(start_seed) = parse_seed(&self.start_seed_input) else {
            self.show_toast("Enter a starting seed");
            return;
        };
        let filter = self.filter.clone();
        let target = self.target_matches.max(1);
        let max_cands = self.max_candidates.max(100);
        let threads = self.search_threads;
        let backend = self.search_backend;
        let wg_config = self.worldgen_config;
        let progress = SearchProgress::new();
        let worker_progress = progress.clone();
        let (tx, rx) = mpsc::channel::<(WorldgenConfig, Result<SearchStats, String>)>();

        self.searching = true;
        self.search_progress = Some(progress);
        self.search_started = Some(Instant::now());
        self.search_rx = Some(rx);
        let backend_tag = match backend {
            SearchBackend::Auto => {
                if wg_config.profile == WorldgenProfile::Vanilla && self.detected_gpu.is_some() {
                    "GPU Vulkan"
                } else {
                    "CPU"
                }
            }
            SearchBackend::Gpu => "GPU Vulkan",
            SearchBackend::Cpu => "CPU",
        };
        let label = format!(
            "Searching {} ({})…",
            match (wg_config.profile, wg_config.is_salted()) {
                (WorldgenProfile::Vanilla, false) => "Vanilla 26.4 Exact",
                (WorldgenProfile::Vanilla, true) => "Vanilla 26.4 Exact · Salted",
                (WorldgenProfile::Turbo, false) => "Turbo Experimental",
                (WorldgenProfile::Turbo, true) => "Turbo Experimental · Salted",
            },
            backend_tag,
        );
        self.show_toast(label);

        std::thread::Builder::new()
            .name("beichen-search".into())
            .spawn(move || {
                let result = search_vanilla_seeds_with_options(
                    start_seed,
                    &filter,
                    target,
                    max_cands,
                    threads,
                    worker_progress,
                    wg_config,
                    backend,
                );
                let _ = tx.send((wg_config, result));
            })
            .expect("spawn search thread");
    }

    fn stop_search(&mut self) {
        if let Some(p) = &self.search_progress {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn export_png(&mut self) {
        if self.png_result.is_some() {
            self.show_toast("Saving PNG…");
            return;
        }
        let Some(handle) = self.handle.clone() else {
            self.show_toast("vanilla-data not loaded");
            return;
        };
        let (tx, rx) = mpsc::channel();
        let seed = self.seed;
        let worker = std::thread::Builder::new().name("biomes-png".into());
        let job = match self.view_mode {
            ViewMode::Map2D => {
                let cfg = MapRenderConfig {
                    width: 1024,
                    height: 1024,
                    center_x: self.center_x,
                    center_z: self.center_z,
                    blocks_per_pixel: self.blocks_per_pixel
                        * (self.last_canvas_size.0 as f32 / 1024.0),
                    layer: self.layer,
                    draw_structures: self.structure_mask,
                    border_radius: self.show_border.then_some(self.border_radius),
                    show_grid: self.show_grid,
                    show_origin: self.show_origin,
                };
                worker.spawn(move || {
                    let image = handle.render_map(&cfg);
                    let _ = tx.send(save_image(seed, "2d", &image));
                })
            }
            ViewMode::World3D => {
                let Some(renderer) = &self.gl3d else {
                    self.show_toast("3D renderer unavailable");
                    return;
                };
                let frame = renderer.lock().unwrap().capture_next_frame();
                worker.spawn(move || {
                    let result = frame
                        .recv()
                        .map_err(|_| "View changed before capture".to_owned())
                        .and_then(|frame| frame)
                        .and_then(|mut image| {
                            // GL rows are bottom-up. The already composited scene is
                            // opaque even where the water pass wrote fractional alpha.
                            let stride = image.width * 4;
                            let (top, bottom) =
                                image.rgba.split_at_mut((image.height / 2) * stride);
                            for (a, b) in top
                                .chunks_exact_mut(stride)
                                .zip(bottom.rchunks_exact_mut(stride))
                            {
                                a.swap_with_slice(b);
                            }
                            for px in image.rgba.chunks_exact_mut(4) {
                                px[3] = 255;
                            }
                            save_image(seed, "3d", &image)
                        });
                    let _ = tx.send(result);
                })
            }
        };
        match job {
            Ok(_) => self.png_result = Some(rx),
            Err(error) => self.show_toast(format!("PNG worker: {error}")),
        }
    }

    fn export_matches_json(&mut self) {
        let path = PathBuf::from("beichen_seed_matches.json");
        let cfg = self.matches_config.unwrap_or(self.worldgen_config);
        let gen_id = cfg.profile.generator_id();
        let payload = serde_json::json!({
            "generator": gen_id,
            "profile": cfg.profile.as_str(),
            "salted": cfg.is_salted(),
            "salt_fingerprint": cfg.salt_fingerprint(),
            "filter": self.filter,
            "matches": self.matches,
        });
        match serde_json::to_string_pretty(&payload)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
            .and_then(|s| std::fs::write(&path, s))
        {
            Ok(()) => self.show_toast(format!(
                "Exported {} seeds → {}",
                self.matches.len(),
                path.display()
            )),
            Err(e) => self.show_toast(format!("JSON export failed: {e}")),
        }
    }

    fn draw_titlebar(&mut self, ctx: &egui::Context) {
        let lang = self.lang;
        egui::TopBottomPanel::top("beichen_titlebar")
            .exact_height(48.0)
            .frame(
                egui::Frame::NONE
                    .fill(CHROME_BG)
                    .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // Brand wordmark (gold + clean silver sub)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(
                            RichText::new("BEICHEN")
                                .size(15.5)
                                .strong()
                                .color(GOLD_BRIGHT),
                        );
                        ui.label(
                            RichText::new("·BIOMES")
                                .size(14.5)
                                .strong()
                                .color(TEXT_MUTED),
                        );
                    });

                    ui.add_space(8.0);

                    // Compact Seed pill
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 10))
                        .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            ui.label(
                                RichText::new(lang.t("Seed", "Semilla"))
                                    .size(11.0)
                                    .color(TEXT_DIM),
                            );
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.seed_input)
                                    .font(FontId::monospace(12.0))
                                    .frame(false)
                                    .desired_width(110.0),
                            );
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                self.parse_seed_input();
                            }
                            if ui
                                .small_button(lang.t("Go", "Ir"))
                                .on_hover_text(lang.t("Load seed", "Cargar semilla"))
                                .clicked()
                            {
                                self.parse_seed_input();
                            }
                            if ui
                                .small_button(lang.t("Roll", "Azar"))
                                .on_hover_text(lang.t("Random 64-bit seed", "Semilla aleatoria de 64 bits"))
                                .clicked()
                            {
                                self.randomize_seed();
                            }
                            if ui
                                .small_button("−")
                                .on_hover_text(lang.t("Previous seed", "Semilla anterior"))
                                .clicked()
                            {
                                self.set_seed(self.seed.wrapping_sub(1));
                            }
                            if ui
                                .small_button("+")
                                .on_hover_text(lang.t("Next seed", "Siguiente semilla"))
                                .clicked()
                            {
                                self.set_seed(self.seed.wrapping_add(1));
                            }
                            if ui
                                .small_button(lang.t("Copy", "Copiar"))
                                .on_hover_text(lang.t("Copy seed", "Copiar semilla"))
                                .clicked()
                            {
                                ctx.copy_text(self.seed.to_string());
                                let seed = self.seed;
                                self.show_toast(format!(
                                    "{} {seed}",
                                    lang.t("Copied seed", "Semilla copiada:")
                                ));
                            }
                        });

                    ui.add_space(6.0);

                    // Visibly distinguished worldgen profile switch: Exact Vanilla 26.4 (default) vs Turbo (Experimental)
                    let is_turbo = self.worldgen_config.profile.is_turbo();
                    egui::Frame::NONE
                        .fill(if is_turbo {
                            Color32::from_rgba_unmultiplied(239, 108, 42, 26)
                        } else {
                            Color32::from_rgba_unmultiplied(217, 169, 59, 18)
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if is_turbo {
                                Color32::from_rgba_unmultiplied(239, 108, 42, 165)
                            } else {
                                Color32::from_rgba_unmultiplied(217, 169, 59, 110)
                            },
                        ))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::same(2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if seg_pill(
                                ui,
                                !is_turbo,
                                lang.t("Vanilla 26.4", "Vanilla 26.4"),
                            )
                            .on_hover_text(lang.t(
                                "Default 100% exact Vanilla 26.4 worldgen (matches server & vanilla seeds)",
                                "Generación Vanilla 26.4 100% exacta por defecto (coincide con servidor y Minecraft vanilla)",
                            ))
                            .clicked()
                            {
                                self.set_profile(WorldgenProfile::Vanilla);
                            }
                            let turbo_btn = egui::Button::new(
                                RichText::new("Turbo · Exp")
                                    .size(12.0)
                                    .strong()
                                    .color(if is_turbo { Color32::WHITE } else { TEXT_MUTED }),
                            )
                            .fill(if is_turbo {
                                Color32::from_rgb(198, 72, 36)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(if is_turbo {
                                Stroke::new(1.0_f32, Color32::from_rgb(255, 160, 96))
                            } else {
                                Stroke::NONE
                            })
                            .corner_radius(CornerRadius::same(12));
                            if ui
                                .add(turbo_btn)
                                .on_hover_text(lang.t(
                                    "Experimental fast approximation. Not vanilla-exact.",
                                    "Aproximación rápida experimental. No coincide con semillas vanilla.",
                                ))
                                .clicked()
                            {
                                self.set_profile(WorldgenProfile::Turbo);
                            }
                        });

                    if self.worldgen_config.is_salted() {
                        ui.add_space(4.0);
                        let salt_pill = egui::Button::new(
                            RichText::new(lang.t("Salted", "Con Salt"))
                                .size(11.5)
                                .strong()
                                .color(CYAN),
                        )
                        .fill(Color32::from_rgba_unmultiplied(92, 200, 220, 32))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(92, 200, 220, 140),
                        ))
                        .corner_radius(CornerRadius::same(12));
                        if ui
                            .add(salt_pill)
                            .on_hover_text(lang.t(
                                "Private seed salt active (click to configure in Options)",
                                "Salt privado activo (clic para configurar en Opciones)",
                            ))
                            .clicked()
                        {
                            self.options_open = true;
                        }
                    }

                    // Right utility pills + [ 3D World | 2D Map ] switch
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Compact EN / ES language toggle pill
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(lang.code())
                                        .size(11.5)
                                        .strong()
                                        .color(GOLD_BRIGHT),
                                )
                                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 10))
                                .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_text(lang.t(
                                "Switch language to Español (ES)",
                                "Cambiar idioma a English (EN)",
                            ))
                            .clicked()
                        {
                            self.set_lang(lang.toggled());
                        }

                        // Glowing auto-update CTA pill whenever a newer version is available
                        if let Some(info) = self.update_available.clone() {
                            let pill_text = if self.update_installing {
                                if let Some(p) = self.update_progress {
                                    format!("⬇ {:.0}%", p * 100.0)
                                } else {
                                    "⬇ …".to_string()
                                }
                            } else {
                                format!("⬆ v{}", info.version)
                            };
                            let up_btn = egui::Button::new(
                                RichText::new(pill_text)
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::from_rgb(10, 22, 16)),
                            )
                            .fill(EMERALD)
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(160, 255, 205)))
                            .corner_radius(CornerRadius::same(14));
                            if ui
                                .add(up_btn)
                                .on_hover_text(lang.t(
                                    "New BeichenBiomes update available — click to install & restart",
                                    "Nueva actualización de BeichenBiomes disponible — clic para instalar y reiniciar",
                                ))
                                .clicked()
                            {
                                self.update_popover_open = !self.update_popover_open;
                            }
                        }

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("PNG").size(12.5).color(TEXT_PRIMARY),
                                )
                                .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 10))
                                .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_text(lang.t("Export PNG screenshot", "Exportar captura PNG"))
                            .clicked()
                        {
                            self.export_png();
                        }

                        if self.view_mode == ViewMode::World3D
                            && chip_toggle(ui, self.minimap.visible, lang.t("Minimap", "Minimapa"))
                                .on_hover_text(lang.t(
                                    "Toggle 3D minimap (M)",
                                    "Mostrar/ocultar minimapa 3D (M)",
                                ))
                                .clicked()
                        {
                            self.minimap.visible = !self.minimap.visible;
                        }

                        if chip_toggle(ui, self.options_open, lang.t("⚙ Options", "⚙ Opciones"))
                            .on_hover_text(lang.t(
                                "Language, updates, 3D settings, Y-Cut, textures & pins",
                                "Idioma, actualizaciones, ajustes 3D, corte Y, texturas y pines",
                            ))
                            .clicked()
                        {
                            self.options_open = !self.options_open;
                        }

                        if chip_toggle(
                            ui,
                            self.finder_open && self.drawer_tab == DrawerTab::Bank,
                            lang.t("Seed Bank", "Banco"),
                        )
                        .on_hover_text(lang.t(
                            "Browse curated tagged seeds from a remote Seed Bank",
                            "Explorar semillas curadas de un Banco de Seeds remoto",
                        ))
                        .clicked()
                        {
                            if self.finder_open && self.drawer_tab == DrawerTab::Bank {
                                self.finder_open = false;
                            } else {
                                self.finder_open = true;
                                self.drawer_tab = DrawerTab::Bank;
                                if self.bank_cfg.is_signed_in()
                                    && self.bank_results.is_empty()
                                    && !self.bank_loading
                                {
                                    self.start_bank_refresh();
                                }
                            }
                        }

                        if chip_toggle(
                            ui,
                            self.finder_open && self.drawer_tab != DrawerTab::Bank,
                            lang.t("Seed Finder", "Buscador"),
                        )
                        .on_hover_text(lang.t(
                            "Open Cubiomes-style Seed Finder & Inspector",
                            "Abrir buscador de semillas e inspector",
                        ))
                        .clicked()
                        {
                            if self.finder_open && self.drawer_tab != DrawerTab::Bank {
                                self.finder_open = false;
                            } else {
                                self.finder_open = true;
                                self.drawer_tab = DrawerTab::Search;
                            }
                        }

                        ui.add_space(10.0);

                        // Prominent Segmented [ 3D World | 2D Map ] pill
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 12))
                            .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                            .corner_radius(CornerRadius::same(16))
                            .inner_margin(Margin::same(2))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                if seg_pill(
                                    ui,
                                    self.view_mode == ViewMode::Map2D,
                                    lang.t("2D Map", "Mapa 2D"),
                                )
                                .on_hover_text(lang.t(
                                    "Infinite 2D biome map (2 or F3)",
                                    "Mapa 2D infinito de biomas (2 o F3)",
                                ))
                                .clicked()
                                {
                                    self.set_view_mode(ViewMode::Map2D);
                                }
                                if seg_pill(
                                    ui,
                                    self.view_mode == ViewMode::World3D,
                                    lang.t("3D World", "Mundo 3D"),
                                )
                                .on_hover_text(lang.t(
                                    "Native OpenGL 3D voxel world (2 or F3)",
                                    "Mundo 3D voxel nativo OpenGL (2 o F3)",
                                ))
                                .clicked()
                                {
                                    self.set_view_mode(ViewMode::World3D);
                                }
                            });
                    });
                });
            });
    }

    fn draw_finder_drawer(&mut self, ctx: &egui::Context, stage_rect: Rect) {
        if !self.finder_open {
            return;
        }
        let drawer_w = 348.0f32;
        let drawer_h = (stage_rect.height() - 78.0).clamp(260.0, 900.0);
        let anchor = Pos2::new(stage_rect.left() + 14.0, stage_rect.top() + 58.0);

        egui::Area::new(egui::Id::new("beichen_finder_drawer"))
            .fixed_pos(anchor)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                glass_card_frame().show(ui, |ui| {
                    ui.set_width(drawer_w);
                    ui.set_max_height(drawer_h);

                    // Header + tab pill switch + close
                    let lang = self.lang;
                    ui.horizontal(|ui| {
                        if seg_pill(
                            ui,
                            self.drawer_tab == DrawerTab::Search,
                            lang.t("Finder", "Buscador"),
                        )
                        .clicked()
                        {
                            self.drawer_tab = DrawerTab::Search;
                        }
                        if seg_pill(
                            ui,
                            self.drawer_tab == DrawerTab::Bank,
                            lang.t("Seed Bank", "Banco"),
                        )
                        .clicked()
                        {
                            self.drawer_tab = DrawerTab::Bank;
                            if self.bank_cfg.is_signed_in()
                                && self.bank_results.is_empty()
                                && !self.bank_loading
                            {
                                self.start_bank_refresh();
                            }
                        }
                        if seg_pill(ui, self.drawer_tab == DrawerTab::Info, "ℹ Info").clicked() {
                            self.drawer_tab = DrawerTab::Info;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("×").color(TEXT_MUTED))
                                        .frame(false),
                                )
                                .clicked()
                            {
                                self.finder_open = false;
                            }
                        });
                    });
                    ui.add_space(6.0);

                    match self.drawer_tab {
                        DrawerTab::Search => self.draw_search_drawer_body(ui),
                        DrawerTab::Bank => self.draw_bank_drawer_body(ctx, ui),
                        DrawerTab::Info => self.draw_info_drawer_body(ui),
                    }
                });
            });
    }

    fn draw_search_drawer_body(&mut self, ui: &mut egui::Ui) {
        let lang = self.lang;
        egui::ScrollArea::vertical().show(ui, |ui| {
            section_label(ui, lang.t("Preset & Radius", "Preajuste y Radio"));
            ui.horizontal_wrapped(|ui| {
                for p in FilterPreset::ALL {
                    if chip_toggle(ui, self.preset == p, p.display_name()).clicked() {
                        self.preset = p;
                        self.filter = p.build_filter(self.border_radius);
                    }
                }
            });
            ui.add_space(4.0);

            inner_card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.t("Radius ±", "Radio ±"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    if ui
                        .add(
                            egui::DragValue::new(&mut self.filter.radius)
                                .range(128..=6000)
                                .speed(32),
                        )
                        .changed()
                    {
                        self.border_radius = self.filter.radius;
                        self.filter.sample_step = default_step_for_radius(self.filter.radius);
                        self.metrics = None;
                        self.metrics_dirty = true;
                        self.needs_frame = true;
                    }
                    ui.label(
                        RichText::new(lang.t("Start:", "Inicio:"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.start_seed_input).desired_width(72.0),
                    );
                    if ui
                        .small_button(lang.t("Roll", "Azar"))
                        .on_hover_text(lang.t(
                            "Random 64-bit search start",
                            "Inicio aleatorio de 64 bits",
                        ))
                        .clicked()
                    {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos() as u64;
                        let r = mix_seed64(now) as i64;
                        self.start_seed_input = r.to_string();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.t("Want:", "Buscar:"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.add(egui::DragValue::new(&mut self.target_matches).range(1..=5_000));
                    ui.label(
                        RichText::new(lang.t("Scan max:", "Máx:"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::DragValue::new(&mut self.max_candidates)
                            .range(1000..=100_000_000)
                            .speed(25_000),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.t("Compute:", "Motor:"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    for b in SearchBackend::ALL {
                        let enabled =
                            b != SearchBackend::Gpu || self.detected_gpu.is_some();
                        ui.add_enabled_ui(enabled, |ui| {
                            if chip_toggle(ui, self.search_backend == b, b.display_name()).clicked()
                            {
                                self.search_backend = b;
                            }
                        });
                    }
                });
                let gpu_line = if self.gpu_probing {
                    lang.t("Detecting Vulkan GPU…", "Detectando GPU Vulkan…")
                        .to_string()
                } else {
                    match &self.detected_gpu {
                        Some(g) => format!("Vulkan GPU: {} ({})", g.name, g.device_type),
                        None => lang
                            .t(
                                "No hardware Vulkan GPU detected — using CPU",
                                "Sin GPU Vulkan dedicada — usando CPU",
                            )
                            .to_string(),
                    }
                };
                let gpu_color = if self.detected_gpu.is_some()
                    && self.search_backend != SearchBackend::Cpu
                    && self.worldgen_config.profile == WorldgenProfile::Vanilla
                {
                    CYAN
                } else {
                    TEXT_MUTED
                };
                ui.label(RichText::new(gpu_line).size(10.5).color(gpu_color));
            });

            ui.add_space(6.0);
            section_label(
                ui,
                &format!("Active Conditions ({})", self.filter.conditions.len()),
            );
            let mut remove_idx: Option<usize> = None;
            for (idx, cond) in self.filter.conditions.iter().enumerate() {
                inner_card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(cond.summary()).size(11.5).color(TEXT_PRIMARY));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").clicked() {
                                remove_idx = Some(idx);
                            }
                        });
                    });
                });
            }
            if let Some(i) = remove_idx {
                self.filter.conditions.remove(i);
            }

            // Compact add-condition collapsible
            ui.collapsing(RichText::new("+ Add Filter Rule").color(CYAN), |ui| {
                egui::ComboBox::from_id_salt("drawer_cond_kind")
                    .selected_text(match self.new_cond_kind {
                        NewCondKind::MaxOceanPct => "Max Ocean %",
                        NewCondKind::BiomeCoverage => "Biome Coverage %",
                        NewCondKind::CategoryCoverage => "Category Coverage %",
                        NewCondKind::CenterAllowBiome => "Origin Must Be Biome",
                        NewCondKind::CenterDenyCategory => "Origin Forbid Category",
                        NewCondKind::RequireStructure => "Require Structure",
                        NewCondKind::MinDiversity => "Min Land Biomes",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::MaxOceanPct,
                            "Max Ocean %",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::BiomeCoverage,
                            "Biome Coverage %",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::CategoryCoverage,
                            "Category Coverage %",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::CenterAllowBiome,
                            "Origin Must Be Biome",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::CenterDenyCategory,
                            "Origin Forbid Category",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::RequireStructure,
                            "Require Structure",
                        );
                        ui.selectable_value(
                            &mut self.new_cond_kind,
                            NewCondKind::MinDiversity,
                            "Min Land Biomes",
                        );
                    });
                match self.new_cond_kind {
                    NewCondKind::MaxOceanPct => {
                        ui.add(
                            egui::Slider::new(&mut self.new_cond_max_pct, 0.0..=60.0).suffix("%"),
                        );
                    }
                    NewCondKind::BiomeCoverage | NewCondKind::CenterAllowBiome => {
                        egui::ComboBox::from_id_salt("drawer_biome")
                            .selected_text(self.new_cond_biome.display_name())
                            .show_ui(ui, |ui| {
                                for &b in &ALL_BIOMES {
                                    ui.selectable_value(
                                        &mut self.new_cond_biome,
                                        b,
                                        b.display_name(),
                                    );
                                }
                            });
                        if self.new_cond_kind == NewCondKind::BiomeCoverage {
                            ui.add(
                                egui::Slider::new(&mut self.new_cond_min_pct, 0.0..=80.0)
                                    .prefix("Min ")
                                    .suffix("%"),
                            );
                        }
                    }
                    NewCondKind::CategoryCoverage | NewCondKind::CenterDenyCategory => {
                        egui::ComboBox::from_id_salt("drawer_cat")
                            .selected_text(self.new_cond_category.name())
                            .show_ui(ui, |ui| {
                                for c in BiomeCategory::ALL {
                                    ui.selectable_value(&mut self.new_cond_category, c, c.name());
                                }
                            });
                        if self.new_cond_kind == NewCondKind::CategoryCoverage {
                            ui.add(
                                egui::Slider::new(&mut self.new_cond_min_pct, 0.0..=80.0)
                                    .prefix("Min ")
                                    .suffix("%"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.new_cond_max_pct, 0.0..=100.0)
                                    .prefix("Max ")
                                    .suffix("%"),
                            );
                        }
                    }
                    NewCondKind::RequireStructure => {
                        egui::ComboBox::from_id_salt("drawer_struct")
                            .selected_text(self.new_cond_structure.display_name())
                            .show_ui(ui, |ui| {
                                for s in ALL_STRUCTURES {
                                    ui.selectable_value(
                                        &mut self.new_cond_structure,
                                        s,
                                        s.display_name(),
                                    );
                                }
                            });
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut self.new_cond_radius)
                                    .range(100..=5000)
                                    .prefix("≤")
                                    .suffix("b"),
                            );
                            ui.add(
                                egui::DragValue::new(&mut self.new_cond_count)
                                    .range(1..=10)
                                    .prefix("×"),
                            );
                        });
                    }
                    NewCondKind::MinDiversity => {
                        ui.add(
                            egui::DragValue::new(&mut self.new_cond_count)
                                .range(2..=32)
                                .prefix("≥"),
                        );
                    }
                }
                if ui.button("Add Rule").clicked() {
                    let c = match self.new_cond_kind {
                        NewCondKind::MaxOceanPct => FilterCondition::BiomeCoverage {
                            biomes: vec![],
                            categories: vec![BiomeCategory::Ocean],
                            min_pct: None,
                            max_pct: Some(self.new_cond_max_pct),
                        },
                        NewCondKind::BiomeCoverage => FilterCondition::BiomeCoverage {
                            biomes: vec![self.new_cond_biome],
                            categories: vec![],
                            min_pct: Some(self.new_cond_min_pct.max(0.5)),
                            max_pct: None,
                        },
                        NewCondKind::CategoryCoverage => FilterCondition::BiomeCoverage {
                            biomes: vec![],
                            categories: vec![self.new_cond_category],
                            min_pct: if self.new_cond_min_pct > 0.0 {
                                Some(self.new_cond_min_pct)
                            } else {
                                None
                            },
                            max_pct: if self.new_cond_max_pct < 100.0 {
                                Some(self.new_cond_max_pct)
                            } else {
                                None
                            },
                        },
                        NewCondKind::CenterAllowBiome => FilterCondition::CenterBiomeAllow {
                            biomes: vec![self.new_cond_biome],
                            radius: 64,
                        },
                        NewCondKind::CenterDenyCategory => FilterCondition::CenterBiomeDeny {
                            biomes: vec![],
                            categories: vec![self.new_cond_category],
                            radius: 96,
                        },
                        NewCondKind::RequireStructure => FilterCondition::RequireStructure {
                            structure: self.new_cond_structure,
                            max_radius: self.new_cond_radius,
                            min_count: self.new_cond_count.max(1),
                        },
                        NewCondKind::MinDiversity => FilterCondition::MinBiomeDiversity {
                            min_distinct: self.new_cond_count.max(2),
                        },
                    };
                    self.filter.conditions.push(c);
                }
            });

            ui.add_space(6.0);

            // Search CTA + Live progress
            ui.horizontal(|ui| {
                if !self.searching {
                    if gold_button(ui, lang.t("▶ Search Seeds", "▶ Buscar Semillas")).clicked() {
                        self.start_search();
                    }
                } else if ui
                    .add(
                        egui::Button::new(
                            RichText::new(lang.t("⏹ Stop", "⏹ Detener"))
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(CRIMSON)
                        .corner_radius(CornerRadius::same(9)),
                    )
                    .clicked()
                {
                    self.stop_search();
                }
                if !self.matches.is_empty() && chip_toggle(ui, false, "JSON").clicked() {
                    self.export_matches_json();
                }
            });

            if self.searching {
                if let (Some(prog), Some(t0)) = (&self.search_progress, self.search_started) {
                    let ev = prog.evaluated.load(Ordering::Relaxed);
                    let mt = prog.matched.load(Ordering::Relaxed);
                    let sps = ev as f64 / t0.elapsed().as_secs_f64().max(0.001);
                    let frac = (ev as f32 / self.max_candidates.max(1) as f32).clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .fill(GOLD)
                            .text(format!("{ev} scanned ({sps:.0}/s) · {mt} matches")),
                    );
                }
            } else if let Some(st) = &self.last_search_stats {
                let backend_suffix = if st.backend_used.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", st.backend_used)
                };
                ui.label(
                    RichText::new(format!(
                        "{} matches from {} seeds ({:.0} seeds/s · {:.0} ms{})",
                        st.matched, st.evaluated, st.seeds_per_sec, st.elapsed_ms, backend_suffix
                    ))
                    .size(11.0)
                    .color(EMERALD),
                );
            }

            ui.add_space(6.0);
            section_label(ui, &format!("Matched Seeds ({})", self.matches.len()));
            let mut pick_seed: Option<i64> = None;
            for (rank, m) in self.matches.iter().enumerate() {
                let selected = m.seed == self.seed;
                let border = if selected { GOLD } else { GLASS_BORDER };
                egui::Frame::NONE
                    .fill(if selected {
                        Color32::from_rgba_unmultiplied(217, 169, 59, 32)
                    } else {
                        Color32::from_rgba_premultiplied(22, 26, 35, 224)
                    })
                    .stroke(Stroke::new(1.0_f32, border))
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(Margin::symmetric(9, 6))
                    .show(ui, |ui| {
                        let resp = ui
                            .horizontal(|ui| {
                                let bc = m.metrics.origin_biome.color_rgb();
                                let (dot_r, _) =
                                    ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                ui.painter().circle_filled(
                                    dot_r.center(),
                                    4.5,
                                    Color32::from_rgb(bc[0], bc[1], bc[2]),
                                );
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("#{}  {}", rank + 1, m.seed))
                                                .font(FontId::monospace(12.0))
                                                .strong()
                                                .color(if selected {
                                                    GOLD_BRIGHT
                                                } else {
                                                    TEXT_PRIMARY
                                                }),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format!("{:.0}", m.score))
                                                        .size(11.5)
                                                        .strong()
                                                        .color(EMERALD),
                                                );
                                            },
                                        );
                                    });
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · Ocean {:.0}% · Open {:.0}% · Forest {:.0}%",
                                            m.metrics.origin_biome.display_name(),
                                            m.metrics.ocean_pct,
                                            m.metrics.open_land_pct,
                                            m.metrics.forest_pct,
                                        ))
                                        .size(10.5)
                                        .color(TEXT_MUTED),
                                    );
                                });
                            })
                            .response
                            .interact(Sense::click());
                        if resp.clicked() {
                            pick_seed = Some(m.seed);
                        }
                    });
            }
            if let Some(s) = pick_seed {
                self.set_seed(s);
                self.jump_to_xz(0.0, 0.0);
            }
        });
    }

    fn start_bank_refresh(&mut self) {
        if !self.bank_cfg.is_signed_in() {
            return;
        }
        let url = self.bank_cfg.bank_url.clone();
        let tok = self.bank_cfg.token.clone();
        let query = BankQuery {
            border_size: Some(self.bank_border_size),
            ancient_policy: self.bank_ancients,
            center_variant: self.bank_center,
            min_score: None,
            min_villages: None,
            unused_only: self.bank_unused_only,
            tag: None,
            sort: self.bank_sort.clone(),
            limit: 80,
            offset: 0,
        };
        self.bank_loading = true;
        self.bank_error = None;

        let (q_tx, q_rx) = mpsc::channel();
        self.bank_query_rx = Some(q_rx);
        let url_q = url.clone();
        let tok_q = tok.clone();
        let _ = std::thread::Builder::new()
            .name("beichen-bank-query".into())
            .spawn(move || {
                let c = BankClient::new(url_q, tok_q);
                let _ = q_tx.send(c.query_seeds(&query));
            });

        let (s_tx, s_rx) = mpsc::channel();
        self.bank_stats_rx = Some(s_rx);
        let _ = std::thread::Builder::new()
            .name("beichen-bank-stats".into())
            .spawn(move || {
                let c = BankClient::new(url, tok);
                let _ = s_tx.send(c.stats());
            });
    }

    fn start_bank_claim(&mut self, seed: String, border_size: i32) {
        if !self.bank_cfg.is_signed_in() {
            return;
        }
        let url = self.bank_cfg.bank_url.clone();
        let tok = self.bank_cfg.token.clone();
        let (tx, rx) = mpsc::channel();
        self.bank_claim_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("beichen-bank-claim".into())
            .spawn(move || {
                let c = BankClient::new(url, tok);
                let res = c
                    .claim_seed(&seed, border_size, "BeichenBiomes desktop")
                    .map(|()| (seed, border_size));
                let _ = tx.send(res);
            });
    }

    fn draw_bank_drawer_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = self.lang;
        egui::ScrollArea::vertical().show(ui, |ui| {
            section_label(
                ui,
                lang.t(
                    "Remote Seed Bank (Discord OAuth)",
                    "Banco de Seeds Remoto (Discord OAuth)",
                ),
            );
            inner_card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.t("Server", "Servidor"))
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.bank_cfg.bank_url)
                            .hint_text("https://your-server/api/seedbank")
                            .font(FontId::monospace(10.5))
                            .desired_width(245.0),
                    );
                    if resp.lost_focus() {
                        let _ = self.bank_cfg.save();
                    }
                });
                ui.add_space(4.0);
                if self.bank_cfg.is_signed_in() {
                    ui.horizontal(|ui| {
                        let who = if self.bank_cfg.username.is_empty() {
                            lang.t("Authenticated", "Autenticado").to_string()
                        } else if self.bank_cfg.role_label.is_empty() {
                            self.bank_cfg.username.clone()
                        } else {
                            format!("{} ({})", self.bank_cfg.username, self.bank_cfg.role_label)
                        };
                        ui.label(RichText::new(format!("● {who}")).size(11.0).strong().color(EMERALD));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button(lang.t("Sign out", "Salir"))
                                .clicked()
                            {
                                self.bank_cfg.token.clear();
                                self.bank_cfg.username.clear();
                                self.bank_cfg.role_label.clear();
                                self.bank_results.clear();
                                self.bank_stats = None;
                                self.bank_total = 0;
                                let _ = self.bank_cfg.save();
                            }
                            if ui
                                .small_button(lang.t("Refresh", "Recargar"))
                                .clicked()
                            {
                                self.start_bank_refresh();
                            }
                        });
                    });
                    if let Some(st) = &self.bank_stats {
                        ui.label(
                            RichText::new(format!(
                                "{}: {} ({} {})",
                                lang.t("Bank total", "Total en banco"),
                                st.total_seeds,
                                st.total_unused,
                                lang.t("unused", "sin usar"),
                            ))
                            .size(10.5)
                            .color(TEXT_DIM),
                        );
                    }
                } else if self.bank_oauth_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(lang.t(
                                "Waiting for Discord login in browser…",
                                "Esperando inicio de sesión de Discord en el navegador…",
                            ))
                            .size(11.0)
                            .color(GOLD_BRIGHT),
                        );
                    });
                } else {
                    if gold_button(
                        ui,
                        lang.t("Sign in with Discord", "Iniciar sesión con Discord"),
                    )
                    .clicked()
                    {
                        let _ = self.bank_cfg.save();
                        match start_desktop_oauth(
                            &self.bank_cfg.bank_url,
                            std::time::Duration::from_secs(180),
                        ) {
                            Ok((login_url, rx)) => {
                                self.bank_oauth_rx = Some(rx);
                                self.bank_error = None;
                                ctx.open_url(egui::OpenUrl::new_tab(login_url));
                            }
                            Err(e) => self.bank_error = Some(e),
                        }
                    }
                    ui.label(
                        RichText::new(lang.t(
                            "Staff/hosts only. Opens browser Discord OAuth once.",
                            "Solo staff/hosts. Abre Discord OAuth en el navegador una vez.",
                        ))
                        .size(10.0)
                        .color(TEXT_DIM),
                    );
                }
                if let Some(err) = &self.bank_error {
                    ui.label(RichText::new(err).size(10.5).color(CRIMSON));
                }
            });

            if !self.bank_cfg.is_signed_in() {
                return;
            }

            ui.add_space(6.0);
            section_label(ui, lang.t("Worldborder Size", "Tamaño del Borde"));
            let mut needs_refresh = false;
            ui.horizontal_wrapped(|ui| {
                for &bs in &SUPPORTED_BORDER_SIZES {
                    let count_hint = self
                        .bank_stats
                        .as_ref()
                        .and_then(|s| s.buckets.iter().find(|b| b.border_size == bs))
                        .map(|b| format!("{bs} ({})", b.unused))
                        .unwrap_or_else(|| format!("{bs}"));
                    if chip_toggle(ui, self.bank_border_size == bs, &count_hint).clicked() {
                        self.bank_border_size = bs;
                        self.border_radius = bs / 2;
                        self.viewport_dirty = true;
                        self.needs_frame = true;
                        needs_refresh = true;
                    }
                }
            });

            ui.add_space(4.0);
            section_label(
                ui,
                lang.t(
                    "Ancient Cities & 0,0 Variant",
                    "Ancient Cities y Centro 0,0",
                ),
            );
            ui.horizontal_wrapped(|ui| {
                for p in AncientPolicy::ALL {
                    if chip_toggle(ui, self.bank_ancients == p, p.display_name()).clicked() {
                        self.bank_ancients = p;
                        needs_refresh = true;
                    }
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                for c in CenterVariant::ALL {
                    if chip_toggle(ui, self.bank_center == c, c.display_name()).clicked() {
                        self.bank_center = c;
                        needs_refresh = true;
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.bank_unused_only,
                        lang.t("Unused only", "Solo sin usar"),
                    )
                    .changed()
                {
                    needs_refresh = true;
                }
                egui::ComboBox::from_id_salt("bank_sort_combo")
                    .selected_text(format!("{}: {}", lang.t("Sort", "Orden"), self.bank_sort))
                    .width(105.0)
                    .show_ui(ui, |ui| {
                        for (val, label) in [
                            ("score", lang.t("Score", "Puntuación")),
                            ("villages", lang.t("Villages", "Aldeas")),
                            ("lush", lang.t("Lush Border", "Borde Verde")),
                            ("random", lang.t("Random", "Aleatorio")),
                        ] {
                            if ui
                                .selectable_value(&mut self.bank_sort, val.to_string(), label)
                                .changed()
                            {
                                needs_refresh = true;
                            }
                        }
                    });
                if ui.small_button(lang.t("Load", "Cargar")).clicked() {
                    needs_refresh = true;
                }
            });
            if needs_refresh {
                self.start_bank_refresh();
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                section_label(
                    ui,
                    &format!(
                        "{} ({} / {} total)",
                        lang.t("Matches", "Resultados"),
                        self.bank_results.len(),
                        self.bank_total
                    ),
                );
                if self.bank_loading {
                    ui.spinner();
                }
            });

            let mut pick_record: Option<(i64, i32)> = None;
            let mut claim_req: Option<(String, i32)> = None;
            let mut copy_seed: Option<String> = None;

            for rec in &self.bank_results {
                let parsed_seed = rec.seed.parse::<i64>().ok();
                let selected = parsed_seed == Some(self.seed);
                inner_card_frame()
                    .stroke(Stroke::new(
                        if selected { 1.5_f32 } else { 1.0_f32 },
                        if selected { GOLD } else { GLASS_BORDER },
                    ))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let label_resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(&rec.seed)
                                            .font(FontId::monospace(12.0))
                                            .strong()
                                            .color(if selected { GOLD_BRIGHT } else { TEXT_PRIMARY }),
                                    )
                                    .sense(Sense::click()),
                                )
                                .on_hover_text(lang.t(
                                    "Click to inspect in 2D / 3D",
                                    "Clic para inspeccionar en 2D / 3D",
                                ));
                            if label_resp.clicked() {
                                if let Some(s) = parsed_seed {
                                    pick_record = Some((s, rec.border_radius));
                                }
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{:.1}", rec.quality_score))
                                        .size(11.5)
                                        .strong()
                                        .color(EMERALD),
                                );
                                if ui.small_button(lang.t("Claim", "Reservar")).clicked() {
                                    claim_req = Some((rec.seed.clone(), rec.border_size));
                                }
                                if ui.small_button(lang.t("Copy", "Copiar")).clicked() {
                                    copy_seed = Some(rec.seed.clone());
                                }
                            });
                        });
                        ui.label(
                            RichText::new(format!(
                                "Vil {} ({}/{}/{}/{}) · Anc {} · 0,0w {:.1}% · Lush {:.0}% · N {}F/{}B",
                                rec.villages_total,
                                rec.villages_nw,
                                rec.villages_ne,
                                rec.villages_sw,
                                rec.villages_se,
                                rec.ancient_cities,
                                rec.water_00_pct,
                                rec.border_lush_pct,
                                rec.nether_fortresses,
                                rec.nether_bastions
                            ))
                            .size(10.0)
                            .color(TEXT_MUTED),
                        );
                        ui.horizontal_wrapped(|ui| {
                            if rec.used_count > 0 {
                                ui.label(
                                    RichText::new(format!("used×{}", rec.used_count))
                                        .size(9.5)
                                        .color(CRIMSON),
                                );
                            }
                            for t in rec.tags.iter().take(6) {
                                ui.label(RichText::new(format!("#{t}")).size(9.5).color(CYAN));
                            }
                        });
                    });
                ui.add_space(3.0);
            }

            if let Some((s, r)) = pick_record {
                self.border_radius = r;
                self.set_seed(s);
                self.jump_to_xz(0.0, 0.0);
            }
            if let Some(s) = copy_seed {
                ctx.copy_text(s.clone());
                self.show_toast(format!("Copied seed {s}"));
            }
            if let Some((s, bs)) = claim_req {
                self.start_bank_claim(s, bs);
            }
        });
    }

    fn draw_info_drawer_body(&mut self, ui: &mut egui::Ui) {
        if self.handle.is_none() {
            ui.label(
                RichText::new(
                    self.vanilla_error
                        .as_deref()
                        .unwrap_or("vanilla-data not loaded"),
                )
                .size(11.5)
                .color(CRIMSON),
            );
            return;
        }
        if self.metrics_dirty && self.metrics_rx.is_none() {
            if let Some(handle) = self.handle.clone() {
                let radius = self.border_radius;
                let step = default_step_for_radius(radius);
                let key = (handle.seed, handle.config, radius, step);
                let (tx, rx) = mpsc::channel::<MetricsResponse>();
                let spawned = std::thread::Builder::new()
                    .name("beichen-metrics".into())
                    .spawn(move || {
                        let metrics = handle.evaluate_metrics(radius, step);
                        let _ = tx.send(MetricsResponse { key, metrics });
                    });
                match spawned {
                    Ok(_) => self.metrics_rx = Some(rx),
                    Err(e) => self.show_toast(format!("Metrics worker failed to start: {e}")),
                }
            }
        }
        if self.metrics.is_none() {
            let text = if self.metrics_rx.is_some() {
                "Computing metrics…"
            } else {
                self.vanilla_error
                    .as_deref()
                    .unwrap_or("Computing metrics…")
            };
            ui.label(RichText::new(text).size(11.5).color(TEXT_MUTED));
            return;
        }
        if self.metrics_dirty {
            ui.label(
                RichText::new("Updating metrics…")
                    .size(10.5)
                    .color(TEXT_MUTED),
            );
        }
        let mut jump_to: Option<(f32, f32, bool)> = None;
        let Some(m) = self.metrics.as_ref() else {
            return;
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            inner_card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Seed {}", m.seed))
                            .font(FontId::monospace(13.0))
                            .strong()
                            .color(GOLD_BRIGHT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("±{}b", m.radius))
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });
                ui.add(
                    egui::ProgressBar::new(m.quality_score / 100.0)
                        .fill(EMERALD)
                        .text(format!("Quality {:.1} / 100", m.quality_score)),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Spawn ({}, {}, {})",
                            m.spawn_point.0, m.spawn_point.1, m.spawn_point.2
                        ))
                        .font(FontId::monospace(11.0))
                        .color(TEXT_MUTED),
                    );
                    if chip_toggle(ui, true, "Jump").clicked() {
                        jump_to = Some((m.spawn_point.0 as f32, m.spawn_point.2 as f32, false));
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "Origin: {} · {} land biomes · Mean Y {:.0} · Peak Y {:.0}",
                        m.origin_biome.display_name(),
                        m.distinct_land_biomes,
                        m.mean_land_y,
                        m.max_surface_y
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
            });

            ui.add_space(6.0);
            let lang = self.lang;
            section_label(ui, lang.t("Biome Distribution", "Distribución de Biomas"));
            for (label, pct, col) in [
                (lang.t("Ocean", "Océano"), m.ocean_pct, CYAN),
                (lang.t("Open Land", "Terreno Abierto"), m.open_land_pct, GOLD),
                (lang.t("Forest / Taiga", "Bosque / Taiga"), m.forest_pct, EMERALD),
                (
                    lang.t("Mountains", "Montañas"),
                    m.mountain_pct,
                    Color32::from_rgb(168, 178, 196),
                ),
                (
                    lang.t("Snowy", "Nevado"),
                    m.snowy_pct,
                    Color32::from_rgb(214, 232, 248),
                ),
            ] {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{label:<14}"))
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::ProgressBar::new((pct / 100.0).clamp(0.0, 1.0))
                            .fill(col)
                            .desired_height(8.0)
                            .text(format!("{pct:.1}%")),
                    );
                });
            }

            ui.add_space(6.0);
            section_label(
                ui,
                &format!(
                    "{} ±{}b ({})",
                    lang.t("Structures inside", "Estructuras en"),
                    m.radius,
                    m.structures.len()
                ),
            );
            for s in m.structures.iter().take(60) {
                let c = s.kind.color_rgb();
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter().circle_filled(
                        r.center(),
                        4.0,
                        Color32::from_rgb(c[0], c[1], c[2]),
                    );
                    let lbl = format!("{}  ({}, {})", s.kind.display_name(), s.x, s.z);
                    if ui
                        .add(
                            egui::Button::new(RichText::new(lbl).size(11.5).color(TEXT_PRIMARY))
                                .frame(false),
                        )
                        .clicked()
                    {
                        jump_to = Some((s.x as f32, s.z as f32, true));
                    }
                });
            }
        });
        if let Some((x, z, zoom_in)) = jump_to {
            self.jump_to_xz(x, z);
            if zoom_in {
                self.blocks_per_pixel = self.blocks_per_pixel.min(2.0);
            }
        }
    }

    fn draw_options_popover(&mut self, ctx: &egui::Context, stage_rect: Rect) {
        if !self.options_open {
            return;
        }
        let pop_w = 310.0f32;
        let top_y = stage_rect.top() + 14.0;
        // Shift left of minimap when minimap is visible in 3D so they never overlap!
        let right_x = if self.view_mode == ViewMode::World3D && self.minimap.visible {
            stage_rect.right() - 246.0 - pop_w - 12.0
        } else {
            stage_rect.right() - pop_w - 14.0
        };

        let lang = self.lang;
        egui::Area::new(egui::Id::new("beichen_options_popover"))
            .fixed_pos(Pos2::new(right_x.max(stage_rect.left() + 14.0), top_y))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                glass_card_frame().show(ui, |ui| {
                    ui.set_width(pop_w);
                    ui.set_max_height((stage_rect.height() - 40.0).clamp(240.0, 760.0));

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(lang.t("⚙ Viewer Options", "⚙ Opciones del Visor"))
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new(RichText::new("×").color(TEXT_MUTED)).frame(false))
                                .clicked()
                            {
                                self.options_open = false;
                            }
                        });
                    });
                    ui.add_space(6.0);

                    egui::ScrollArea::vertical().show(ui, |ui| {
                        // Language & Auto-Updates Section
                        section_label(ui, lang.t("Language & Updates", "Idioma y Actualizaciones"));
                        inner_card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.t("Language:", "Idioma:"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                                if chip_toggle(ui, self.lang == Lang::En, "English (EN)").clicked() {
                                    self.set_lang(Lang::En);
                                }
                                if chip_toggle(ui, self.lang == Lang::Es, "Español (ES)").clicked() {
                                    self.set_lang(Lang::Es);
                                }
                            });
                            ui.add_space(5.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("v{CURRENT_VERSION}"))
                                        .font(FontId::monospace(11.5))
                                        .strong()
                                        .color(GOLD_BRIGHT),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if self.update_checking {
                                        ui.spinner();
                                    } else if ui
                                        .small_button(lang.t("Check updates", "Buscar"))
                                        .clicked()
                                    {
                                        self.start_update_check(true);
                                    }
                                });
                            });
                            if let Some(info) = self.update_available.clone() {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} v{}",
                                            lang.t("Available:", "Disponible:"),
                                            info.version
                                        ))
                                        .size(11.0)
                                        .strong()
                                        .color(EMERALD),
                                    );
                                    if !self.update_installing
                                        && chip_toggle(
                                            ui,
                                            true,
                                            lang.t("Update & Restart", "Actualizar"),
                                        )
                                        .clicked()
                                    {
                                        self.update_popover_open = true;
                                        self.start_update_install();
                                    }
                                });
                            } else if let Some(err) = &self.update_error {
                                ui.label(RichText::new(err).size(10.0).color(CRIMSON));
                            }
                        });

                        ui.add_space(6.0);
                        // Worldgen Profile & Decoupled Seed Salt Section
                        section_label(
                            ui,
                            lang.t(
                                "Worldgen Profile & Private Salt",
                                "Perfil de Generación y Salt Privado",
                            ),
                        );
                        inner_card_frame().show(ui, |ui| {
                            let is_turbo = self.worldgen_config.profile.is_turbo();
                            ui.horizontal(|ui| {
                                if chip_toggle(
                                    ui,
                                    !is_turbo,
                                    lang.t("Vanilla 26.4 · Exact", "Vanilla 26.4 · Exacto"),
                                )
                                .clicked()
                                {
                                    self.set_profile(WorldgenProfile::Vanilla);
                                }
                                if chip_toggle(ui, is_turbo, "Turbo · Experimental").clicked() {
                                    self.set_profile(WorldgenProfile::Turbo);
                                }
                            });
                            if is_turbo {
                                ui.label(
                                    RichText::new(lang.t(
                                        "Experimental mode: faster approximation; does not match vanilla seeds.",
                                        "Modo experimental: aproximación rápida; no coincide con semillas vanilla.",
                                    ))
                                    .size(10.5)
                                    .color(Color32::from_rgb(255, 168, 96)),
                                );
                            }
                            ui.add_space(4.0);
                            let hint = if self.salt_source == SaltSource::Env {
                                lang.t(
                                    "(active from BEICHEN_WORLDGEN_SALT)",
                                    "(activo desde BEICHEN_WORLDGEN_SALT)",
                                )
                            } else {
                                lang.t("optional hex / u64 / phrase", "hex / u64 / frase opcional")
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Salt:").size(11.5).color(TEXT_MUTED));
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.salt_input)
                                        .hint_text(hint)
                                        .font(FontId::monospace(11.5))
                                        .desired_width(130.0),
                                );
                                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                    self.apply_salt_input();
                                }
                                if ui.small_button(lang.t("Apply", "Aplicar")).clicked() {
                                    self.apply_salt_input();
                                }
                                if self.worldgen_config.is_salted()
                                    && ui.small_button(lang.t("Clear", "Quitar")).clicked()
                                {
                                    self.clear_salt();
                                }
                            });
                            let pending_edit = match self.salt_source {
                                SaltSource::Env => !self.salt_input.trim().is_empty(),
                                SaltSource::Explicit | SaltSource::None => {
                                    WorldgenConfig::parse_salt(&self.salt_input)
                                        != self.worldgen_config.seed_salt
                                }
                            };
                            let (salt_status, salt_col) = if pending_edit {
                                (
                                    "Unapplied salt edit — press Enter or click Apply".to_string(),
                                    GOLD_BRIGHT,
                                )
                            } else if self.worldgen_config.is_salted() {
                                let fp = self.worldgen_config.salt_fingerprint();
                                let short_fp = &fp[..fp.len().min(8)];
                                let src = match self.salt_source {
                                    SaltSource::Env => "from BEICHEN_WORLDGEN_SALT",
                                    _ => "explicit",
                                };
                                (
                                    format!("Salted ({src}, fp:{short_fp}) — works with both profiles"),
                                    CYAN,
                                )
                            } else {
                                ("Unsalted: standard public seed mapping".to_string(), TEXT_DIM)
                            };
                            ui.label(RichText::new(salt_status).size(10.5).color(salt_col));
                        });

                        ui.add_space(6.0);
                        // Textures Section
                        section_label(
                            ui,
                            lang.t("Minecraft Block Textures", "Texturas de Bloques de Minecraft"),
                        );
                        inner_card_frame().show(ui, |ui| {
                            let badge_col = if self.tex_official { EMERALD } else { GOLD };
                            ui.label(RichText::new(&self.tex_status).size(11.5).strong().color(badge_col));
                            ui.label(
                                RichText::new(lang.t(
                                    "Drop a local Minecraft client.jar onto the window to load official block textures offline.",
                                    "Arrastra un client.jar local de Minecraft a la ventana para cargar texturas oficiales offline.",
                                ))
                                .size(10.5)
                                .color(TEXT_DIM),
                            );
                        });

                        ui.add_space(6.0);
                        section_label(ui, lang.t("3D World & Y-Cut", "Mundo 3D y Corte Y"));
                        inner_card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.t("Y-Cut:", "Corte Y:"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                                let mut yv = self.voxel_cfg.y_cut;
                                if ui.add(egui::Slider::new(&mut yv, -64..=320)).changed() {
                                    self.set_y_cut(yv);
                                }
                            });
                            ui.horizontal(|ui| {
                                for (lbl, yv) in [
                                    (lang.t("Full", "Todo"), 320),
                                    ("Y 55", 55),
                                    ("Y 10", 10),
                                    ("Y -20", -20),
                                    ("Lava -52", -52),
                                ] {
                                    if chip_toggle(ui, self.voxel_cfg.y_cut == yv, lbl).clicked() {
                                        self.set_y_cut(yv);
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            let mut vc = false;
                            ui.horizontal_wrapped(|ui| {
                                if chip_toggle(
                                    ui,
                                    self.voxel_cfg.show_water,
                                    lang.t("Water", "Agua"),
                                )
                                .clicked()
                                {
                                    self.voxel_cfg.show_water = !self.voxel_cfg.show_water; vc = true;
                                }
                                if chip_toggle(ui, self.voxel_cfg.ambient_occlusion, "Voxel AO").clicked() {
                                    self.voxel_cfg.ambient_occlusion = !self.voxel_cfg.ambient_occlusion; vc = true;
                                }
                                if chip_toggle(
                                    ui,
                                    self.block_edges_3d,
                                    lang.t("Block Grid", "Bordes Bloque"),
                                )
                                .clicked()
                                {
                                    self.block_edges_3d = !self.block_edges_3d;
                                }
                                if chip_toggle(
                                    ui,
                                    self.show_beacons_3d,
                                    lang.t("Beacons", "Balizas"),
                                )
                                .clicked()
                                {
                                    self.show_beacons_3d = !self.show_beacons_3d;
                                }
                            });
                            if vc {
                                self.invalidate_3d();
                            }
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.t("Render Dist:", "Distancia:"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                                ui.add(egui::Slider::new(&mut self.chunk_radius_3d, 4..=18).suffix(" ch"));
                            });
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("FOV:").size(11.5).color(TEXT_MUTED));
                                ui.add(egui::Slider::new(&mut self.cam3d.fov_deg, 38.0..=95.0).suffix("°"));
                            });
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.t("Fly Speed:", "Vel. Vuelo:"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                                ui.add(egui::Slider::new(&mut self.cam3d.fly_speed, 15.0..=220.0).suffix(" b/s"));
                            });
                        });

                        ui.add_space(6.0);
                        section_label(
                            ui,
                            lang.t("World Border & Teleport", "Borde y Teletransporte"),
                        );
                        inner_card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if chip_toggle(ui, self.show_border, lang.t("Border", "Borde"))
                                    .clicked()
                                {
                                    self.show_border = !self.show_border;
                                    self.needs_frame = true;
                                }
                                if ui
                                    .add(egui::DragValue::new(&mut self.border_radius).range(128..=10000).speed(32).prefix("±").suffix("b"))
                                    .changed()
                                {
                                    self.metrics = None;
                                    self.metrics_dirty = true;
                                    self.needs_frame = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                for r in [500, 1000, 1500, 2000, 2500] {
                                    if chip_toggle(ui, self.border_radius == r, &format!("{r}")).clicked() {
                                        self.border_radius = r;
                                        self.filter.radius = r;
                                        self.metrics = None;
                                        self.metrics_dirty = true;
                                        self.needs_frame = true;
                                    }
                                }
                            });
                            ui.add_space(3.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.t("Go X:", "Ir X:"))
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add(egui::TextEdit::singleline(&mut self.jump_x).desired_width(50.0));
                                ui.label(RichText::new("Z:").size(11.0).color(TEXT_MUTED));
                                ui.add(egui::TextEdit::singleline(&mut self.jump_z).desired_width(50.0));
                                if chip_toggle(ui, true, lang.t("Go", "Ir")).clicked() {
                                    if let (Ok(x), Ok(z)) = (self.jump_x.trim().parse::<f32>(), self.jump_z.trim().parse::<f32>()) {
                                        self.jump_to_xz(x, z);
                                    }
                                }
                            });
                        });

                        ui.add_space(6.0);
                        section_label(
                            ui,
                            lang.t("Structure Pins & Beacons", "Pines y Balizas de Estructuras"),
                        );
                        inner_card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if chip_toggle(
                                    ui,
                                    self.structure_mask == StructureMask::ALL,
                                    lang.t("All", "Todas"),
                                )
                                .clicked()
                                {
                                    self.update_structure_mask(StructureMask::ALL);
                                }
                                if chip_toggle(
                                    ui,
                                    self.structure_mask == StructureMask::NONE,
                                    lang.t("None", "Ninguna"),
                                )
                                .clicked()
                                {
                                    self.update_structure_mask(StructureMask::NONE);
                                }
                                if chip_toggle(ui, false, "UHC Core").clicked() {
                                    self.update_structure_mask(
                                        StructureMask::NONE
                                            .with(StructureKind::Village)
                                            .with(StructureKind::DesertPyramid)
                                            .with(StructureKind::JungleTemple)
                                            .with(StructureKind::RuinedPortal)
                                            .with(StructureKind::PillagerOutpost)
                                            .with(StructureKind::Stronghold),
                                    );
                                }
                            });
                            for kind in ALL_STRUCTURES {
                                let mut on = self.structure_mask.contains(kind);
                                let c = kind.color_rgb();
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 4.0, Color32::from_rgb(c[0], c[1], c[2]));
                                    if ui.checkbox(&mut on, kind.display_name()).changed() {
                                        let next = if on {
                                            self.structure_mask.with(kind)
                                        } else {
                                            self.structure_mask.without(kind)
                                        };
                                        self.update_structure_mask(next);
                                    }
                                });
                            }
                        });
                    });
                });
            });
    }
}

fn save_image(seed: i64, view: &str, image: &RenderImage) -> Result<PathBuf, String> {
    let path = PathBuf::from(format!("beichen_seed_{seed}_{view}.png"));
    write_png(&path, image).map_err(|e| format!("PNG export failed: {e}"))?;
    std::path::absolute(path).map_err(|e| e.to_string())
}

impl eframe::App for BeichenBiomesApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            apply_beichen_theme(ctx);
            self.theme_applied = true;
        }

        // Cap movement after a stall, not the FPS measurement itself.
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        self.frame_count += 1;
        let elapsed = (now - self.fps_since).as_secs_f32();
        if elapsed >= 0.5 {
            self.fps = self.frame_count as f32 / elapsed;
            self.frame_count = 0;
            self.fps_since = now;
        }
        if let Some(result) = self.png_result.as_ref().map(Receiver::try_recv) {
            match result {
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50))
                }
                result => {
                    self.png_result = None;
                    self.show_toast(match result {
                        Ok(Ok(path)) => format!("Saved {}", path.display()),
                        Ok(Err(message)) => message,
                        Err(_) => "PNG worker stopped".to_owned(),
                    });
                }
            }
        }

        // Poll async official texture load completion
        let tex_poll = self.tex_rx.as_ref().map(|rx| rx.try_recv());
        if let Some(poll) = tex_poll {
            match poll {
                Ok(res) => {
                    self.tex_loading = false;
                    self.tex_rx = None;
                    match res {
                        Ok(loaded) => {
                            self.tex_official = loaded.official;
                            self.tex_status = "Local atlas".into();
                            if let Some(g) = &self.gl3d {
                                if let Ok(mut guard) = g.lock() {
                                    guard.queue_atlas_rgba(loaded.rgba, loaded.official);
                                }
                            }
                            self.show_toast(loaded.label);
                        }
                        Err(e) => {
                            self.tex_status = if self.tex_official {
                                "Local atlas".into()
                            } else {
                                "Procedural".into()
                            };
                            self.show_toast(format!("Texture load failed: {e}"));
                        }
                    }
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(60));
                }
                Err(TryRecvError::Disconnected) => {
                    self.tex_loading = false;
                    self.tex_rx = None;
                    self.tex_status = if self.tex_official {
                        "Local atlas".into()
                    } else {
                        "Procedural".into()
                    };
                    self.show_toast("Texture loader stopped unexpectedly");
                }
            }
        }

        // Scheduled background update check (2s after start, then every 30 min)
        if let Some(next_at) = self.update_next_check_at
            && !self.update_checking
            && !self.update_installing
            && Instant::now() >= next_at
        {
            self.update_next_check_at = Some(Instant::now() + RECHECK_INTERVAL);
            self.start_update_check(false);
        }

        // Poll async update check result
        if let Some(poll) = self.update_check_rx.as_ref().map(Receiver::try_recv) {
            match poll {
                Ok(Ok(Some(info))) => {
                    let is_new = self
                        .update_available
                        .as_ref()
                        .is_none_or(|prev| prev.version != info.version);
                    let ver = info.version.clone();
                    let manual = self.update_manual_check;
                    self.update_checking = false;
                    self.update_manual_check = false;
                    self.update_check_rx = None;
                    self.update_error = None;
                    self.update_available = Some(info);
                    if is_new || manual {
                        self.show_toast(format!(
                            "{} v{ver}",
                            self.t("Update available:", "Actualización disponible:")
                        ));
                    }
                }
                Ok(Ok(None)) => {
                    let manual = self.update_manual_check;
                    self.update_checking = false;
                    self.update_manual_check = false;
                    self.update_check_rx = None;
                    self.update_error = None;
                    if manual {
                        self.show_toast(format!(
                            "{} (v{CURRENT_VERSION})",
                            self.t("BeichenBiomes is up to date", "BeichenBiomes está actualizado")
                        ));
                    }
                }
                Ok(Err(err)) => {
                    let manual = self.update_manual_check;
                    self.update_checking = false;
                    self.update_manual_check = false;
                    self.update_check_rx = None;
                    if manual {
                        self.update_error = Some(err.clone());
                        self.show_toast(format!(
                            "{}: {err}",
                            self.t("Update check failed", "Error al buscar actualizaciones")
                        ));
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.update_checking = false;
                    self.update_manual_check = false;
                    self.update_check_rx = None;
                }
            }
        }

        // Poll async update download / verify / install progress
        if let Some(rx) = &self.update_install_rx {
            let mut finished = false;
            let mut relaunched = false;
            loop {
                match rx.try_recv() {
                    Ok(InstallProgress::Downloading { received, total }) => {
                        let mb = received as f64 / (1024.0 * 1024.0);
                        if let Some(tot) = total {
                            let tot_mb = tot as f64 / (1024.0 * 1024.0);
                            self.update_progress = Some((received as f32 / tot as f32).clamp(0.0, 1.0));
                            self.update_stage = format!(
                                "{} {:.1} / {:.1} MB",
                                self.t("Downloading", "Descargando"),
                                mb,
                                tot_mb
                            );
                        } else {
                            self.update_progress = None;
                            self.update_stage = format!(
                                "{} {:.1} MB…",
                                self.t("Downloading", "Descargando"),
                                mb
                            );
                        }
                    }
                    Ok(InstallProgress::Verifying) => {
                        self.update_progress = Some(1.0);
                        self.update_stage = self
                            .t("Verifying SHA-256…", "Verificando SHA-256…")
                            .to_string();
                    }
                    Ok(InstallProgress::Installing) => {
                        self.update_progress = Some(1.0);
                        self.update_stage = self
                            .t("Installing & restarting…", "Instalando y reiniciando…")
                            .to_string();
                    }
                    Ok(InstallProgress::DoneRelaunched) => {
                        finished = true;
                        relaunched = true;
                        break;
                    }
                    Ok(InstallProgress::Failed(err)) => {
                        finished = true;
                        self.update_error = Some(err.clone());
                        self.show_toast(format!(
                            "{}: {err}",
                            self.t("Update failed", "Error al actualizar")
                        ));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
            if finished {
                self.update_installing = false;
                self.update_install_rx = None;
            }
            if relaunched {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        // Poll background Vulkan GPU probe
        if let Some(poll) = self.gpu_detect_rx.as_ref().map(Receiver::try_recv) {
            match poll {
                Ok(info) => {
                    self.detected_gpu = info;
                    self.gpu_probing = false;
                    self.gpu_detect_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.gpu_probing = false;
                    self.gpu_detect_rx = None;
                }
            }
        }

        // Poll first-run vanilla-data extraction / folder install
        if let Some(poll) = self.setup_rx.as_ref().map(Receiver::try_recv) {
            match poll {
                Ok(Ok(dir)) => {
                    self.setup_extracting = false;
                    self.setup_rx = None;
                    self.setup_error = None;
                    set_preferred_vanilla_data_dir(dir);
                    self.rebuild_world_handle();
                    self.jump_to_xz(0.0, 0.0);
                    self.show_toast("Minecraft 26.4 data ready!");
                }
                Ok(Err(err)) => {
                    self.setup_extracting = false;
                    self.setup_rx = None;
                    self.setup_error = Some(err);
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                Err(TryRecvError::Disconnected) => {
                    self.setup_extracting = false;
                    self.setup_rx = None;
                    self.setup_error = Some("Extractor worker stopped unexpectedly".to_string());
                }
            }
        }

        // Handle drag-and-drop of a Minecraft `client.jar` (block textures) OR a `vanilla-data` folder!
        let mut dropped_jar: Option<PathBuf> = None;
        let mut dropped_dir: Option<PathBuf> = None;
        ctx.input(|i| {
            for f in &i.raw.dropped_files {
                let Some(p) = f.path.as_ref() else {
                    continue;
                };
                if p.is_dir() && dropped_dir.is_none() {
                    dropped_dir = Some(p.clone());
                } else {
                    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if (ext.eq_ignore_ascii_case("jar") || ext.eq_ignore_ascii_case("zip"))
                        && dropped_jar.is_none()
                    {
                        dropped_jar = Some(p.clone());
                    }
                }
            }
        });
        if let Some(dir_path) = dropped_dir {
            self.install_vanilla_data_folder(dir_path);
        }
        if let Some(jar_path) = dropped_jar {
            self.start_texture_load(jar_path);
        }

        // Poll async 2D map render responses
        loop {
            match self.render_rx.try_recv() {
                Ok(resp) => {
                    let latest = self.latest_job_id.load(Ordering::Relaxed);
                    let current_world =
                        resp.seed == self.seed && resp.config == self.worldgen_config;
                    if current_world && (resp.job_id >= latest || self.map_texture.is_none()) {
                        let color_img = ColorImage::from_rgba_unmultiplied(
                            [resp.width, resp.height],
                            &resp.image.rgba,
                        );
                        match &mut self.map_texture {
                            Some(tex) => tex.set(color_img, TextureOptions::NEAREST),
                            None => {
                                self.map_texture = Some(ctx.load_texture(
                                    "beichen_map2d_canvas",
                                    color_img,
                                    TextureOptions::NEAREST,
                                ));
                            }
                        }
                        self.rendered_view = Some((
                            resp.seed,
                            resp.config,
                            resp.center_x,
                            resp.center_z,
                            resp.blocks_per_pixel,
                            resp.width,
                            resp.height,
                        ));
                        self.last_render_ms = resp.render_ms;
                    }
                    if resp.job_id >= latest {
                        self.map_job_pending = false;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.map_job_pending = false;
                    break;
                }
            }
        }

        // Poll background 2D structure pins (only accept the active quantized region)
        loop {
            match self.structs_rx.try_recv() {
                Ok(resp) => {
                    if self.cached_structs_key == Some(resp.key)
                        && resp.key.0 == self.seed
                        && resp.key.1 == self.worldgen_config
                    {
                        self.cached_structs = resp.structs;
                        self.structs_job_pending = false;
                    } else if self.cached_structs_key.is_none() {
                        self.structs_job_pending = false;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.cached_structs_key = None;
                    self.structs_job_pending = false;
                    break;
                }
            }
        }

        // Poll background 3D overlay vertices
        loop {
            match self.overlay_rx.try_recv() {
                Ok(resp) => {
                    if self.overlay_3d_key == Some(resp.key) {
                        self.pending_overlay_verts = Some(resp.verts);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }

        // Poll async metrics computation
        let metrics_poll = self.metrics_rx.as_ref().map(|rx| rx.try_recv());
        if let Some(poll) = metrics_poll {
            match poll {
                Ok(resp) => {
                    self.metrics_rx = None;
                    let current_key = self.handle.as_ref().map(|h| {
                        (
                            h.seed,
                            h.config,
                            self.border_radius,
                            default_step_for_radius(self.border_radius),
                        )
                    });
                    if Some(resp.key) == current_key {
                        self.cached_spawn = resp.metrics.spawn_point;
                        self.metrics = Some(resp.metrics);
                        self.metrics_dirty = false;
                    }
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(60));
                }
                Err(TryRecvError::Disconnected) => {
                    self.metrics_rx = None;
                }
            }
        }

        if let Some(err) = self.streamer_3d.take_error() {
            self.show_toast(format!("3D meshing error: {err}"));
        }

        // Poll Seed Bank OAuth callback, queries, stats, and claim mutations
        if let Some(poll) = self.bank_oauth_rx.as_ref().map(|rx| rx.try_recv()) {
            match poll {
                Ok(Ok(res)) => {
                    self.bank_oauth_rx = None;
                    self.bank_cfg.token = res.token;
                    self.bank_cfg.username = res.username.clone();
                    self.bank_cfg.role_label = res.role_label.clone();
                    let _ = self.bank_cfg.save();
                    self.show_toast(format!("Signed in as {} ({})", res.username, res.role_label));
                    self.start_bank_refresh();
                }
                Ok(Err(e)) => {
                    self.bank_oauth_rx = None;
                    self.bank_error = Some(e);
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
                Err(TryRecvError::Disconnected) => {
                    self.bank_oauth_rx = None;
                }
            }
        }
        if let Some(poll) = self.bank_query_rx.as_ref().map(|rx| rx.try_recv()) {
            match poll {
                Ok(Ok(resp)) => {
                    self.bank_query_rx = None;
                    self.bank_loading = false;
                    self.bank_total = resp.total;
                    self.bank_results = resp.seeds;
                }
                Ok(Err(e)) => {
                    self.bank_query_rx = None;
                    self.bank_loading = false;
                    self.bank_error = Some(e);
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                Err(TryRecvError::Disconnected) => {
                    self.bank_query_rx = None;
                    self.bank_loading = false;
                }
            }
        }
        if let Some(poll) = self.bank_stats_rx.as_ref().map(|rx| rx.try_recv()) {
            match poll {
                Ok(Ok(st)) => {
                    self.bank_stats_rx = None;
                    self.bank_stats = Some(st);
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                    self.bank_stats_rx = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(poll) = self.bank_claim_rx.as_ref().map(|rx| rx.try_recv()) {
            match poll {
                Ok(Ok((s, bs))) => {
                    self.bank_claim_rx = None;
                    self.show_toast(format!("Claimed seed {s} ({bs}x{bs})"));
                    self.start_bank_refresh();
                }
                Ok(Err(e)) => {
                    self.bank_claim_rx = None;
                    self.bank_error = Some(e);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.bank_claim_rx = None;
                }
            }
        }

        // Poll async seed search completion
        if self.search_rx.is_some() {
            let polled = self.search_rx.as_ref().map(|rx| rx.try_recv());
            match polled {
                Some(Ok((resp_config, result))) => {
                    self.searching = false;
                    self.search_rx = None;
                    self.search_progress = None;
                    if resp_config != self.worldgen_config {
                        // Ignore stale search completed after profile or salt changed.
                    } else {
                        match result {
                            Ok(stats) => {
                                self.matches = stats.matches.clone();
                                self.matches_config = Some(resp_config);
                                let best_seed = self.matches.first().map(|m| m.seed);
                                if let Some(best_seed) = best_seed {
                                    self.set_seed(best_seed);
                                    self.jump_to_xz(0.0, 0.0);
                                }
                                self.show_toast(format!(
                                    "Found {} seeds ({:.0} seeds/s)",
                                    stats.matched, stats.seeds_per_sec
                                ));
                                self.last_search_stats = Some(stats);
                            }
                            Err(e) => {
                                self.show_toast(format!("Search failed: {e}"));
                            }
                        }
                    }
                }
                Some(Err(TryRecvError::Empty)) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                Some(Err(TryRecvError::Disconnected)) => {
                    self.searching = false;
                    self.search_rx = None;
                    self.search_progress = None;
                    self.show_toast("Search worker stopped unexpectedly");
                }
                None => {}
            }
        }

        // Global hotkeys (when not typing in a text input)
        if !ctx.wants_keyboard_input() {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::F3) || i.key_pressed(egui::Key::Num2) {
                    let next = match self.view_mode {
                        ViewMode::World3D => ViewMode::Map2D,
                        ViewMode::Map2D => ViewMode::World3D,
                    };
                    self.set_view_mode(next);
                }
                if i.key_pressed(egui::Key::M) && self.view_mode == ViewMode::World3D {
                    self.minimap.visible = !self.minimap.visible;
                }
                if i.key_pressed(egui::Key::F) && self.view_mode == ViewMode::World3D {
                    let next = match self.cam3d.mode {
                        CameraMode3D::Orbit => CameraMode3D::FreeFly,
                        CameraMode3D::FreeFly => CameraMode3D::Orbit,
                    };
                    self.cam3d.set_mode(next);
                }
            });
        }

        // 1. Calm Slim Titlebar
        self.draw_titlebar(ctx);

        // 2. Full-Bleed Unobstructed Central Stage
        let mut stage_rect = Rect::NOTHING;
        let mut telemetry_left = String::new();
        let mut telemetry_right = String::new();
        let mut telemetry_biome_rgb = [130u8, 180, 90];

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_OBSIDIAN))
            .show(ctx, |ui| {
                let avail = ui.available_size();
                let (rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
                stage_rect = rect;

                if self.view_mode == ViewMode::World3D {
                    // --- 3D OpenGL Interactive Controls ---
                    if response.dragged_by(egui::PointerButton::Primary) {
                        let d = response.drag_delta();
                        match self.cam3d.mode {
                            CameraMode3D::Orbit => {
                                self.cam3d.yaw_deg =
                                    (self.cam3d.yaw_deg + d.x * 0.35).rem_euclid(360.0);
                                self.cam3d.pitch_deg =
                                    (self.cam3d.pitch_deg - d.y * 0.30).clamp(-85.0, 82.0);
                            }
                            CameraMode3D::FreeFly => {
                                self.cam3d.yaw_deg =
                                    (self.cam3d.yaw_deg + d.x * 0.25).rem_euclid(360.0);
                                self.cam3d.pitch_deg =
                                    (self.cam3d.pitch_deg - d.y * 0.25).clamp(-86.0, 86.0);
                            }
                        }
                    }
                    if response.dragged_by(egui::PointerButton::Secondary)
                        || response.dragged_by(egui::PointerButton::Middle)
                    {
                        let d = response.drag_delta();
                        let scale = (self.cam3d.distance * 0.0022).max(0.08);
                        let fwd = self.cam3d.forward_xz();
                        let right = self.cam3d.right_xz();
                        self.cam3d.pos[0] += (-d.x * right[0] + d.y * fwd[0]) * scale;
                        self.cam3d.pos[2] += (-d.x * right[1] + d.y * fwd[1]) * scale;
                    }
                    if response.hovered() {
                        let scroll = ui.input(|i| i.raw_scroll_delta.y);
                        if scroll.abs() > 0.1 {
                            match self.cam3d.mode {
                                CameraMode3D::Orbit => {
                                    let f = if scroll > 0.0 { 0.87 } else { 1.15 };
                                    self.cam3d.distance =
                                        (self.cam3d.distance * f).clamp(14.0, 520.0);
                                }
                                CameraMode3D::FreeFly => {
                                    let f = if scroll > 0.0 { 1.15 } else { 0.87 };
                                    self.cam3d.fly_speed =
                                        (self.cam3d.fly_speed * f).clamp(12.0, 260.0);
                                }
                            }
                        }
                    }

                    if !ctx.wants_keyboard_input() {
                        ui.input(|inp| {
                            let boost = if inp.modifiers.ctrl { 3.0 } else { 1.0 };
                            let speed = self.cam3d.fly_speed * boost * dt;
                            let fwd = self.cam3d.forward();
                            let fwd_xz = self.cam3d.forward_xz();
                            let right = self.cam3d.right_xz();
                            let mut mv = [0.0f32; 3];
                            let use_3d = self.cam3d.mode == CameraMode3D::FreeFly;
                            if inp.key_down(egui::Key::W) || inp.key_down(egui::Key::ArrowUp) {
                                if use_3d {
                                    mv[0] += fwd[0];
                                    mv[1] += fwd[1];
                                    mv[2] += fwd[2];
                                } else {
                                    mv[0] += fwd_xz[0];
                                    mv[2] += fwd_xz[1];
                                }
                            }
                            if inp.key_down(egui::Key::S) || inp.key_down(egui::Key::ArrowDown) {
                                if use_3d {
                                    mv[0] -= fwd[0];
                                    mv[1] -= fwd[1];
                                    mv[2] -= fwd[2];
                                } else {
                                    mv[0] -= fwd_xz[0];
                                    mv[2] -= fwd_xz[1];
                                }
                            }
                            if inp.key_down(egui::Key::D) || inp.key_down(egui::Key::ArrowRight) {
                                mv[0] += right[0];
                                mv[2] += right[1];
                            }
                            if inp.key_down(egui::Key::A) || inp.key_down(egui::Key::ArrowLeft) {
                                mv[0] -= right[0];
                                mv[2] -= right[1];
                            }
                            if inp.key_down(egui::Key::Space) || inp.key_down(egui::Key::E) {
                                mv[1] += 1.0;
                            }
                            if inp.modifiers.shift || inp.key_down(egui::Key::Q) {
                                mv[1] -= 1.0;
                            }
                            let mlen = (mv[0] * mv[0] + mv[1] * mv[1] + mv[2] * mv[2]).sqrt();
                            if mlen > 0.001 {
                                let k = speed / mlen;
                                self.cam3d.pos[0] += mv[0] * k;
                                self.cam3d.pos[1] =
                                    (self.cam3d.pos[1] + mv[1] * k).clamp(-64.0, 320.0);
                                self.cam3d.pos[2] += mv[2] * k;
                            }
                        });
                    }

                    // Stream chunks & draw OpenGL 3D world
                    let (fx, fz) = self.cam3d.stream_center_xz();
                    let ccx = (fx.floor() as i32) >> 4;
                    let ccz = (fz.floor() as i32) >> 4;
                    let mut loaded_chunks = 0usize;
                    let mut total_tris = 0usize;

                    let gl3d_handle = self.gl3d.clone();
                    let world_handle = self.handle.clone();
                    if let (Some(gl3d), Some(handle)) = (gl3d_handle, world_handle) {
                        let ov_key: OverlayKey = (
                            self.seed,
                            self.worldgen_config,
                            self.show_border,
                            self.border_radius,
                            self.show_origin,
                            self.show_spawn,
                            self.show_beacons_3d,
                            self.structure_mask.0,
                            ccx >> 2,
                            ccz >> 2,
                            self.chunk_radius_3d,
                        );
                        if self.overlay_3d_key != Some(ov_key) {
                            self.overlay_3d_key = Some(ov_key);
                            self.pending_overlay_verts = None;
                            let reach = (self.chunk_radius_3d + 2) * 16;
                            let _ = self.overlay_tx.send(OverlayRequest {
                                key: ov_key,
                                handle: handle.clone(),
                                show_border: self.show_border,
                                border_radius: self.border_radius,
                                show_origin: self.show_beacons_3d && self.show_origin,
                                show_spawn: (self.show_beacons_3d && self.show_spawn)
                                    .then_some(self.cached_spawn),
                                show_beacons: self.show_beacons_3d,
                                structure_mask: self.structure_mask,
                                bx: ccx << 4,
                                bz: ccz << 4,
                                reach,
                            });
                        }

                        {
                            let mut guard = gl3d.lock().unwrap();
                            guard.set_evict_window(ccx, ccz, self.chunk_radius_3d);
                            let drain_budget = 32usize.saturating_sub(guard.pending_len());
                            let ready = if drain_budget > 0 {
                                self.streamer_3d.drain_ready(drain_budget)
                            } else {
                                Vec::new()
                            };
                            if !ready.is_empty() {
                                guard.queue_uploads(ready);
                            }
                            if let Some(verts) = self.pending_overlay_verts.take() {
                                guard.set_overlay_verts(verts);
                            }
                            self.streamer_3d.request_around(
                                &handle,
                                ccx,
                                ccz,
                                self.chunk_radius_3d,
                                self.voxel_cfg,
                                &mut guard,
                            );
                            loaded_chunks = guard.loaded_chunks;
                            total_tris = guard.total_triangles;
                        }

                        let aspect = rect.width() / rect.height().max(1.0);
                        let vp = build_camera_vp(&self.cam3d, aspect, self.chunk_radius_3d);
                        let r_blocks = self.chunk_radius_3d as f32 * 16.0;
                        let params = Frame3DParams {
                            vp,
                            eye: self.cam3d.eye(),
                            forward: self.cam3d.forward(),
                            sky: self.sky_3d,
                            fog_start: r_blocks * 0.62 + self.cam3d.distance * 0.35,
                            fog_end: r_blocks * 1.06 + self.cam3d.distance * 0.45,
                            time_sec: self.start_time.elapsed().as_secs_f32(),
                            block_edges: self.block_edges_3d,
                        };
                        let gl3d_cb = gl3d.clone();
                        let callback = eframe::egui_glow::CallbackFn::new(move |info, painter| {
                            if let Ok(mut state) = gl3d_cb.lock() {
                                state.paint(painter.gl(), &info, &params);
                            }
                        });
                        ui.painter().add(egui::PaintCallback {
                            rect,
                            callback: Arc::new(callback),
                        });
                        if loaded_chunks == 0 {
                            ui.painter().text(
                                rect.center(),
                                Align2::CENTER_CENTER,
                                "Generating terrain…",
                                FontId::proportional(16.0),
                                Color32::from_rgb(25, 50, 76),
                            );
                        }
                    } else if self.vanilla_error.is_some() {
                        // Interactive setup card is drawn as a foreground overlay below.
                    } else {
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            format!(
                                "3D OpenGL unavailable: {}",
                                self.gl3d_error.as_deref().unwrap_or("unknown")
                            ),
                            FontId::proportional(15.0),
                            CRIMSON,
                        );
                    }

                    if let Some(handle) = self.handle.clone() {
                        let label = handle.generator_label();
                        let [x, y, z] = self.cam3d.pos.map(|v| v.floor() as i32);
                        let quart = [x >> 2, y >> 2, z >> 2];
                        let biome = match self.focus_biome {
                            Some((key, biome)) if key == quart => biome,
                            _ => {
                                let biome = handle.biome_at(x, y, z);
                                self.focus_biome = Some((quart, biome));
                                biome
                            }
                        };
                        telemetry_biome_rgb = biome.color_rgb();
                        telemetry_left = format!(
                            "{} · X {x}  Y {y}  Z {z} · Chunk ({ccx}, {ccz})",
                            biome.display_name()
                        );
                        telemetry_right = format!(
                            "{} · {:.0} FPS · {} ch · {:.0}k tris · WASD Fly · M Minimap",
                            label,
                            self.fps,
                            loaded_chunks,
                            total_tris as f64 / 1000.0,
                        );
                    } else {
                        telemetry_left = "Missing vanilla-data".into();
                        telemetry_right =
                            "Set BEICHEN_DATA_DIR or run beichen-vanilla-extract".into();
                    }
                    ctx.request_repaint();
                } else {
                    // --- 2D Infinite Biome Map Viewport ---
                    let w = (rect.width().round() as usize).clamp(64, 2048);
                    let h = (rect.height().round() as usize).clamp(64, 2048);

                    if response.dragged_by(egui::PointerButton::Primary) {
                        let delta = response.drag_delta();
                        if delta != Vec2::ZERO {
                            self.center_x -= delta.x * self.blocks_per_pixel;
                            self.center_z -= delta.y * self.blocks_per_pixel;
                            self.viewport_dirty = true;
                        }
                    }

                    if response.hovered() {
                        let scroll = ui.input(|i| i.raw_scroll_delta.y);
                        if scroll.abs() > 0.1 {
                            let factor = if scroll > 0.0 { 0.84 } else { 1.19 };
                            let old_bpp = self.blocks_per_pixel;
                            let new_bpp = (old_bpp * factor).clamp(0.25, 64.0);
                            if let Some(pointer) = response.hover_pos() {
                                let dx_px = pointer.x - rect.center().x;
                                let dy_px = pointer.y - rect.center().y;
                                let world_x = self.center_x + dx_px * old_bpp;
                                let world_z = self.center_z + dy_px * old_bpp;
                                self.blocks_per_pixel = new_bpp;
                                self.center_x = world_x - dx_px * new_bpp;
                                self.center_z = world_z - dy_px * new_bpp;
                            } else {
                                self.blocks_per_pixel = new_bpp;
                            }
                            self.viewport_dirty = true;
                        }
                    }

                    if self.viewport_dirty || (w, h) != self.last_canvas_size {
                        self.request_render_2d(w, h);
                    }

                    let painter = ui.painter_at(rect);
                    if let (Some(tex), Some((_, _, rx, rz, rbpp, rw, rh))) =
                        (&self.map_texture, self.rendered_view)
                    {
                        let scale = rbpp / self.blocks_per_pixel;
                        let dx = (rx - self.center_x) / self.blocks_per_pixel;
                        let dy = (rz - self.center_z) / self.blocks_per_pixel;
                        let draw_size = Vec2::new(rw as f32 * scale, rh as f32 * scale);
                        let img_rect =
                            Rect::from_center_size(rect.center() + Vec2::new(dx, dy), draw_size);
                        painter.image(
                            tex.id(),
                            img_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else if self.vanilla_error.is_some() {
                        // Interactive setup card is drawn as a foreground overlay below.
                    }

                    let w2s = |wx: f32, wz: f32| -> Pos2 {
                        Pos2::new(
                            rect.center().x + (wx - self.center_x) / self.blocks_per_pixel,
                            rect.center().y + (wz - self.center_z) / self.blocks_per_pixel,
                        )
                    };

                    if self.show_border {
                        let r = self.border_radius as f32;
                        painter.rect_stroke(
                            Rect::from_min_max(w2s(-r, -r), w2s(r, r)),
                            CornerRadius::ZERO,
                            Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(239, 68, 68, 225)),
                            egui::StrokeKind::Middle,
                        );
                    }

                    if self.show_origin {
                        let o = w2s(0.0, 0.0);
                        if rect.contains(o) {
                            painter.line_segment(
                                [o - Vec2::new(9.0, 0.0), o + Vec2::new(9.0, 0.0)],
                                Stroke::new(1.5_f32, Color32::WHITE),
                            );
                            painter.line_segment(
                                [o - Vec2::new(0.0, 9.0), o + Vec2::new(0.0, 9.0)],
                                Stroke::new(1.5_f32, Color32::WHITE),
                            );
                            painter.circle_filled(o, 2.8, GOLD_BRIGHT);
                        }
                    }

                    if self.show_spawn {
                        let sp = self.cached_spawn;
                        let p = w2s(sp.0 as f32, sp.2 as f32);
                        if rect.contains(p) {
                            painter.circle_filled(p, 5.2, EMERALD);
                            painter.circle_stroke(p, 5.2, Stroke::new(1.5_f32, Color32::BLACK));
                            painter.text(
                                p + Vec2::new(8.0, -8.0),
                                Align2::LEFT_BOTTOM,
                                "Spawn",
                                FontId::proportional(11.0),
                                Color32::WHITE,
                            );
                        }
                    }

                    if self.structure_mask.0 != 0 && self.blocks_per_pixel <= 24.0 {
                        if let Some(handle) = self.handle.clone() {
                            let min_x = (self.center_x - rect.width() * 0.5 * self.blocks_per_pixel)
                                .floor() as i32
                                - 64;
                            let max_x = (self.center_x + rect.width() * 0.5 * self.blocks_per_pixel)
                                .ceil() as i32
                                + 64;
                            let min_z = (self.center_z
                                - rect.height() * 0.5 * self.blocks_per_pixel)
                                .floor() as i32
                                - 64;
                            let max_z = (self.center_z
                                + rect.height() * 0.5 * self.blocks_per_pixel)
                                .ceil() as i32
                                + 64;
                            let (gx0, gz0, gx1, gz1) =
                                (min_x >> 7, min_z >> 7, max_x >> 7, max_z >> 7);
                            let key: StructKey = (
                                handle.seed,
                                handle.config,
                                gx0,
                                gz0,
                                gx1,
                                gz1,
                                self.structure_mask.0,
                            );
                            if self.cached_structs_key != Some(key) {
                                self.cached_structs_key = Some(key);
                                let sent = self
                                    .structs_tx
                                    .send(Structs2DRequest {
                                        key,
                                        handle,
                                        min_x: gx0 << 7,
                                        min_z: gz0 << 7,
                                        max_x: ((gx1 + 1) << 7) - 1,
                                        max_z: ((gz1 + 1) << 7) - 1,
                                        mask: self.structure_mask,
                                    })
                                    .is_ok();
                                self.structs_job_pending = sent;
                                if !sent {
                                    self.cached_structs_key = None;
                                }
                            }
                        }
                    }

                    if self.structure_mask.0 != 0 && self.blocks_per_pixel <= 24.0 {
                        let hover = response.hover_pos();
                        let mut hov_s: Option<StructurePlacement> = None;
                        for s in &self.cached_structs {
                            if !self.structure_mask.contains(s.kind) {
                                continue;
                            }
                            let p = w2s(s.x as f32, s.z as f32);
                            if !rect.contains(p) {
                                continue;
                            }
                            let c = s.kind.color_rgb();
                            let is_h = hover.is_some_and(|hp| hp.distance(p) <= 10.0);
                            let rad = if is_h { 9.0 } else { 7.0 };
                            painter.circle_filled(p, rad, Color32::from_rgb(c[0], c[1], c[2]));
                            painter.circle_stroke(
                                p,
                                rad,
                                Stroke::new(1.5_f32, Color32::from_rgb(14, 16, 20)),
                            );
                            if self.show_structure_labels || is_h {
                                painter.text(
                                    p,
                                    Align2::CENTER_CENTER,
                                    s.kind.glyph(),
                                    FontId::monospace(9.5),
                                    Color32::BLACK,
                                );
                            }
                            if is_h {
                                hov_s = Some(*s);
                            }
                        }
                        if let Some(hs) = hov_s {
                            let p = w2s(hs.x as f32, hs.z as f32);
                            let tip = format!(
                                "{} ({}, {}) [{}]",
                                hs.kind.display_name(),
                                hs.x,
                                hs.z,
                                hs.biome.short_name()
                            );
                            let tr = Rect::from_min_size(
                                p + Vec2::new(10.0, -24.0),
                                Vec2::new(tip.len() as f32 * 6.8 + 14.0, 20.0),
                            );
                            painter.rect_filled(tr, CornerRadius::same(6), GLASS_PANEL);
                            painter.rect_stroke(
                                tr,
                                CornerRadius::same(6),
                                Stroke::new(1.0_f32, GLASS_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            painter.text(
                                tr.left_center() + Vec2::new(7.0, 0.0),
                                Align2::LEFT_CENTER,
                                tip,
                                FontId::proportional(11.5),
                                TEXT_PRIMARY,
                            );
                        }
                    }

                    // Double-click anywhere on 2D map to drop straight into 3D at that spot!
                    if response.double_clicked() {
                        if let Some(hp) = response.interact_pointer_pos() {
                            let wx =
                                self.center_x + (hp.x - rect.center().x) * self.blocks_per_pixel;
                            let wz =
                                self.center_z + (hp.y - rect.center().y) * self.blocks_per_pixel;
                            self.center_x = wx;
                            self.center_z = wz;
                            self.set_view_mode(ViewMode::World3D);
                        }
                    }

                    let (hx, hz) = if let Some(hp) = response.hover_pos() {
                        (
                            (self.center_x + (hp.x - rect.center().x) * self.blocks_per_pixel)
                                .round() as i32,
                            (self.center_z + (hp.y - rect.center().y) * self.blocks_per_pixel)
                                .round() as i32,
                        )
                    } else {
                        (self.center_x.round() as i32, self.center_z.round() as i32)
                    };
                    if let Some(handle) = self.handle.clone() {
                        let label = handle.generator_label();
                        let col = self.sample_telemetry(&handle, hx, hz);
                        telemetry_biome_rgb = col.biome.color_rgb();
                        telemetry_left = format!(
                            "{} · X {hx}  Z {hz} · Est Y {} · Chunk ({}, {})",
                            col.biome.display_name(),
                            col.surface_y,
                            hx >> 4,
                            hz >> 4,
                        );
                        telemetry_right = format!(
                            "{} · {:.1} ms · {:.2} b/px · Double-click for 3D",
                            label, self.last_render_ms, self.blocks_per_pixel,
                        );
                    } else {
                        telemetry_left = "Missing vanilla-data".into();
                        telemetry_right =
                            "Set BEICHEN_DATA_DIR or run beichen-vanilla-extract".into();
                    }
                }
            });

        // 3. Floating Top-Left HUD Pill Bar (`cam-pill-bar` style!)
        if self.worldgen_config.profile.is_turbo() {
            egui::Area::new(egui::Id::new("beichen_turbo_experimental_banner"))
                .anchor(Align2::CENTER_TOP, Vec2::new(0.0, stage_rect.top() + 12.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(150, 44, 22, 215))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgb(255, 160, 96),
                        ))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(12, 4))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("EXPERIMENTAL TURBO PROFILE · Non-vanilla approximation")
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                        });
                });
        }

        let lang = self.lang;
        egui::Area::new(egui::Id::new("beichen_top_left_pills"))
            .fixed_pos(Pos2::new(stage_rect.left() + 14.0, stage_rect.top() + 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                glass_pill_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        match self.view_mode {
                            ViewMode::World3D => {
                                if seg_pill(
                                    ui,
                                    self.cam3d.mode == CameraMode3D::Orbit,
                                    lang.t("Orbit", "Órbita"),
                                )
                                .clicked()
                                {
                                    self.cam3d.set_mode(CameraMode3D::Orbit);
                                }
                                if seg_pill(
                                    ui,
                                    self.cam3d.mode == CameraMode3D::FreeFly,
                                    lang.t("Fly", "Vuelo"),
                                )
                                .clicked()
                                {
                                    self.cam3d.set_mode(CameraMode3D::FreeFly);
                                }
                                ui.separator();
                                if ui
                                    .small_button("⌖")
                                    .on_hover_text(lang.t("Center on Origin (0,0)", "Centrar en Origen (0,0)"))
                                    .clicked()
                                {
                                    self.jump_to_xz(0.0, 0.0);
                                }
                                let sky_lbl = match self.sky_3d {
                                    SkyPreset::Daylight => lang.t("☀ Day", "☀ Día"),
                                    SkyPreset::GoldenHour => lang.t("Golden", "Atardecer"),
                                    SkyPreset::Twilight => lang.t("Dusk", "Ocaso"),
                                };
                                if chip_toggle(ui, false, sky_lbl)
                                    .on_hover_text(lang.t("Cycle sky lighting", "Cambiar iluminación del cielo"))
                                    .clicked()
                                {
                                    self.sky_3d = match self.sky_3d {
                                        SkyPreset::Daylight => SkyPreset::GoldenHour,
                                        SkyPreset::GoldenHour => SkyPreset::Twilight,
                                        SkyPreset::Twilight => SkyPreset::Daylight,
                                    };
                                }
                                let ycut_lbl = if self.voxel_cfg.y_cut >= 320 {
                                    lang.t("Y: Full", "Y: Completo").to_string()
                                } else {
                                    format!("Y ≤ {}", self.voxel_cfg.y_cut)
                                };
                                if chip_toggle(ui, self.voxel_cfg.y_cut < 320, &ycut_lbl)
                                    .on_hover_text(lang.t(
                                        "Cycle Y-Cut cave slicer (Full → Y55 → Y10 → Y-20 → Lava -52)",
                                        "Cambiar corte Y para cuevas (Completo → Y55 → Y10 → Y-20 → Lava -52)",
                                    ))
                                    .clicked()
                                {
                                    let next_y = match self.voxel_cfg.y_cut {
                                        320 => 55,
                                        55 => 10,
                                        10 => -20,
                                        -20 => -52,
                                        _ => 320,
                                    };
                                    self.set_y_cut(next_y);
                                }
                                let tex_col = if self.tex_official { EMERALD } else { GOLD };
                                let tex_badge = egui::Frame::NONE
                                    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 10))
                                    .stroke(Stroke::new(1.0_f32, GLASS_BORDER))
                                    .corner_radius(CornerRadius::same(14))
                                    .inner_margin(Margin::symmetric(10, 4))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&self.tex_status)
                                                .size(11.0)
                                                .strong()
                                                .color(tex_col),
                                        );
                                    });
                                let _ = tex_badge.response.on_hover_text(lang.t(
                                    "Official block textures load from a local client.jar (drag & drop or --texture-jar) or the cached atlas",
                                    "Las texturas oficiales se cargan desde un client.jar local (arrastrar o --texture-jar) o el atlas en caché",
                                ));
                            }
                            ViewMode::Map2D => {
                                if ui.small_button("−").clicked() {
                                    self.blocks_per_pixel = (self.blocks_per_pixel * 1.35).clamp(0.25, 64.0);
                                    self.viewport_dirty = true;
                                }
                                ui.label(
                                    RichText::new(format!("{:.1} b/px", self.blocks_per_pixel))
                                        .font(FontId::monospace(11.5))
                                        .color(TEXT_PRIMARY),
                                );
                                if ui.small_button("+").clicked() {
                                    self.blocks_per_pixel = (self.blocks_per_pixel * 0.74).clamp(0.25, 64.0);
                                    self.viewport_dirty = true;
                                }
                                if chip_toggle(ui, false, lang.t("Fit", "Ajustar")).clicked() {
                                    self.center_x = 0.0;
                                    self.center_z = 0.0;
                                    let min_dim = self.last_canvas_size.0.min(self.last_canvas_size.1).max(256) as f32;
                                    self.blocks_per_pixel = ((self.border_radius as f32 * 2.2) / min_dim).clamp(0.25, 64.0);
                                    self.viewport_dirty = true;
                                }
                                ui.separator();
                                egui::ComboBox::from_id_salt("pill_2d_layer")
                                    .selected_text(self.layer.display_name())
                                    .width(116.0)
                                    .show_ui(ui, |ui| {
                                        for l in MapLayer::ALL {
                                            if ui.selectable_value(&mut self.layer, l, l.display_name()).changed() {
                                                self.viewport_dirty = true;
                                            }
                                        }
                                    });
                                if chip_toggle(ui, self.show_grid, lang.t("Grid", "Rejilla")).clicked() {
                                    self.show_grid = !self.show_grid;
                                    self.viewport_dirty = true;
                                }
                                if chip_toggle(ui, self.show_border, lang.t("Border", "Borde")).clicked() {
                                    self.show_border = !self.show_border;
                                    self.needs_frame = true;
                                }
                            }
                        }
                    });
                });
            });

        // 4. Floating Top-Right Interactive 3D Minimap (with glowing FOV cone & click-to-jump!)
        if self.view_mode == ViewMode::World3D {
            if let Some(handle) = self.handle.clone() {
                let aspect = stage_rect.width() / stage_rect.height().max(1.0);
                if let Some((tx, tz)) = self.minimap.draw(
                    ctx,
                    stage_rect,
                    &handle,
                    &self.cam3d,
                    aspect,
                    self.show_border,
                    self.border_radius,
                    self.show_spawn.then_some(self.cached_spawn),
                    self.structure_mask,
                ) {
                    self.jump_to_xz(tx, tz);
                }
            }
        }

        // 5. Floating Left Seed Finder Drawer, Right Options Popover, Update Card & First-Run Setup Card
        self.draw_finder_drawer(ctx, stage_rect);
        self.draw_options_popover(ctx, stage_rect);
        self.draw_update_popover(ctx, stage_rect);
        if self.handle.is_none() {
            self.draw_vanilla_setup_card(ctx, stage_rect);
        }

        // 6. Floating Bottom-Left Compact Telemetry Pill
        egui::Area::new(egui::Id::new("beichen_bottom_telemetry"))
            .fixed_pos(Pos2::new(
                stage_rect.left() + 14.0,
                stage_rect.bottom() - 40.0,
            ))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                glass_pill_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().circle_filled(
                            dot_r.center(),
                            4.5,
                            Color32::from_rgb(
                                telemetry_biome_rgb[0],
                                telemetry_biome_rgb[1],
                                telemetry_biome_rgb[2],
                            ),
                        );
                        ui.label(
                            RichText::new(&telemetry_left)
                                .font(FontId::monospace(11.5))
                                .color(TEXT_PRIMARY),
                        );
                        ui.separator();
                        ui.label(RichText::new(&telemetry_right).size(11.0).color(TEXT_MUTED));
                    });
                });
            });

        // 7. Transient Status Toast (bottom-center)
        if let Some(until) = self.toast_until {
            if Instant::now() < until {
                egui::Area::new(egui::Id::new("beichen_toast"))
                    .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -54.0))
                    .order(egui::Order::Tooltip)
                    .show(ctx, |ui| {
                        glass_pill_frame().show(ui, |ui| {
                            ui.label(RichText::new(&self.toast_msg).size(12.0).color(GOLD_BRIGHT));
                        });
                    });
            } else {
                self.toast_until = None;
            }
        }

        // 8. Drag-and-drop overlay when hovering a `.jar` file over the window
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(
                stage_rect,
                CornerRadius::ZERO,
                Color32::from_black_alpha(165),
            );
            let card = Rect::from_center_size(stage_rect.center(), Vec2::new(500.0, 96.0));
            painter.rect_filled(card, CornerRadius::same(14), GLASS_PANEL);
            painter.rect_stroke(
                card,
                CornerRadius::same(14),
                Stroke::new(2.0_f32, GOLD),
                egui::StrokeKind::Inside,
            );
            painter.text(
                card.center(),
                Align2::CENTER_CENTER,
                self.t(
                    "Drop client.jar for official textures, or a vanilla-data folder to install MC 26.4 data",
                    "Suelta client.jar para texturas oficiales, o una carpeta vanilla-data para instalar MC 26.4",
                ),
                FontId::proportional(14.0),
                GOLD_BRIGHT,
            );
        }

        if self.tex_rx.is_some()
            || self.metrics_rx.is_some()
            || self.searching
            || self.gpu_probing
            || self.setup_extracting
            || self.update_checking
            || self.update_installing
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else if let Some(next_at) = self.update_next_check_at {
            let now = Instant::now();
            if next_at > now {
                ctx.request_repaint_after((next_at - now).min(std::time::Duration::from_secs(60)));
            } else {
                ctx.request_repaint();
            }
        }
        if self.view_mode == ViewMode::Map2D
            && self.handle.is_some()
            && (self.rendered_view.is_none() || self.viewport_dirty || self.map_job_pending)
        {
            ctx.request_repaint();
        }
        if self.structs_job_pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.needs_frame {
            self.needs_frame = false;
            ctx.request_repaint();
        }
        if self.telemetry_stale {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let (Some(gl), Some(state)) = (gl, &self.gl3d) {
            if let Ok(mut guard) = state.lock() {
                guard.destroy(gl);
            }
        }
    }
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("read_dir {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("entry {}: {e}", src.display()))?;
        let s = entry.path();
        let meta = std::fs::symlink_metadata(&s).map_err(|e| format!("stat {}: {e}", s.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name == ".cache" {
            continue;
        }
        let d = dst.join(name);
        if meta.is_dir() {
            copy_dir_recursive(&s, &d)?;
        } else if meta.is_file() {
            std::fs::copy(&s, &d)
                .map_err(|e| format!("copy {} -> {}: {e}", s.display(), d.display()))?;
        }
    }
    Ok(())
}

fn startup_log_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("BeichenBiomes").join("startup.log")
}

fn append_startup_log(msg: &str) {
    let path = startup_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

#[cfg(windows)]
fn show_fatal_dialog(title: &str, body: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    let w_body: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    let w_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            core::ptr::null_mut(),
            w_body.as_ptr(),
            w_title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_fatal_dialog(title: &str, body: &str) {
    eprintln!("{title}: {body}");
}

fn install_crash_dialog_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let is_main = std::thread::current().name() == Some("main");
        if is_main {
            let msg = format!("BeichenBiomes encountered an unexpected error:\n{info}");
            append_startup_log(&msg);
            prev(info);
            let log = startup_log_path();
            show_fatal_dialog(
                "BeichenBiomes Error",
                &format!("{msg}\n\nDetails were saved to:\n{}", log.display()),
            );
        } else {
            prev(info);
        }
    }));
}

fn cli_error(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(2);
}

fn cli_arg(args: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    args.get(*i)
        .cloned()
        .unwrap_or_else(|| cli_error(format!("{flag} requires a value")))
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut seed = 20260930i64;
    let mut profile = WorldgenProfile::Vanilla;
    let mut explicit_salt: Option<String> = None;
    let mut radius = 1500i32;
    let mut preset = FilterPreset::AutoUhc;
    let mut initial_mode = ViewMode::World3D;
    let mut export_png: Option<PathBuf> = None;
    let mut export_3d_png: Option<PathBuf> = None;
    let mut texture_jar: Option<PathBuf> = None;
    let mut r3d_cfg = Render3DConfig::default();

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--seed" => {
                let v = cli_arg(&args, &mut i, flag);
                seed = parse_seed(&v).unwrap_or_else(|error| cli_error(error));
            }
            "--profile" | "--engine" | "--generator" => {
                let v = cli_arg(&args, &mut i, flag);
                profile = WorldgenProfile::parse(&v).unwrap_or_else(|error| cli_error(error));
            }
            "--salt" => {
                explicit_salt = Some(cli_arg(&args, &mut i, flag));
            }
            "--radius" => {
                let v = cli_arg(&args, &mut i, flag);
                let r = v
                    .parse::<i32>()
                    .unwrap_or_else(|_| cli_error(format!("invalid --radius value '{v}'")));
                radius = r.clamp(128, 8000);
            }
            "--preset" => {
                let v = cli_arg(&args, &mut i, flag);
                preset = FilterPreset::from_name(&v)
                    .unwrap_or_else(|| cli_error(format!("unknown --preset value '{v}'")));
            }
            "--3d" => initial_mode = ViewMode::World3D,
            "--2d" => initial_mode = ViewMode::Map2D,
            "--export-png" => {
                export_png = Some(PathBuf::from(cli_arg(&args, &mut i, flag)));
            }
            "--export-3d-png" => {
                export_3d_png = Some(PathBuf::from(cli_arg(&args, &mut i, flag)));
            }
            "--texture-jar" => {
                texture_jar = Some(PathBuf::from(cli_arg(&args, &mut i, flag)));
            }
            "--x" => {
                let v = cli_arg(&args, &mut i, flag);
                r3d_cfg.focus_x = v
                    .parse::<f32>()
                    .unwrap_or_else(|_| cli_error(format!("invalid --x value '{v}'")));
            }
            "--z" => {
                let v = cli_arg(&args, &mut i, flag);
                r3d_cfg.focus_z = v
                    .parse::<f32>()
                    .unwrap_or_else(|_| cli_error(format!("invalid --z value '{v}'")));
            }
            "--y-cut" => {
                let v = cli_arg(&args, &mut i, flag);
                let y = v
                    .parse::<i32>()
                    .unwrap_or_else(|_| cli_error(format!("invalid --y-cut value '{v}'")));
                r3d_cfg.voxel.y_cut = y.clamp(-64, 320);
            }
            "--caves" => {
                cli_error("--caves is not supported: caves are always generated in vanilla 26.4");
            }
            "--sky" => {
                let v = cli_arg(&args, &mut i, flag);
                r3d_cfg.sky = match v.to_ascii_lowercase().as_str() {
                    "golden" | "sunset" => SkyPreset::GoldenHour,
                    "twilight" | "night" => SkyPreset::Twilight,
                    _ => SkyPreset::Daylight,
                };
            }
            other => cli_error(format!("unsupported argument '{other}'")),
        }
        i += 1;
    }

    if (export_png.is_some() || export_3d_png.is_some()) && texture_jar.is_some() {
        if let Some(jar) = &texture_jar {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                load_official_atlas(Some(jar.as_path()))
            }))
            .unwrap_or_else(|_| Err("texture archive could not be decoded".to_string()));
            if let Err(e) = res {
                cli_error(format!("texture jar error: {e}"));
            }
        }
    }

    let (resolved_salt, initial_salt_source) =
        WorldgenConfig::resolve_salt_with_source(explicit_salt.as_deref());
    let wg_config = WorldgenConfig::new(profile, resolved_salt);
    let initial_salt_text = if initial_salt_source == SaltSource::Explicit {
        explicit_salt.unwrap_or_default()
    } else {
        String::new()
    };

    if let Some(out) = export_png {
        let handle = VanillaWorldHandle::new_with_config(seed, wg_config)
            .unwrap_or_else(|e| cli_error(format!("failed to load vanilla data: {e}")));
        let cfg = MapRenderConfig {
            width: 1024,
            height: 1024,
            center_x: r3d_cfg.focus_x,
            center_z: r3d_cfg.focus_z,
            blocks_per_pixel: (2.0 * radius as f32) / 1024.0,
            layer: MapLayer::ShadedBiomes,
            draw_structures: StructureMask::ALL,
            border_radius: Some(radius),
            show_grid: true,
            show_origin: true,
            ..Default::default()
        };
        let img = handle.render_map(&cfg);
        if let Err(e) = write_png(&out, &img) {
            cli_error(format!("write PNG failed: {e}"));
        }
        return Ok(());
    }

    if let Some(out) = export_3d_png {
        let handle = VanillaWorldHandle::new_with_config(seed, wg_config)
            .unwrap_or_else(|e| cli_error(format!("failed to load vanilla data: {e}")));
        let img = render_3d_vanilla_perspective(handle.as_ref(), &r3d_cfg, 0)
            .unwrap_or_else(|e| cli_error(format!("3D export failed: {e}")));
        if let Err(e) = write_png(&out, &img) {
            cli_error(format!("write 3D PNG failed: {e}"));
        }
        return Ok(());
    }

    cleanup_old_update_binary();
    install_crash_dialog_hook();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("BeichenBiomes — Real Minecraft 26.4 3D & 2D Seed Viewer")
            .with_inner_size([1240.0, 740.0])
            .with_min_inner_size([880.0, 560.0]),
        depth_buffer: 24,
        multisampling: 4,
        ..Default::default()
    };

    let res = eframe::run_native(
        "BeichenBiomes",
        options,
        Box::new(move |cc| {
            Ok(Box::new(BeichenBiomesApp::new(
                seed,
                wg_config,
                initial_salt_text,
                initial_salt_source,
                radius,
                preset,
                initial_mode,
                texture_jar,
                &r3d_cfg,
                cc.gl.as_ref(),
            )))
        }),
    );
    if let Err(ref e) = res {
        let log = startup_log_path();
        let msg = format!(
            "BeichenBiomes failed to start the graphics window:\n{e}\n\n\
             Ensure your graphics driver supports OpenGL 3.3 Core.\n\
             Details were saved to:\n{}",
            log.display()
        );
        append_startup_log(&msg);
        show_fatal_dialog("BeichenBiomes Startup Error", &msg);
    }
    res
}
