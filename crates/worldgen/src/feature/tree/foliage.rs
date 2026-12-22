//! `feature/foliageplacers/**` ports (`FoliagePlacer`, `FoliagePlacerType`
//! and every concrete placer).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::providers::IntProvider;
use crate::feature::tree::{valid_tree_pos, TreePlacement};
use crate::feature::{Direction, PosExt, Rng};

/// `FoliagePlacer.FoliageAttachment` (`FoliagePlacer`).
#[derive(Clone, Debug)]
pub struct FoliageAttachment {
    pub pos: BlockPos,
    pub radius_offset: i32,
    pub double_trunk: bool,
}

impl FoliageAttachment {
    pub fn new(pos: BlockPos, radius_offset: i32, double_trunk: bool) -> Self {
        Self {
            pos,
            radius_offset,
            double_trunk,
        }
    }
}

/// `FoliagePlacer` (`FoliagePlacer`).
#[derive(Clone, Debug)]
pub struct FoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub kind: FoliageKind,
}

/// `FoliagePlacerType` (`FoliagePlacerType`).
#[derive(Clone, Debug)]
pub enum FoliageKind {
    /// `BlobFoliagePlacer` (`BlobFoliagePlacer`).
    Blob { height: i32 },
    /// `SpruceFoliagePlacer` (`SpruceFoliagePlacer`).
    Spruce { trunk_height: IntProvider },
    /// `PineFoliagePlacer` (`PineFoliagePlacer`).
    Pine { height: IntProvider },
    /// `AcaciaFoliagePlacer` (`AcaciaFoliagePlacer`).
    Acacia,
    /// `BushFoliagePlacer` (`BushFoliagePlacer`).
    Bush { height: i32 },
    /// `FancyFoliagePlacer` (`FancyFoliagePlacer`).
    Fancy { height: i32 },
    /// `MegaJungleFoliagePlacer` (`MegaJungleFoliagePlacer`).
    MegaJungle { height: i32 },
    /// `MegaPineFoliagePlacer` (`MegaPineFoliagePlacer`).
    MegaPine { crown_height: IntProvider },
    /// `DarkOakFoliagePlacer` (`DarkOakFoliagePlacer`).
    DarkOak,
    /// `RandomSpreadFoliagePlacer` (`RandomSpreadFoliagePlacer`).
    RandomSpread {
        foliage_height: IntProvider,
        leaf_placement_attempts: i32,
    },
    /// `PoplarFoliagePlacer` (`PoplarFoliagePlacer`), new in 26.3.
    Poplar {
        height: IntProvider,
        side_hole_chance: f32,
    },
    /// `CherryFoliagePlacer` (`CherryFoliagePlacer`).
    Cherry {
        height: IntProvider,
        wide_bottom_layer_hole_chance: f32,
        corner_hole_chance: f32,
        hanging_leaves_chance: f32,
        hanging_leaves_extension_chance: f32,
    },
}

