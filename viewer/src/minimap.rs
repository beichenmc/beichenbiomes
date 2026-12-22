//! Replay-style floating 3D Minimap with live glowing FOV vision cone, world
//! border, structure pins, compass readout, and click/drag-to-teleport.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use beichen_seedmap::render::{MapLayer, MapRenderConfig};
use beichen_seedmap::structures::{StructureMask, StructurePlacement};
use beichen_seedmap::vanilla_engine::VanillaWorldHandle;
use beichen_seedmap::WorldgenConfig;
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Shape,
    Stroke, TextureHandle, TextureOptions, Vec2,
};

use crate::gl3d::{Camera3D, CameraMode3D};
use crate::theme::{
    CYAN, EMERALD, GLASS_BORDER, GOLD_BRIGHT, TEXT_MUTED, TEXT_PRIMARY, chip_toggle, compass_label,
    glass_card_frame,
};

/// Minimap scope mode: fixed full border world, or camera-centered local radar.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MinimapScope {
    Border,
    Local250,
    Local600,
}

impl MinimapScope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Border => "Border",
            Self::Local250 => "±250",
            Self::Local600 => "±600",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Local600 => Self::Local250,
            Self::Local250 => Self::Border,
            Self::Border => Self::Local600,
        }
    }
}

type MinimapKey = (i64, WorldgenConfig, i32, i32, i32, u32);

struct MinimapRequest {
    job_id: u64,
    key: MinimapKey,
    handle: Arc<VanillaWorldHandle>,
    cfg: MapRenderConfig,
    structures: Option<(i32, i32, i32, i32, StructureMask)>,
}

struct MinimapResponse {
    job_id: u64,
    key: MinimapKey,
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    structs: Vec<StructurePlacement>,
}