impl FoliagePlacer {
    /// `FoliagePlacer.CODEC` dispatch (`FoliagePlacer`).
    pub fn parse(v: &Value) -> FoliagePlacer {
        let radius = IntProvider::parse(&v["radius"]);
        let offset = IntProvider::parse(&v["offset"]);
        let kind = match v["type"].as_str().unwrap() {
            "minecraft:blob_foliage_placer" => FoliageKind::Blob {
                height: v["height"].as_i64().unwrap() as i32,
            },
            "minecraft:spruce_foliage_placer" => FoliageKind::Spruce {
                trunk_height: IntProvider::parse(&v["trunk_height"]),
            },
            "minecraft:pine_foliage_placer" => FoliageKind::Pine {
                height: IntProvider::parse(&v["height"]),
            },
            "minecraft:acacia_foliage_placer" => FoliageKind::Acacia,
            "minecraft:bush_foliage_placer" => FoliageKind::Bush {
                height: v["height"].as_i64().unwrap() as i32,
            },
            "minecraft:fancy_foliage_placer" => FoliageKind::Fancy {
                height: v["height"].as_i64().unwrap() as i32,
            },
            "minecraft:jungle_foliage_placer" => FoliageKind::MegaJungle {
                height: v["height"].as_i64().unwrap() as i32,
            },
            "minecraft:mega_pine_foliage_placer" => FoliageKind::MegaPine {
                crown_height: IntProvider::parse(&v["crown_height"]),
            },
            "minecraft:dark_oak_foliage_placer" => FoliageKind::DarkOak,
            "minecraft:random_spread_foliage_placer" => FoliageKind::RandomSpread {
                foliage_height: IntProvider::parse(&v["foliage_height"]),
                leaf_placement_attempts: v["leaf_placement_attempts"].as_i64().unwrap() as i32,
            },
            // `PoplarFoliagePlacer.CODEC`
            // (`PoplarFoliagePlacer`).
            "minecraft:poplar_foliage_placer" => FoliageKind::Poplar {
                height: IntProvider::parse(&v["height"]),
                side_hole_chance: v["side_hole_chance"].as_f64().unwrap() as f32,
            },
            "minecraft:cherry_foliage_placer" => FoliageKind::Cherry {
                height: IntProvider::parse(&v["height"]),
                wide_bottom_layer_hole_chance: v["wide_bottom_layer_hole_chance"].as_f64().unwrap()
                    as f32,
                corner_hole_chance: v["corner_hole_chance"].as_f64().unwrap() as f32,
                hanging_leaves_chance: v["hanging_leaves_chance"].as_f64().unwrap() as f32,
                hanging_leaves_extension_chance: v["hanging_leaves_extension_chance"]
                    .as_f64()
                    .unwrap() as f32,
            },
            other => panic!("unimplemented foliage_placer {other}"),
        };
        FoliagePlacer {
            radius,
            offset,
            kind,
        }
    }

    /// `FoliagePlacer.foliageHeight` for every concrete placer.
    pub fn foliage_height(
        &self,
        random: &mut dyn Rng,
        tree_height: i32,
        _config: &crate::feature::tree::TreeConfiguration,
    ) -> i32 {
        match &self.kind {
            FoliageKind::Blob { height } | FoliageKind::Bush { height } => *height,
            // `SpruceFoliagePlacer.foliageHeight` (`SpruceFoliagePlacer`).
            FoliageKind::Spruce { trunk_height } => {
                4.max(tree_height - trunk_height.sample(random))
            }
            // `PineFoliagePlacer.foliageHeight` (`PineFoliagePlacer`).
            FoliageKind::Pine { height } => height.sample(random),
            // `AcaciaFoliagePlacer.foliageHeight` (`AcaciaFoliagePlacer`).
            FoliageKind::Acacia => 0,
            // `FancyFoliagePlacer.foliageHeight` inherits `BlobFoliagePlacer`
            // (`BlobFoliagePlacer`).
            FoliageKind::Fancy { height } => *height,
            // `MegaJungleFoliagePlacer.foliageHeight` (`MegaJungleFoliagePlacer`).
            FoliageKind::MegaJungle { height } => *height,
            // `MegaPineFoliagePlacer.foliageHeight` (`MegaPineFoliagePlacer`).
            FoliageKind::MegaPine { crown_height } => crown_height.sample(random),
            // `DarkOakFoliagePlacer.foliageHeight` (`DarkOakFoliagePlacer`).
            FoliageKind::DarkOak => 4,
            // `RandomSpreadFoliagePlacer.foliageHeight` (`RandomSpreadFoliagePlacer`).
            FoliageKind::RandomSpread { foliage_height, .. } => foliage_height.sample(random),
            // `PoplarFoliagePlacer.foliageHeight`
            // (`PoplarFoliagePlacer`).
            FoliageKind::Poplar { height, .. } => height.sample(random),
            // `CherryFoliagePlacer.foliageHeight` (`CherryFoliagePlacer`).
            FoliageKind::Cherry { height, .. } => height.sample(random),
        }
    }

    /// `FoliagePlacer.foliageRadius` (`FoliagePlacer`) with the
    /// `PineFoliagePlacer` override (`PineFoliagePlacer`).
    pub fn foliage_radius(&self, random: &mut dyn Rng, trunk_height: i32) -> i32 {
        let base = self.radius.sample(random);
        match &self.kind {
            FoliageKind::Pine { .. } => base + random.next_int_bound(1.max(trunk_height + 1)),
            _ => base,
        }
    }