fn spawn_minimap_worker(req_rx: Receiver<MinimapRequest>, res_tx: Sender<MinimapResponse>) {
    std::thread::Builder::new()
        .name("beichen-minimap".into())
        .spawn(move || {
            while let Ok(mut req) = req_rx.recv() {
                while let Ok(newer) = req_rx.try_recv() {
                    req = newer;
                }
                let img = req.handle.render_map(&req.cfg);
                let structs = match req.structures {
                    Some((min_x, min_z, max_x, max_z, mask)) if mask.0 != 0 => req
                        .handle
                        .structures_in_rect(min_x, min_z, max_x, max_z, mask),
                    _ => Vec::new(),
                };
                if res_tx
                    .send(MinimapResponse {
                        job_id: req.job_id,
                        key: req.key,
                        rgba: img.rgba,
                        width: img.width,
                        height: img.height,
                        structs,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .expect("spawn minimap worker");
}

pub struct Minimap3D {
    pub visible: bool,
    pub scope: MinimapScope,
    texture: Option<TextureHandle>,
    structs: Vec<StructurePlacement>,
    req_tx: Sender<MinimapRequest>,
    res_rx: Receiver<MinimapResponse>,
    active_job: u64,
    requested_key: Option<MinimapKey>,
}

impl Default for Minimap3D {
    fn default() -> Self {
        let (req_tx, req_rx) = mpsc::channel();
        let (res_tx, res_rx) = mpsc::channel();
        spawn_minimap_worker(req_rx, res_tx);
        Self {
            visible: true,
            scope: MinimapScope::Local600,
            texture: None,
            structs: Vec::new(),
            req_tx,
            res_rx,
            active_job: 0,
            requested_key: None,
        }
    }
}

impl Minimap3D {
    pub fn invalidate(&mut self) {
        self.texture = None;
        self.structs.clear();
        self.requested_key = None;
        self.active_job = self.active_job.wrapping_add(1);
    }

    /// Draw the floating top-right minimap card over `stage_rect`.
    /// Returns `Some((wx, wz))` if the user clicks or drags on the minimap to teleport the 3D camera!
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        stage_rect: Rect,
        handle: &Arc<VanillaWorldHandle>,
        cam: &Camera3D,
        aspect: f32,
        show_border: bool,
        border_radius: i32,
        spawn: Option<(i32, i32, i32)>,
        structure_mask: StructureMask,
    ) -> Option<(f32, f32)> {
        if !self.visible {
            return None;
        }

        // Poll async minimap map + structure results (stale jobs are ignored).
        loop {
            match self.res_rx.try_recv() {
                Ok(resp) => {
                    if resp.job_id == self.active_job && Some(resp.key) == self.requested_key {
                        let ci = ColorImage::from_rgba_unmultiplied(
                            [resp.width, resp.height],
                            &resp.rgba,
                        );
                        match &mut self.texture {
                            Some(t) => t.set(ci, TextureOptions::NEAREST),
                            None => {
                                self.texture = Some(ctx.load_texture(
                                    "beichen_3d_minimap",
                                    ci,
                                    TextureOptions::NEAREST,
                                ));
                            }
                        }
                        self.structs = resp.structs;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }

        let map_px = 212.0f32;
        let card_w = map_px + 20.0;
        let anchor = Pos2::new(stage_rect.right() - card_w - 14.0, stage_rect.top() + 14.0);
        let mut teleport: Option<(f32, f32)> = None;

        let eye = cam.eye();
        let target = cam.target();
        let fwd = cam.forward();

        let (center_x, center_z, half_blocks) = match self.scope {
            MinimapScope::Border => (0, 0, border_radius.max(250)),
            MinimapScope::Local250 => (
                ((eye[0] as i32) >> 5) << 5,
                ((eye[2] as i32) >> 5) << 5,
                250,
            ),
            MinimapScope::Local600 => (
                ((eye[0] as i32) >> 6) << 6,
                ((eye[2] as i32) >> 6) << 6,
                600,
            ),
        };

        // Queue the 212×212 vanilla biome backdrop + structure pins on the background worker
        // whenever seed / center / radius / structure mask changes.
        let key: MinimapKey = (
            handle.seed,
            handle.config,
            center_x,
            center_z,
            half_blocks,
            structure_mask.0,
        );
        if self.requested_key != Some(key) {
            let sz = 212usize;
            let cfg = MapRenderConfig {
                width: sz,
                height: sz,
                center_x: center_x as f32,
                center_z: center_z as f32,
                blocks_per_pixel: (half_blocks as f32 * 2.0) / sz as f32,
                layer: MapLayer::ShadedBiomes,
                draw_structures: StructureMask::NONE,
                border_radius: None,
                show_grid: false,
                show_origin: false,
            };
            let structures = (structure_mask.0 != 0).then_some((
                center_x - half_blocks,
                center_z - half_blocks,
                center_x + half_blocks,
                center_z + half_blocks,
                structure_mask,
            ));
            self.active_job = self.active_job.wrapping_add(1);
            self.requested_key = Some(key);
            self.structs.clear();
            let _ = self.req_tx.send(MinimapRequest {
                job_id: self.active_job,
                key,
                handle: handle.clone(),
                cfg,
                structures,
            });
        }

        egui::Area::new(egui::Id::new("beichen_minimap_card"))
            .fixed_pos(anchor)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                glass_card_frame().show(ui, |ui| {
                    ui.set_width(map_px);

                    // Card Header: Compass + Scope cycle + Hide
                    ui.horizontal(|ui| {
                        let comp = compass_label(fwd[0], fwd[2]);
                        ui.label(RichText::new(comp).size(11.5).strong().color(GOLD_BRIGHT));
                        ui.label(RichText::new("Minimap").size(11.5).color(TEXT_MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("×").size(10.5).color(TEXT_MUTED),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Hide minimap (M)")
                                .clicked()
                            {
                                self.visible = false;
                            }
                            if chip_toggle(ui, true, self.scope.label())
                                .on_hover_text("Cycle minimap zoom")
                                .clicked()
                            {
                                self.scope = self.scope.next();
                            }
                        });
                    });

                    ui.add_space(4.0);

                    // Interactive 212×212 minimap canvas
                    let (mrect, resp) =
                        ui.allocate_exact_size(Vec2::splat(map_px), Sense::click_and_drag());
                    let painter = ui.painter_at(mrect);

                    // Rounded border clip backdrop
                    painter.rect_filled(
                        mrect,
                        CornerRadius::same(8),
                        Color32::from_rgb(12, 16, 22),
                    );
                    if let Some(tex) = &self.texture {
                        painter.image(
                            tex.id(),
                            mrect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }

                    let to_px = |wx: f32, wz: f32| -> Pos2 {
                        let nx = (wx - (center_x as f32 - half_blocks as f32))
                            / (half_blocks as f32 * 2.0);
                        let nz = (wz - (center_z as f32 - half_blocks as f32))
                            / (half_blocks as f32 * 2.0);
                        Pos2::new(
                            mrect.left() + nx * mrect.width(),
                            mrect.top() + nz * mrect.height(),
                        )
                    };

                    // Subtle chunk/region grid lines
                    let grid_step = if half_blocks <= 300 { 64 } else { 256 };
                    let gx0 = ((center_x - half_blocks) / grid_step) * grid_step;
                    let gz0 = ((center_z - half_blocks) / grid_step) * grid_step;
                    let gcol = Color32::from_rgba_unmultiplied(255, 255, 255, 18);
                    let mut x = gx0;
                    while x <= center_x + half_blocks {
                        let p = to_px(x as f32, center_z as f32);
                        if p.x >= mrect.left() && p.x <= mrect.right() {
                            painter.line_segment(
                                [Pos2::new(p.x, mrect.top()), Pos2::new(p.x, mrect.bottom())],
                                Stroke::new(1.0_f32, gcol),
                            );
                        }
                        x += grid_step;
                    }
                    let mut z = gz0;
                    while z <= center_z + half_blocks {
                        let p = to_px(center_x as f32, z as f32);
                        if p.y >= mrect.top() && p.y <= mrect.bottom() {
                            painter.line_segment(
                                [Pos2::new(mrect.left(), p.y), Pos2::new(mrect.right(), p.y)],
                                Stroke::new(1.0_f32, gcol),
                            );
                        }
                        z += grid_step;
                    }

                    // World Border square
                    if show_border && border_radius > 0 {
                        let r = border_radius as f32;
                        let b0 = to_px(-r, -r);
                        let b1 = to_px(r, r);
                        painter.rect_stroke(
                            Rect::from_min_max(b0, b1),
                            CornerRadius::ZERO,
                            Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(239, 68, 68, 220)),
                            egui::StrokeKind::Middle,
                        );
                    }

                    // Origin & Spawn markers
                    let orig = to_px(0.0, 0.0);
                    if mrect.contains(orig) {
                        painter.line_segment(
                            [orig - Vec2::new(5.0, 0.0), orig + Vec2::new(5.0, 0.0)],
                            Stroke::new(1.2_f32, Color32::WHITE),
                        );
                        painter.line_segment(
                            [orig - Vec2::new(0.0, 5.0), orig + Vec2::new(0.0, 5.0)],
                            Stroke::new(1.2_f32, Color32::WHITE),
                        );
                    }
                    if let Some((sx, _, sz)) = spawn {
                        let sp = to_px(sx as f32, sz as f32);
                        if mrect.contains(sp) {
                            painter.circle_filled(sp, 3.2, EMERALD);
                            painter.circle_stroke(sp, 3.2, Stroke::new(1.0_f32, Color32::BLACK));
                        }
                    }

                    // Structure pins on minimap
                    for s in &self.structs {
                        let p = to_px(s.x as f32, s.z as f32);
                        if !mrect.contains(p) {
                            continue;
                        }
                        let c = s.kind.color_rgb();
                        painter.circle_filled(p, 3.2, Color32::from_rgb(c[0], c[1], c[2]));
                        painter.circle_stroke(
                            p,
                            3.2,
                            Stroke::new(1.0_f32, Color32::from_rgb(14, 16, 20)),
                        );
                    }

                    // Glowing Gold-Cyan 3D Camera FOV Vision Cone (dual outer + core cone)
                    let ep = to_px(eye[0], eye[2]);
                    let tp = to_px(target[0], target[2]);
                    let heading = fwd[0].atan2(fwd[2]); // 0 = +Z, pi/2 = +X
                    let v_fov_rad = cam.fov_deg.to_radians();
                    let h_fov_half = ((v_fov_rad * 0.5).tan() * aspect.clamp(0.8, 1.85)).atan();
                    let cone_len = (ep.distance(tp) * 1.45 + 38.0).clamp(44.0, 108.0);
                    let a1 = heading - h_fov_half;
                    let a2 = heading + h_fov_half;

                    let ep_c = Pos2::new(
                        ep.x.clamp(mrect.left() - 20.0, mrect.right() + 20.0),
                        ep.y.clamp(mrect.top() - 20.0, mrect.bottom() + 20.0),
                    );
                    let p_left =
                        Pos2::new(ep_c.x + a1.sin() * cone_len, ep_c.y + a1.cos() * cone_len);
                    let p_right =
                        Pos2::new(ep_c.x + a2.sin() * cone_len, ep_c.y + a2.cos() * cone_len);
                    let p_mid_l = Pos2::new(
                        ep_c.x + a1.sin() * cone_len * 0.55,
                        ep_c.y + a1.cos() * cone_len * 0.55,
                    );
                    let p_mid_r = Pos2::new(
                        ep_c.x + a2.sin() * cone_len * 0.55,
                        ep_c.y + a2.cos() * cone_len * 0.55,
                    );

                    // Outer soft cyan cone + inner bright gold core wedge
                    painter.add(Shape::convex_polygon(
                        vec![ep_c, p_left, p_right],
                        Color32::from_rgba_unmultiplied(92, 200, 220, 48),
                        Stroke::NONE,
                    ));
                    painter.add(Shape::convex_polygon(
                        vec![ep_c, p_mid_l, p_mid_r],
                        Color32::from_rgba_unmultiplied(255, 216, 115, 76),
                        Stroke::NONE,
                    ));
                    painter.line_segment(
                        [ep_c, p_left],
                        Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(255, 216, 115, 195)),
                    );
                    painter.line_segment(
                        [ep_c, p_right],
                        Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(255, 216, 115, 195)),
                    );

                    // Orbit look-target ring
                    if cam.mode == CameraMode3D::Orbit && mrect.contains(tp) {
                        painter.circle_stroke(tp, 4.5, Stroke::new(1.5_f32, GOLD_BRIGHT));
                    }

                    // Camera eye bright gold dot
                    let dot = Pos2::new(
                        ep.x.clamp(mrect.left() + 6.0, mrect.right() - 6.0),
                        ep.y.clamp(mrect.top() + 6.0, mrect.bottom() - 6.0),
                    );
                    painter.circle_filled(dot, 4.8, GOLD_BRIGHT);
                    painter.circle_stroke(
                        dot,
                        4.8,
                        Stroke::new(1.8_f32, Color32::from_rgb(14, 16, 20)),
                    );

                    // Crisp frame stroke + subtle North indicator badge
                    painter.rect_stroke(
                        mrect,
                        CornerRadius::same(8),
                        Stroke::new(1.0_f32, GLASS_BORDER),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        Pos2::new(mrect.center().x, mrect.top() + 4.0),
                        Align2::CENTER_TOP,
                        "N",
                        FontId::monospace(10.0),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 175),
                    );

                    // Click or drag anywhere on the minimap to teleport 3D camera!
                    if (resp.clicked() || resp.dragged()) && resp.interact_pointer_pos().is_some() {
                        let hp = resp.interact_pointer_pos().unwrap();
                        let nx = ((hp.x - mrect.left()) / mrect.width()).clamp(0.0, 1.0);
                        let nz = ((hp.y - mrect.top()) / mrect.height()).clamp(0.0, 1.0);
                        let wx = (center_x as f32 - half_blocks as f32)
                            + nx * (half_blocks as f32 * 2.0);
                        let wz = (center_z as f32 - half_blocks as f32)
                            + nz * (half_blocks as f32 * 2.0);
                        teleport = Some((wx, wz));
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "X {:.0} · Y {:.0} · Z {:.0}",
                                eye[0], eye[1], eye[2]
                            ))
                            .font(FontId::monospace(11.0))
                            .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new("Click to jump")
                                    .size(10.0)
                                    .color(CYAN.linear_multiply(0.8)),
                            );
                        });
                    });
                });
            });

        teleport
    }
}