    /// `FoliagePlacer.createFoliage` (`FoliagePlacer`).
    pub fn create_foliage(
        &self,
        p: &mut TreePlacement,
        _tree_height: i32,
        attachment: &FoliageAttachment,
        foliage_height: i32,
        leaf_radius: i32,
    ) {
        // `this.offset(random)` is sampled before the concrete createFoliage.
        let offset = self.offset.sample(p.random);
        self.create_foliage_with_offset(p, attachment, foliage_height, leaf_radius, offset);
    }

    /// The concrete `createFoliage(..., offset)` implementations.
    fn create_foliage_with_offset(
        &self,
        p: &mut TreePlacement,
        attachment: &FoliageAttachment,
        foliage_height: i32,
        leaf_radius: i32,
        offset: i32,
    ) {
        match &self.kind {
            // `BlobFoliagePlacer.createFoliage` (`BlobFoliagePlacer`).
            FoliageKind::Blob { .. } => {
                let mut yo = offset;
                while yo >= offset - foliage_height {
                    let current_radius =
                        0.max(leaf_radius + attachment.radius_offset - 1 - yo / 2);
                    place_leaves_row(
                        p,
                        attachment.pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    yo -= 1;
                }
            }
            // `PoplarFoliagePlacer.createFoliage`
            // (`PoplarFoliagePlacer`).
            FoliageKind::Poplar { side_hole_chance, .. } => {
                let double_trunk = attachment.double_trunk;
                let foliage_pos = attachment.pos.above(offset);
                let current_radius = leaf_radius + attachment.radius_offset - 1;
                // `random.nextBoolean()` is drawn before any row.
                let flip_rhombus_shape = p.random.next_boolean();
                let foliage_height_with_offset = foliage_height;
                let rows: [(i32, i32); 3] = [
                    (current_radius - 2, foliage_height_with_offset - 1),
                    (current_radius - 1, foliage_height_with_offset - 2),
                    (current_radius - 1, foliage_height_with_offset - 3),
                ];
                for (radius, y) in rows {
                    poplar_leaves_row(
                        p,
                        foliage_pos,
                        radius,
                        y,
                        double_trunk,
                        foliage_height_with_offset,
                        flip_rhombus_shape,
                        *side_hole_chance,
                    );
                }
                let mut y = foliage_height_with_offset - 4;
                while y >= 1 {
                    poplar_leaves_row(
                        p,
                        foliage_pos,
                        current_radius,
                        y,
                        double_trunk,
                        foliage_height_with_offset,
                        flip_rhombus_shape,
                        *side_hole_chance,
                    );
                    y -= 1;
                }
                poplar_replace_leaves_with_log(
                    p,
                    foliage_pos,
                    current_radius,
                    foliage_height_with_offset - 4,
                    double_trunk,
                    foliage_height_with_offset,
                    flip_rhombus_shape,
                );
                poplar_leaves_row(
                    p,
                    foliage_pos,
                    current_radius - 1,
                    0,
                    double_trunk,
                    foliage_height_with_offset,
                    flip_rhombus_shape,
                    *side_hole_chance,
                );
                poplar_leaves_row(
                    p,
                    foliage_pos,
                    (current_radius - 2).clamp(1, 2),
                    -1,
                    double_trunk,
                    foliage_height_with_offset,
                    flip_rhombus_shape,
                    *side_hole_chance,
                );
            }
            // `BushFoliagePlacer.createFoliage` (`BushFoliagePlacer`).
            FoliageKind::Bush { .. } => {
                let mut yo = offset;
                while yo >= offset - foliage_height {
                    let current_radius = leaf_radius + attachment.radius_offset - 1 - yo;
                    place_leaves_row(
                        p,
                        attachment.pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    yo -= 1;
                }
            }
            // `FancyFoliagePlacer.createFoliage` (`FancyFoliagePlacer`).
            FoliageKind::Fancy { .. } => {
                let mut yo = offset;
                while yo >= offset - foliage_height {
                    let current_radius = leaf_radius
                        + if yo != offset && yo != offset - foliage_height {
                            1
                        } else {
                            0
                        };
                    place_leaves_row(
                        p,
                        attachment.pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    yo -= 1;
                }
            }
            // `AcaciaFoliagePlacer.createFoliage` (`AcaciaFoliagePlacer`).
            FoliageKind::Acacia => {
                let double_trunk = attachment.double_trunk;
                let foliage_pos = attachment.pos.above(offset);
                place_leaves_row(
                    p,
                    foliage_pos,
                    leaf_radius + attachment.radius_offset,
                    -1 - foliage_height,
                    double_trunk,
                    self,
                );
                place_leaves_row(
                    p,
                    foliage_pos,
                    leaf_radius - 1,
                    -foliage_height,
                    double_trunk,
                    self,
                );
                place_leaves_row(
                    p,
                    foliage_pos,
                    leaf_radius + attachment.radius_offset - 1,
                    0,
                    double_trunk,
                    self,
                );
            }
            // `SpruceFoliagePlacer.createFoliage` (`SpruceFoliagePlacer`).
            FoliageKind::Spruce { .. } => {
                let foliage_pos = attachment.pos;
                let mut current_radius = p.random.next_int_bound(2);
                let mut max_radius = 1;
                let mut min_radius = 0;
                let mut yo = offset;
                while yo >= -foliage_height {
                    place_leaves_row(
                        p,
                        foliage_pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    if current_radius >= max_radius {
                        current_radius = min_radius;
                        min_radius = 1;
                        max_radius = (max_radius + 1).min(leaf_radius + attachment.radius_offset);
                    } else {
                        current_radius += 1;
                    }
                    yo -= 1;
                }
            }
            // `PineFoliagePlacer.createFoliage` (`PineFoliagePlacer`).
            FoliageKind::Pine { .. } => {
                let mut current_radius = 0;
                let mut yo = offset;
                while yo >= offset - foliage_height {
                    place_leaves_row(
                        p,
                        attachment.pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    if current_radius >= 1 && yo == offset - foliage_height + 1 {
                        current_radius -= 1;
                    } else if current_radius < leaf_radius + attachment.radius_offset {
                        current_radius += 1;
                    }
                    yo -= 1;
                }
            }
            // `MegaJungleFoliagePlacer.createFoliage` (`MegaJungleFoliagePlacer`).
            FoliageKind::MegaJungle { .. } => {
                let leaf_height = if attachment.double_trunk {
                    foliage_height
                } else {
                    1 + p.random.next_int_bound(2)
                };
                let mut yo = offset;
                while yo >= offset - leaf_height {
                    let current_radius = leaf_radius + attachment.radius_offset + 1 - yo;
                    place_leaves_row(
                        p,
                        attachment.pos,
                        current_radius,
                        yo,
                        attachment.double_trunk,
                        self,
                    );
                    yo -= 1;
                }
            }
            // `MegaPineFoliagePlacer.createFoliage` (`MegaPineFoliagePlacer`).
            FoliageKind::MegaPine { .. } => {
                let foliage_pos = attachment.pos;
                let mut prev_radius = 0;
                let mut yy = foliage_pos.y - foliage_height + offset;
                while yy <= foliage_pos.y + offset {
                    let yo = foliage_pos.y - yy;
                    let smooth_radius = leaf_radius
                        + attachment.radius_offset
                        + crate::mth::floor_f32(yo as f32 / foliage_height as f32 * 3.5);
                    let jagged_radius = if yo > 0 && smooth_radius == prev_radius && (yy & 1) == 0 {
                        smooth_radius + 1
                    } else {
                        smooth_radius
                    };
                    place_leaves_row(
                        p,
                        BlockPos::new(foliage_pos.x, yy, foliage_pos.z),
                        jagged_radius,
                        0,
                        attachment.double_trunk,
                        self,
                    );
                    prev_radius = smooth_radius;
                    yy += 1;
                }
            }
            // `DarkOakFoliagePlacer.createFoliage` (`DarkOakFoliagePlacer`).
            FoliageKind::DarkOak => {
                let pos = attachment.pos.above(offset);
                let double_trunk = attachment.double_trunk;
                if double_trunk {
                    place_leaves_row(p, pos, leaf_radius + 2, -1, double_trunk, self);
                    place_leaves_row(p, pos, leaf_radius + 3, 0, double_trunk, self);
                    place_leaves_row(p, pos, leaf_radius + 2, 1, double_trunk, self);
                    if p.random.next_boolean() {
                        place_leaves_row(p, pos, leaf_radius, 2, double_trunk, self);
                    }
                } else {
                    place_leaves_row(p, pos, leaf_radius + 2, -1, double_trunk, self);
                    place_leaves_row(p, pos, leaf_radius + 1, 0, double_trunk, self);
                }
            }
            // `RandomSpreadFoliagePlacer.createFoliage` (`RandomSpreadFoliagePlacer`).
            FoliageKind::RandomSpread {
                leaf_placement_attempts,
                ..
            } => {
                let origin = attachment.pos;
                for _ in 0..*leaf_placement_attempts {
                    let pos = origin.offset(
                        p.random.next_int_bound(leaf_radius)
                            - p.random.next_int_bound(leaf_radius),
                        p.random.next_int_bound(foliage_height)
                            - p.random.next_int_bound(foliage_height),
                        p.random.next_int_bound(leaf_radius)
                            - p.random.next_int_bound(leaf_radius),
                    );
                    try_place_leaf(p, pos);
                }
            }
            // `CherryFoliagePlacer.createFoliage` (`CherryFoliagePlacer`).
            FoliageKind::Cherry {
                hanging_leaves_chance,
                hanging_leaves_extension_chance,
                ..
            } => {
                let double_trunk = attachment.double_trunk;
                let foliage_pos = attachment.pos.above(offset);
                let current_radius = leaf_radius + attachment.radius_offset - 1;
                place_leaves_row(
                    p,
                    foliage_pos,
                    current_radius - 2,
                    foliage_height - 3,
                    double_trunk,
                    self,
                );
                place_leaves_row(
                    p,
                    foliage_pos,
                    current_radius - 1,
                    foliage_height - 4,
                    double_trunk,
                    self,
                );
                let mut y = foliage_height - 5;
                while y >= 0 {
                    place_leaves_row(p, foliage_pos, current_radius, y, double_trunk, self);
                    y -= 1;
                }
                place_leaves_row_with_hanging_leaves_below(
                    p,
                    foliage_pos,
                    current_radius,
                    -1,
                    double_trunk,
                    *hanging_leaves_chance,
                    *hanging_leaves_extension_chance,
                    self,
                );
                place_leaves_row_with_hanging_leaves_below(
                    p,
                    foliage_pos,
                    current_radius - 1,
                    -2,
                    double_trunk,
                    *hanging_leaves_chance,
                    *hanging_leaves_extension_chance,
                    self,
                );
            }
        }
    }

    /// `FoliagePlacer.shouldSkipLocationSigned` (`FoliagePlacer`).
    fn should_skip_location_signed(
        &self,
        random: &mut dyn Rng,
        dx: i32,
        y: i32,
        dz: i32,
        current_radius: i32,
        double_trunk: bool,
    ) -> bool {
        // `DarkOakFoliagePlacer.shouldSkipLocationSigned`
        // (`DarkOakFoliagePlacer`).
        if matches!(self.kind, FoliageKind::DarkOak)
            && !(y != 0
                || !double_trunk
                || (dx != -current_radius && dx < current_radius)
                || (dz != -current_radius && dz < current_radius))
        {
            return true;
        }
        let (min_dx, min_dz) = if double_trunk {
            ((dx.abs()).min((dx - 1).abs()), (dz.abs()).min((dz - 1).abs()))
        } else {
            (dx.abs(), dz.abs())
        };
        self.should_skip_location(random, min_dx, y, min_dz, current_radius, double_trunk)
    }

    /// `FoliagePlacer.shouldSkipLocation` for every concrete placer.
    fn should_skip_location(
        &self,
        random: &mut dyn Rng,
        dx: i32,
        y: i32,
        dz: i32,
        current_radius: i32,
        double_trunk: bool,
    ) -> bool {
        match &self.kind {
            // `PoplarFoliagePlacer` overrides the signed/unsigned skip check
            // with its own row routine (`PoplarFoliagePlacer`
            // throws), so it never reaches here.
            FoliageKind::Poplar { .. } => {
                panic!("poplar foliage uses poplar_leaves_row, not should_skip_location")
            }
            // `BlobFoliagePlacer.shouldSkipLocation` (`BlobFoliagePlacer`).
            FoliageKind::Blob { .. } => {
                dx == current_radius && dz == current_radius && (random.next_int_bound(2) == 0 || y == 0)
            }
            // `BushFoliagePlacer.shouldSkipLocation` (`BushFoliagePlacer`).
            FoliageKind::Bush { .. } => {
                dx == current_radius && dz == current_radius && random.next_int_bound(2) == 0
            }
            // `FancyFoliagePlacer.shouldSkipLocation` (`FancyFoliagePlacer`).
            FoliageKind::Fancy { .. } => {
                let dxf = dx as f32 + 0.5;
                let dzf = dz as f32 + 0.5;
                dxf * dxf + dzf * dzf > (current_radius * current_radius) as f32
            }
            // `AcaciaFoliagePlacer.shouldSkipLocation` (`AcaciaFoliagePlacer`).
            FoliageKind::Acacia => {
                if y == 0 {
                    (dx > 1 || dz > 1) && dx != 0 && dz != 0
                } else {
                    dx == current_radius && dz == current_radius && current_radius > 0
                }
            }
            // `SpruceFoliagePlacer.shouldSkipLocation` (`SpruceFoliagePlacer`).
            FoliageKind::Spruce { .. } => {
                dx == current_radius && dz == current_radius && current_radius > 0
            }
            // `PineFoliagePlacer.shouldSkipLocation` (`PineFoliagePlacer`).
            FoliageKind::Pine { .. } => {
                dx == current_radius && dz == current_radius && current_radius > 0
            }
            // `MegaJungleFoliagePlacer.shouldSkipLocation` (`MegaJungleFoliagePlacer`).
            FoliageKind::MegaJungle { .. } | FoliageKind::MegaPine { .. } => {
                if dx + dz >= 7 {
                    true
                } else {
                    dx * dx + dz * dz > current_radius * current_radius
                }
            }
            // `DarkOakFoliagePlacer.shouldSkipLocation` (`DarkOakFoliagePlacer`)
            // and `shouldSkipLocationSigned` (`DarkOakFoliagePlacer`).
            FoliageKind::DarkOak => {
                if y == -1 && !double_trunk {
                    dx == current_radius && dz == current_radius
                } else if y == 1 {
                    dx + dz > current_radius * 2 - 2
                } else {
                    false
                }
            }
            // `RandomSpreadFoliagePlacer.shouldSkipLocation` (`RandomSpreadFoliagePlacer`).
            FoliageKind::RandomSpread { .. } => false,
            // `CherryFoliagePlacer.shouldSkipLocation` (`CherryFoliagePlacer`).
            FoliageKind::Cherry {
                wide_bottom_layer_hole_chance,
                corner_hole_chance,
                ..
            } => {
                if y == -1
                    && (dx == current_radius || dz == current_radius)
                    && random.next_float() < *wide_bottom_layer_hole_chance
                {
                    return true;
                }
                let corner = dx == current_radius && dz == current_radius;
                let wide_layer = current_radius > 2;
                if wide_layer {
                    corner
                        || dx + dz > current_radius * 2 - 2
                            && random.next_float() < *corner_hole_chance
                } else {
                    corner && random.next_float() < *corner_hole_chance
                }
            }
        }
    }
}

/// `FoliagePlacer.placeLeavesRow` (`FoliagePlacer`).
fn place_leaves_row(
    p: &mut TreePlacement,
    origin: BlockPos,
    current_radius: i32,
    y: i32,
    double_trunk: bool,
    placer: &FoliagePlacer,
) {
    let offset = if double_trunk { 1 } else { 0 };
    for dx in -current_radius..=current_radius + offset {
        for dz in -current_radius..=current_radius + offset {
            if !placer.should_skip_location_signed(p.random, dx, y, dz, current_radius, double_trunk)
            {
                let pos = origin.offset(dx, y, dz);
                try_place_leaf(p, pos);
            }
        }
    }
}

/// `FoliagePlacer.placeLeavesRowWithHangingLeavesBelow`
/// (`FoliagePlacer`).
#[allow(clippy::too_many_arguments)]
fn place_leaves_row_with_hanging_leaves_below(
    p: &mut TreePlacement,
    origin: BlockPos,
    current_radius: i32,
    y: i32,
    double_trunk: bool,
    hanging_leaves_chance: f32,
    hanging_leaves_extension_chance: f32,
    placer: &FoliagePlacer,
) {
    place_leaves_row(p, origin, current_radius, y, double_trunk, placer);
    let offset = if double_trunk { 1 } else { 0 };
    let log_pos = origin.below(1);
    for along_edge in Direction::PLANE_HORIZONTAL {
        // `Direction.Plane.HORIZONTAL` has no `getClockWise` for the two
        // axis-aligned cases: vanilla `getClockWise` (NORTH->EAST,
        // EAST->SOUTH, SOUTH->WEST, WEST->NORTH).
        let to_edge = along_edge.get_clockwise();
        // `toEdge.getAxisDirection() == POSITIVE ? currentRadius + offset : currentRadius`
        // (`FoliagePlacer`).
        let offset_to_edge = if along_edge.get_clockwise().step() == (1, 0, 0)
            || along_edge.get_clockwise().step() == (0, 0, 1)
        {
            current_radius + offset
        } else {
            current_radius
        };
        let mut pos = origin.offset(0, y - 1, 0);
        pos = move_dir(pos, to_edge, offset_to_edge);
        pos = move_dir(pos, along_edge, -current_radius);
        let mut offset_along_edge = -current_radius;
        while offset_along_edge < current_radius + offset {
            let leaves_above = p.is_foliage_set(pos.above(1));
            if leaves_above && try_place_extension(p, hanging_leaves_chance, log_pos, pos) {
                let below = pos.below(1);
                try_place_extension(p, hanging_leaves_extension_chance, log_pos, below);
            }
            offset_along_edge += 1;
            pos = pos.relative(along_edge);
        }
    }
}

/// `Vec3i.relative_n(dir, n)` (`Vec3i`).
fn move_dir(pos: BlockPos, dir: Direction, n: i32) -> BlockPos {
    let (dx, dy, dz) = dir.step();
    pos.offset(dx * n, dy * n, dz * n)
}

/// `FoliagePlacer.tryPlaceExtension` (`FoliagePlacer`).
fn try_place_extension(
    p: &mut TreePlacement,
    chance: f32,
    log_pos: BlockPos,
    pos: BlockPos,
) -> bool {
    let distance = (pos.x - log_pos.x).abs() + (pos.y - log_pos.y).abs() + (pos.z - log_pos.z).abs();
    if distance >= 7 {
        return false;
    }
    if p.random.next_float() > chance {
        return false;
    }
    try_place_leaf(p, pos)
}

/// `FoliagePlacer.tryPlaceLeaf` (`FoliagePlacer`).
pub fn try_place_leaf(p: &mut TreePlacement, pos: BlockPos) -> bool {
    let state = p.level.get_block_state(pos);
    let is_persistent = state.property("persistent") == Some("true");
    if is_persistent || !valid_tree_pos(p.level, pos) {
        return false;
    }
    let mut foliage_state: BlockState = p.config.foliage_provider.get_state(p.level, p.random, pos);
    if foliage_state.property("waterlogged").is_some() {
        // `level.isFluidAtPosition(pos, fluidState -> fluidState.isSourceOfType(Fluids.WATER))`
        let waterlogged = p.level.get_fluid_state(pos).is_water()
            && state.physics().fluid_source;
        foliage_state = crate::feature::blocks::set_prop(
            foliage_state,
            "waterlogged",
            if waterlogged { "true" } else { "false" },
        );
    }
    p.set_foliage(pos, foliage_state);
    true
}

/// `PoplarFoliagePlacer.placeLeavesRow`
/// (`PoplarFoliagePlacer`).
#[allow(clippy::too_many_arguments)]
fn poplar_leaves_row(
    p: &mut TreePlacement,
    origin: BlockPos,
    current_radius: i32,
    y: i32,
    double_trunk: bool,
    foliage_height: i32,
    flip_rhombus_shape: bool,
    side_hole_chance: f32,
) {
    let offset = if double_trunk { 1 } else { 0 };
    for dx in -current_radius..=current_radius + offset {
        for dz in -current_radius..=current_radius + offset {
            if !poplar_should_skip_location(
                p.random,
                dx,
                y,
                dz,
                current_radius,
                foliage_height,
                flip_rhombus_shape,
                side_hole_chance,
            ) {
                try_place_leaf(p, origin.offset(dx, y, dz));
            }
        }
    }
}

/// `PoplarFoliagePlacer.shouldSkipLocation`
/// (`PoplarFoliagePlacer`).
#[allow(clippy::too_many_arguments)]
fn poplar_should_skip_location(
    random: &mut dyn Rng,
    dx: i32,
    y: i32,
    dz: i32,
    current_radius: i32,
    foliage_height: i32,
    flip_rhombus_shape: bool,
    side_hole_chance: f32,
) -> bool {
    let partial = poplar_row_is_partial(foliage_height, y);
    let corner_cut = poplar_corner_blocks_to_cut(dx, dz, current_radius, partial, flip_rhombus_shape);
    let abs_dx = dx.abs();
    let abs_dz = dz.abs();
    let is_edge = abs_dx == current_radius || abs_dz == current_radius;
    if partial && is_edge {
        return true;
    }
    // `random.nextFloat() <= this.sideHoleChance` is drawn on every cell.
    let additional = if random.next_float() <= side_hole_chance { 1 } else { 0 };
    abs_dx + abs_dz > current_radius * 2 - (corner_cut + additional)
}

/// `getCornerBlocksToCutForRhombusShape`
/// (`PoplarFoliagePlacer`).
fn poplar_corner_blocks_to_cut(
    dx: i32,
    dz: i32,
    current_radius: i32,
    partial: bool,
    flip_rhombus_shape: bool,
) -> i32 {
    let small_corner = if flip_rhombus_shape {
        dx > 0 && dz > 0 || dz < 0 && dx < 0
    } else {
        dx > 0 && dz < 0 || dz > 0 && dx < 0
    };
    if small_corner {
        current_radius - 1
    } else if partial {
        current_radius + 1
    } else {
        current_radius
    }
}

/// `shouldRowBePartialRhombusShape` (`PoplarFoliagePlacer`).
fn poplar_row_is_partial(foliage_height: i32, y: i32) -> bool {
    foliage_height - 1 == y || foliage_height - 2 == y
}

/// `PoplarFoliagePlacer.replaceLeavesWithLog`
/// (`PoplarFoliagePlacer`).
#[allow(clippy::too_many_arguments)]
fn poplar_replace_leaves_with_log(
    p: &mut TreePlacement,
    origin: BlockPos,
    current_radius: i32,
    y: i32,
    double_trunk: bool,
    foliage_height: i32,
    flip_rhombus_shape: bool,
) {
    let offset = if double_trunk { 1 } else { 0 };
    for dx in -current_radius..=current_radius + offset {
        for dz in -current_radius..=current_radius + offset {
            let abs_dz = dz.abs();
            let abs_dx = dx.abs();
            let corner_cut = poplar_corner_blocks_to_cut(
                dx,
                dz,
                current_radius,
                poplar_row_is_partial(foliage_height, y),
                flip_rhombus_shape,
            );
            let within = abs_dx + abs_dz <= current_radius * 2 - (corner_cut + 2);
            // One of the two arms: along x, or along z.
            let on_arm = (abs_dz == 0 && current_radius - abs_dx >= 4)
                || (abs_dx == 0 && current_radius - abs_dz >= 4);
            if within && on_arm {
                let pos = origin.offset(dx, y, dz);
                let axis = if abs_dz == 0 { crate::feature::Axis::X } else { crate::feature::Axis::Z };
                poplar_try_place_log(p, pos, axis);
            }
        }
    }
}

/// `PoplarFoliagePlacer.tryPlaceLog` (`PoplarFoliagePlacer`):
/// replace a leaf that is exactly the foliage provider's state with a sideways
/// log of the trunk provider.
fn poplar_try_place_log(p: &mut TreePlacement, pos: BlockPos, axis: crate::feature::Axis) {
    let current = p.level.get_block_state(pos);
    let leaf =
        p.config
            .foliage_provider
            .get_state(p.level, p.random, pos);
    if current != leaf {
        return;
    }
    let log = p.config.trunk_provider.get_state(p.level, p.random, pos);
    let log = crate::feature::blocks::set_prop(log, "axis", axis.name());
    p.set_foliage(pos, log);
}
