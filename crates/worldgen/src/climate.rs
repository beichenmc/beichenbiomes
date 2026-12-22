//! `Climate` (`Climate`).
//!
//! `ParameterList` search uses the RTree with vanilla's strict-`<` tie-break
//! and `lastResult` warm-start (`Climate`, `RTree.search`).

use std::cell::Cell;
use std::cmp::Ordering;
use std::sync::Arc;

use serde_json::Value;

use crate::density::{DensityFunction, FunctionContext};
use crate::mth;
use crate::random_state::NoiseRouter;

/// `Climate.QUANTIZATION_FACTOR` (`Climate`).
const QUANTIZATION_FACTOR: f32 = 10000.0;
/// `Climate.PARAMETER_COUNT` (`Climate`).
const PARAMETER_COUNT: usize = 7;
/// `ParameterList(values)` default `childrenPerNode` (`Climate`, 26.3: `this(values, 19)`).
const CHILDREN_PER_NODE: usize = 19;

/// `Climate.quantizeCoord` (`Climate`): `(long)(coord * 10000.0F)`.
#[inline]
pub fn quantize_coord(coord: f32) -> i64 {
    (coord * QUANTIZATION_FACTOR) as i64
}

/// `Climate.unquantizeCoord` (`Climate`).
#[inline]
pub fn unquantize_coord(coord: i64) -> f32 {
    coord as f32 / QUANTIZATION_FACTOR
}

/// `Mth.square(long)` (`Mth`).
#[inline]
fn square_i64(x: i64) -> i64 {
    x.wrapping_mul(x)
}

/// `Math.abs(long)` including `Long.MIN_VALUE` wrapping (`Climate`).
#[inline]
fn java_abs_i64(x: i64) -> i64 {
    x.wrapping_abs()
}

/// `Climate.Parameter` (`Climate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parameter {
    pub min: i64,
    pub max: i64,
}

impl Parameter {
    pub fn point(v: f32) -> Self {
        Self::span(v, v)
    }

    pub fn span(min: f32, max: f32) -> Self {
        debug_assert!(min <= max, "min > max: {min} {max}");
        Self {
            min: quantize_coord(min),
            max: quantize_coord(max),
        }
    }

    /// `Parameter.span(Parameter, Parameter)` (`Climate`).
    pub fn span_params(min: Parameter, max: Parameter) -> Self {
        Self {
            min: min.min,
            max: max.max,
        }
    }

    /// `Parameter.distance(long)` (`Climate`, 26.4 half-open upper bound `[min, max)`).
    #[inline]
    pub fn distance_to(self, target: i64) -> i64 {
        let above = target.wrapping_sub(self.max).wrapping_add(1);
        let below = self.min.wrapping_sub(target);
        if above > 0 {
            above
        } else if below > 0 {
            below
        } else {
            0
        }
    }

    /// `Parameter.span(Parameter)` including null (`Climate`).
    fn span_or(self, other: Option<Parameter>) -> Self {
        match other {
            None => self,
            Some(o) => Self {
                min: self.min.min(o.min),
                max: self.max.max(o.max),
            },
        }
    }

    /// `Climate.Parameter.CODEC` (`Climate`) and its interval
    /// decoder (`ExtraCodecs`): a point, an exact `[min, max]`
    /// pair, or `{min, max}`, with both coordinates in `[-2, 2]`.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        fn coordinate(v: &Value) -> Result<f32, String> {
            let n = v
                .as_f64()
                .ok_or_else(|| format!("Climate.Parameter: expected a number, got {v}"))?
                as f32;
            if !n.is_finite() || !(-2.0..=2.0).contains(&n) {
                return Err(format!(
                    "Climate.Parameter: coordinate {n} is outside [-2, 2]"
                ));
            }
            Ok(n)
        }

        if v.is_number() {
            return Ok(Self::point(coordinate(v)?));
        }
        if let Some(a) = v.as_array() {
            if a.len() != 2 {
                return Err(format!(
                    "Climate.Parameter: expected [min, max] with exactly two numbers, got {v}"
                ));
            }
            let min = coordinate(&a[0])?;
            let max = coordinate(&a[1])?;
            if min > max {
                return Err(format!("Climate.Parameter: min > max ({min} > {max})"));
            }
            return Ok(Self::span(min, max));
        }
        if v.is_object() {
            let min = coordinate(&v["min"]).map_err(|why| format!("min: {why}"))?;
            let max = coordinate(&v["max"]).map_err(|why| format!("max: {why}"))?;
            if min > max {
                return Err(format!("Climate.Parameter: min > max ({min} > {max})"));
            }
            return Ok(Self::span(min, max));
        }
        Err(format!(
            "Climate.Parameter: expected a number, [min, max] or {{min, max}}, got {v}"
        ))
    }
}

/// `Climate.ParameterPoint` (`Climate`).
#[derive(Clone, Copy, Debug)]
pub struct ParameterPoint {
    pub temperature: Parameter,
    pub humidity: Parameter,
    pub continentalness: Parameter,
    pub erosion: Parameter,
    pub depth: Parameter,
    pub weirdness: Parameter,
    pub offset: i64,
}

impl ParameterPoint {
    pub fn new(
        temperature: Parameter,
        humidity: Parameter,
        continentalness: Parameter,
        erosion: Parameter,
        depth: Parameter,
        weirdness: Parameter,
        offset: i64,
    ) -> Self {
        Self {
            temperature,
            humidity,
            continentalness,
            erosion,
            depth,
            weirdness,
            offset,
        }
    }

    /// `Climate.parameters(Parameter..., float)` (`Climate`).
    pub fn parameters(
        temperature: Parameter,
        humidity: Parameter,
        continentalness: Parameter,
        erosion: Parameter,
        depth: Parameter,
        weirdness: Parameter,
        offset: f32,
    ) -> Self {
        Self::new(
            temperature,
            humidity,
            continentalness,
            erosion,
            depth,
            weirdness,
            quantize_coord(offset),
        )
    }

    /// `Climate.parameters(float...)` (`Climate`).
    pub fn parameters_f(
        temperature: f32,
        humidity: f32,
        continentalness: f32,
        erosion: f32,
        depth: f32,
        weirdness: f32,
        offset: f32,
    ) -> Self {
        Self::parameters(
            Parameter::point(temperature),
            Parameter::point(humidity),
            Parameter::point(continentalness),
            Parameter::point(erosion),
            Parameter::point(depth),
            Parameter::point(weirdness),
            offset,
        )
    }

    /// `ParameterPoint.fitness` (`Climate`).
    pub fn fitness(self, target: TargetPoint) -> i64 {
        square_i64(self.temperature.distance_to(target.temperature))
            .wrapping_add(square_i64(self.humidity.distance_to(target.humidity)))
            .wrapping_add(square_i64(
                self.continentalness.distance_to(target.continentalness),
            ))
            .wrapping_add(square_i64(self.erosion.distance_to(target.erosion)))
            .wrapping_add(square_i64(self.depth.distance_to(target.depth)))
            .wrapping_add(square_i64(self.weirdness.distance_to(target.weirdness)))
            .wrapping_add(square_i64(self.offset))
    }

    /// `ParameterPoint.parameterSpace` (`Climate`).
    fn parameter_space(self) -> [Parameter; PARAMETER_COUNT] {
        [
            self.temperature,
            self.humidity,
            self.continentalness,
            self.erosion,
            self.depth,
            self.weirdness,
            Parameter {
                min: self.offset,
                max: self.offset,
            },
        ]
    }

    /// `Climate.ParameterPoint.CODEC` (`Climate`): all six
    /// parameters are required and `offset` is a number in `[0, 1]`.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        fn parameter(v: &Value, field: &str) -> Result<Parameter, String> {
            Parameter::from_json(&v[field]).map_err(|why| format!("parameters.{field}: {why}"))
        }

        let offset = v["offset"]
            .as_f64()
            .ok_or_else(|| "parameters.offset: expected a number".to_string())?
            as f32;
        if !offset.is_finite() || !(0.0..=1.0).contains(&offset) {
            return Err(format!("parameters.offset: {offset} is outside [0, 1]"));
        }
        Ok(Self::parameters(
            parameter(v, "temperature")?,
            parameter(v, "humidity")?,
            parameter(v, "continentalness")?,
            parameter(v, "erosion")?,
            parameter(v, "depth")?,
            parameter(v, "weirdness")?,
            offset,
        ))
    }

    /// One `spawn_target` entry (`SpawnTargetPoint`): a map from a
    /// density-function id to its interval. The `minecraft:overworld/*` ids
    /// name the six `Climate.Sampler` inputs (`NoiseRouter`:
    /// `vegetation` is humidity, `ridges` is weirdness), and the
    /// `minecraft:overworld_large_biomes/*` variants map to the same axes by
    /// their last path segment. Unlisted axes take the codec range `[-2, 2]`
    /// (`Climate`). Vanilla ignores unlisted axes; this matches it
    /// only while those samples stay inside `[-2, 2]` [INFERENCE].
    ///
    /// `SpawnTargetPoint.CODEC` is
    /// `Codec.unboundedMap(DensityFunction.REFERENCE_CODEC,
    /// Climate.Parameter.CODEC)` (`SpawnTargetPoint`):
    /// `known_density` resolves the `minecraft:worldgen/density_function`
    /// references (`DensityFunction`) and every value decodes as a
    /// `Climate.Parameter`. `spawn_target` is a required
    /// `NoiseGeneratorSettings` field (`NoiseGeneratorSettings`), so
    /// a malformed entry is a datapack load error naming the document and
    /// field — not a panic on the boot path (`Server::new` →
    /// `set_initial_spawn` → `RandomState::spawn_target`). A registered
    /// function outside the six sampler axes is kept out of the fitness (the
    /// port's spawn finder models only those six); vanilla samples it
    /// (`SpawnTargetPoint.sampleFitness`, `SpawnTargetPoint`), so
    /// rejecting the document would reject what vanilla accepts.
    pub fn try_from_spawn_target_json(
        v: &Value,
        known_density: &dyn Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let entries = v
            .as_object()
            .ok_or_else(|| format!("entry is not an object: {v}"))?;
        let mut axes = [Parameter::span(-2.0, 2.0); 6];
        for (key, interval) in entries {
            let interval = Parameter::from_json(interval).map_err(|why| format!("{key}: {why}"))?;
            let id = if key.contains(':') {
                key.clone()
            } else {
                format!("minecraft:{key}")
            };
            if !known_density(&id) {
                return Err(format!("unknown density function {key}: {v}"));
            }
            let axis = match id.rsplit('/').next().unwrap_or(id.as_str()) {
                "temperature" => Some(0),
                "vegetation" => Some(1),
                "continents" => Some(2),
                "erosion" => Some(3),
                "depth" => Some(4),
                "ridges" => Some(5),
                _ => None,
            };
            if let Some(axis) = axis {
                axes[axis] = interval;
            }
        }
        Ok(Self::parameters(
            axes[0], axes[1], axes[2], axes[3], axes[4], axes[5], 0.0,
        ))
    }

    /// Every entry of a `spawn_target` list (`NoiseGeneratorSettings`
    /// `SpawnTargetPoint.CODEC.listOf()`), in document order.
    pub fn try_from_spawn_target_list_json(
        v: &Value,
        known_density: &dyn Fn(&str) -> bool,
    ) -> Result<Vec<Self>, String> {
        let points = v
            .as_array()
            .ok_or_else(|| format!("expected an array of entries, got {v}"))?;
        points
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                Self::try_from_spawn_target_json(entry, known_density)
                    .map_err(|why| format!("[{i}]: {why}"))
            })
            .collect()
    }
}

/// `Climate.TargetPoint` (`Climate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetPoint {
    pub temperature: i64,
    pub humidity: i64,
    pub continentalness: i64,
    pub erosion: i64,
    pub depth: i64,
    pub weirdness: i64,
}

impl TargetPoint {
    /// `Climate.target` (`Climate`).
    pub fn target(
        temperature: f32,
        humidity: f32,
        continentalness: f32,
        erosion: f32,
        depth: f32,
        weirdness: f32,
    ) -> Self {
        Self {
            temperature: quantize_coord(temperature),
            humidity: quantize_coord(humidity),
            continentalness: quantize_coord(continentalness),
            erosion: quantize_coord(erosion),
            depth: quantize_coord(depth),
            weirdness: quantize_coord(weirdness),
        }
    }

    /// `TargetPoint.toParameterArray` (`Climate`).
    fn to_parameter_array(self) -> [i64; PARAMETER_COUNT] {
        [
            self.temperature,
            self.humidity,
            self.continentalness,
            self.erosion,
            self.depth,
            self.weirdness,
            0,
        ]
    }
}

/// Merged 6-channel CSE-compiled climate graph (`T, H, C, E, depth_yinv, W`) so
/// `PaletteSampler::new` evaluates `shift_x`, `shift_z`, `continents`, `erosion`,
/// and `ridges` ONCE across all six climate channels instead of redundantly per field.
#[derive(Clone, Debug)]
pub(crate) struct ClimateBatch16 {
    pub(crate) df: DensityFunction,
    pub(crate) roots: [u32; 6],
    /// When `depth` is `Add(Gradient(Y), y_inv)` (standard Overworld), stores the Y gradient
    /// parameters `(tiling, from_c, to_c, from_v, to_v, grad_is_left)`. `None` when `depth`
    /// itself is Y-independent (e.g. Nether).
    pub(crate) depth_grad: Option<(crate::density::TilingMode, i32, i32, f32, f32, bool)>,
}

/// `Climate.Sampler` (`Climate`).
#[derive(Clone, Debug)]
pub struct Sampler {
    pub temperature: DensityFunction,
    pub humidity: DensityFunction,
    pub continentalness: DensityFunction,
    pub erosion: DensityFunction,
    pub depth: DensityFunction,
    pub weirdness: DensityFunction,
    pub(crate) batch16: Option<(Arc<ClimateBatch16>, [usize; 6])>,
}

impl Sampler {
    #[inline(always)]
    pub(crate) fn field_ptrs(&self) -> [usize; 6] {
        [
            self.temperature.nodes_ptr(),
            self.humidity.nodes_ptr(),
            self.continentalness.nodes_ptr(),
            self.erosion.nodes_ptr(),
            self.depth.nodes_ptr(),
            self.weirdness.nodes_ptr(),
        ]
    }

    #[inline(always)]
    pub(crate) fn valid_batch16(&self) -> Option<&ClimateBatch16> {
        let (batch, ptrs) = self.batch16.as_ref()?;
        (*ptrs == self.field_ptrs()).then_some(batch.as_ref())
    }

    /// `RandomState` constructor (`RandomState`): humidity =
    /// vegetation, weirdness = ridges.
    pub fn from_router(router: &NoiseRouter) -> Self {
        let temperature = router.fields["temperature"].clone();
        let humidity = router.fields["vegetation"].clone();
        let continentalness = router.fields["continents"].clone();
        let erosion = router.fields["erosion"].clone();
        let depth = router.fields["depth"].clone();
        let weirdness = router.fields["ridges"].clone();
        let ptrs = [
            temperature.nodes_ptr(),
            humidity.nodes_ptr(),
            continentalness.nodes_ptr(),
            erosion.nodes_ptr(),
            depth.nodes_ptr(),
            weirdness.nodes_ptr(),
        ];
        Self {
            temperature,
            humidity,
            continentalness,
            erosion,
            depth,
            weirdness,
            batch16: router.climate_batch16.clone().map(|b| (b, ptrs)),
        }
    }

    /// `Sampler.sample` (`Climate`). Quart → block via `<< 2`.
    pub fn sample(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> TargetPoint {
        let block_x = quart_x << 2;
        let block_y = quart_y << 2;
        let block_z = quart_z << 2;
        let ctx = FunctionContext::new(block_x, block_y, block_z);
        TargetPoint::target(
            self.temperature.compute(ctx) as f32,
            self.humidity.compute(ctx) as f32,
            self.continentalness.compute(ctx) as f32,
            self.erosion.compute(ctx) as f32,
            self.depth.compute(ctx) as f32,
            self.weirdness.compute(ctx) as f32,
        )
    }

    /// Batched [`Self::sample`] over exactly 16 `(quart_x, quart_z)` probes
    /// sharing one `quart_y` (one quart row segment of
    /// `find_biome_horizontal`): every field first tries the existing
    /// 16-wide `try_eval_batch16` (the `PaletteSampler` fast path), and if
    /// the batch evaluator declines any field graph the whole segment
    /// falls back to direct scalar [`Self::sample`] per probe — the exact
    /// arithmetic the scalar path uses, with no cached/alternative
    /// evaluator state. Callers route short segments through the scalar
    /// path instead of padding lanes.
    pub fn sample_segment(
        &self,
        quart_y: i32,
        probes: &[(i32, i32)],
        out: &mut [TargetPoint],
    ) {
        debug_assert_eq!(out.len(), probes.len());
        if probes.len() != 16 {
            for (lane, &(quart_x, quart_z)) in probes.iter().enumerate() {
                out[lane] = self.sample(quart_x, quart_y, quart_z);
            }
            return;
        }
        let block_y = quart_y << 2;
        let mut xs = [0i32; 16];
        let mut zs = [0i32; 16];
        for (lane, &(quart_x, quart_z)) in probes.iter().enumerate() {
            xs[lane] = quart_x << 2;
            zs[lane] = quart_z << 2;
        }
        // Merged 6-channel CSE fast path: evaluates shared `shift_x`, `shift_z`,
        // `continents`, `erosion`, and `ridges` ONCE across all six climate channels
        // (7 16-wide noises instead of 20). Bit-identical to per-field evaluation.
        if let Some(batch) = self.valid_batch16() {
            let mut out6 = [[0.0f32; 16]; 6];
            if batch.df.try_eval_nodes_batch16(&batch.roots, &xs, block_y, &zs, &mut out6) {
                let depth_grad = batch.depth_grad.map(|(tiling, from_c, to_c, from_v, to_v, grad_is_left)| {
                    let g = crate::density::gradient_at(
                        crate::density::Axis::Y,
                        tiling,
                        from_c,
                        to_c,
                        from_v,
                        to_v,
                        FunctionContext::new(0, block_y, 0),
                    );
                    (g, grad_is_left)
                });
                for (lane, target) in out.iter_mut().enumerate() {
                    let depth = match depth_grad {
                        None => out6[4][lane],
                        Some((g, true)) => g + out6[4][lane],
                        Some((g, false)) => out6[4][lane] + g,
                    };
                    *target = TargetPoint::target(
                        out6[0][lane],
                        out6[1][lane],
                        out6[2][lane],
                        out6[3][lane],
                        depth,
                        out6[5][lane],
                    );
                }
                return;
            }
        }
        let fields = [
            &self.temperature,
            &self.humidity,
            &self.continentalness,
            &self.erosion,
            &self.depth,
            &self.weirdness,
        ];
        let mut columns = [[0.0f32; 16]; 6];
        let batched = fields.iter().enumerate().all(|(field, function)| {
            function.try_eval_batch16(&xs, block_y, &zs, &mut columns[field])
        });
        if !batched {
            for (lane, &(quart_x, quart_z)) in probes.iter().enumerate() {
                out[lane] = self.sample(quart_x, quart_y, quart_z);
            }
            return;
        }
        for (lane, target) in out.iter_mut().enumerate() {
            *target = TargetPoint::target(
                columns[0][lane],
                columns[1][lane],
                columns[2][lane],
                columns[3][lane],
                columns[4][lane],
                columns[5][lane],
            );
        }
    }
}

/// The six bounded quart-density buffers of `MultiNoiseBiomeSource.createResolverForChunk`
/// (`MultiNoiseBiomeSource`).
/// Fill in `DensityVolume`'s Z/X/Y order, then retain the original biome
/// lookup order. Point arithmetic stays unchanged for region-byte identity.
enum ClimateFieldBuf {
    /// Y-independent 2D field: 16 `(z, x)` quart columns, zero heap allocation.
    Flat2d([f32; 16]),
    /// Zero-allocation Y-gradient + 2D offset (`depth = grad(y) + offset(col)`).
    GradPlusFlat2d {
        offset: [f32; 16],
        grads: [f32; 96],
        grad_is_left: bool,
    },
    /// Full 3D field: `16 * height` in `((z * 4 + x) * height + y)` order.
    Volume3d(Vec<f32>),
}

impl ClimateFieldBuf {
    #[inline(always)]
    fn get(&self, col: usize, y_off: usize, height: usize) -> f32 {
        match self {
            ClimateFieldBuf::Flat2d(arr) => arr[col],
            ClimateFieldBuf::GradPlusFlat2d { offset, grads, grad_is_left } => {
                if *grad_is_left {
                    grads[y_off] + offset[col]
                } else {
                    offset[col] + grads[y_off]
                }
            }
            ClimateFieldBuf::Volume3d(vec) => vec[col * height + y_off],
        }
    }
}

pub(crate) struct PaletteSampler {
    fields: [ClimateFieldBuf; 6],
    min: (i32, i32, i32),
    height: usize,
}

impl PaletteSampler {
    /// `MultiNoiseBiomeSource.createResolverForChunk`
    /// (`MultiNoiseBiomeSource`):
    /// six quart buffers; Y-independent 2D fields sample only the 16 `(x, z)` columns.
    pub(crate) fn new(sampler: &Sampler, min: (i32, i32, i32), height: usize) -> Self {
        let mut xs = [0i32; 16];
        let mut zs = [0i32; 16];
        let mut col = 0usize;
        for z in 0..4 {
            let bz = (min.2 + z) << 2;
            for x in 0..4 {
                xs[col] = (min.0 + x) << 2;
                zs[col] = bz;
                col += 1;
            }
        }
        let y0 = min.1 << 2;
        // Merged 6-channel CSE fast path: evaluates shared `shift_x`, `shift_z`, `continents`,
        // `erosion`, and `ridges` ONCE across all six climate channels (7 16-wide noises vs 20)
        // with zero heap allocation for standard `height <= 96` Overworld/Nether chunks.
        if let Some(batch) = sampler.valid_batch16() {
            let mut out6 = [[0.0f32; 16]; 6];
            if batch.df.try_eval_nodes_batch16(&batch.roots, &xs, y0, &zs, &mut out6) {
                let depth_buf = match batch.depth_grad {
                    None => ClimateFieldBuf::Flat2d(out6[4]),
                    Some((tiling, from_c, to_c, from_v, to_v, grad_is_left)) if height <= 96 => {
                        let mut grads = [0.0f32; 96];
                        for y in 0..height {
                            grads[y] = crate::density::gradient_at(
                                crate::density::Axis::Y,
                                tiling,
                                from_c,
                                to_c,
                                from_v,
                                to_v,
                                FunctionContext::new(0, (min.1 + y as i32) << 2, 0),
                            );
                        }
                        ClimateFieldBuf::GradPlusFlat2d {
                            offset: out6[4],
                            grads,
                            grad_is_left,
                        }
                    }
                    Some((tiling, from_c, to_c, from_v, to_v, grad_is_left)) => {
                        let mut grads = Vec::with_capacity(height);
                        for y in 0..height {
                            grads.push(crate::density::gradient_at(
                                crate::density::Axis::Y,
                                tiling,
                                from_c,
                                to_c,
                                from_v,
                                to_v,
                                FunctionContext::new(0, (min.1 + y as i32) << 2, 0),
                            ));
                        }
                        let mut values = Vec::with_capacity(16 * height);
                        if grad_is_left {
                            for &off in &out6[4] {
                                for &g in &grads {
                                    values.push(g + off);
                                }
                            }
                        } else {
                            for &off in &out6[4] {
                                for &g in &grads {
                                    values.push(off + g);
                                }
                            }
                        }
                        ClimateFieldBuf::Volume3d(values)
                    }
                };
                return Self {
                    fields: [
                        ClimateFieldBuf::Flat2d(out6[0]),
                        ClimateFieldBuf::Flat2d(out6[1]),
                        ClimateFieldBuf::Flat2d(out6[2]),
                        ClimateFieldBuf::Flat2d(out6[3]),
                        depth_buf,
                        ClimateFieldBuf::Flat2d(out6[5]),
                    ],
                    min,
                    height,
                };
            }
        }
        let fields = [
            &sampler.temperature,
            &sampler.humidity,
            &sampler.continentalness,
            &sampler.erosion,
            &sampler.depth,
            &sampler.weirdness,
        ]
        .map(|field| {
            if field.is_y_independent() {
                let mut arr = [0.0f32; 16];
                if field.try_eval_batch16(&xs, y0, &zs, &mut arr) {
                    return ClimateFieldBuf::Flat2d(arr);
                }
                let mut density =
                    crate::density_sampler::PointDensitySampler::for_quart_columns(field.clone());
                for c in 0..16 {
                    arr[c] = density.sample(FunctionContext::new(xs[c], y0, zs[c]));
                }
                ClimateFieldBuf::Flat2d(arr)
            } else {
                // Fast path for `depth = Add(Gradient(Y), y_inv)` (`EG7`): evaluate
                // the Y-independent offset in one 16-wide SIMD pass and add the 1D
                // Y gradient across `height` rows.
                if let Some((tiling, from_c, to_c, from_v, to_v, y_inv, grad_is_left)) =
                    field.match_y_gradient_plus_yinv()
                {
                    let mut off16 = [0.0f32; 16];
                    if field.try_eval_node_batch16(y_inv, &xs, y0, &zs, &mut off16) {
                        let mut grads = Vec::with_capacity(height);
                        for y in 0..height {
                            grads.push(crate::density::gradient_at(
                                crate::density::Axis::Y,
                                tiling,
                                from_c,
                                to_c,
                                from_v,
                                to_v,
                                FunctionContext::new(0, (min.1 + y as i32) << 2, 0),
                            ));
                        }
                        let mut values = Vec::with_capacity(16 * height);
                        if grad_is_left {
                            for &off in &off16 {
                                for &g in &grads {
                                    values.push(g + off);
                                }
                            }
                        } else {
                            for &off in &off16 {
                                for &g in &grads {
                                    values.push(off + g);
                                }
                            }
                        }
                        return ClimateFieldBuf::Volume3d(values);
                    }
                }
                let mut density =
                    crate::density_sampler::PointDensitySampler::for_quart_columns(field.clone());
                let mut values = Vec::with_capacity(16 * height);
                for c in 0..16 {
                    let bx = xs[c];
                    let bz = zs[c];
                    for y in 0..height {
                        values.push(density.sample(FunctionContext::new(
                            bx,
                            (min.1 + y as i32) << 2,
                            bz,
                        )));
                    }
                }
                ClimateFieldBuf::Volume3d(values)
            }
        });
        Self {
            fields,
            min,
            height,
        }
    }

    /// `MultiNoiseBiomeSource.createResolverForChunk`'s returned resolver
    /// (`MultiNoiseBiomeSource`).
    #[inline]
    pub(crate) fn sample(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> TargetPoint {
        let col = ((quart_z - self.min.2) * 4 + quart_x - self.min.0) as usize;
        let y_off = (quart_y - self.min.1) as usize;
        let h = self.height;
        TargetPoint::target(
            self.fields[0].get(col, y_off, h),
            self.fields[1].get(col, y_off, h),
            self.fields[2].get(col, y_off, h),
            self.fields[3].get(col, y_off, h),
            self.fields[4].get(col, y_off, h),
            self.fields[5].get(col, y_off, h),
        )
    }
}

/// `Sampler.findSpawnPosition` (`Climate`) →
/// `Climate.findSpawnPosition` → `Climate.SpawnFinder`
/// : the block `(x, z)` (y is always 0) whose climate best fits
/// `targets`, biased towards the world origin. An empty target list is
/// `BlockPos.ZERO`.
///
/// `MinecraftServer.setInitialSpawn` takes the chunk of this position as the
/// first spawn chunk of a new world (`MinecraftServer`).
pub fn find_spawn_position(targets: &[ParameterPoint], sampler: &Sampler) -> (i32, i32) {
    if targets.is_empty() {
        return (0, 0);
    }
    let mut best = spawn_position_and_fitness(targets, sampler, 0, 0);
    spawn_radial_search(&mut best, targets, sampler, 2048.0, 512.0);
    spawn_radial_search(&mut best, targets, sampler, 512.0, 32.0);
    (best.0, best.1)
}

/// `SpawnFinder.radialSearch` (`Climate`). `angle` and `radius`
/// are Java `float`s; `Math.sin`/`Math.cos` take the widened `double`, and the
/// `(int)` cast truncates towards zero like `as i32`.
fn spawn_radial_search(
    best: &mut (i32, i32, i64),
    targets: &[ParameterPoint],
    sampler: &Sampler,
    max_radius: f32,
    radius_increment: f32,
) {
    let mut angle: f32 = 0.0;
    let mut radius: f32 = radius_increment;
    let (origin_x, origin_z) = (best.0, best.1);
    while radius <= max_radius {
        let x = origin_x.wrapping_add(((angle as f64).sin() * radius as f64) as i32);
        let z = origin_z.wrapping_add(((angle as f64).cos() * radius as f64) as i32);
        let candidate = spawn_position_and_fitness(targets, sampler, x, z);
        if candidate.2 < best.2 {
            *best = candidate;
        }
        angle += radius_increment / radius;
        if angle as f64 > std::f64::consts::TAU {
            angle = 0.0;
            radius += radius_increment;
        }
    }
}

/// `SpawnFinder.getSpawnPositionAndFitness` (`Climate`): the best
/// target fitness at depth 0, scaled by `2048²`, plus the squared distance to
/// the origin (Java `long` arithmetic, so wrapping).
fn spawn_position_and_fitness(
    targets: &[ParameterPoint],
    sampler: &Sampler,
    block_x: i32,
    block_z: i32,
) -> (i32, i32, i64) {
    // `QuartPos.fromBlock` is `>> 2`.
    let sampled = sampler.sample(block_x >> 2, 0, block_z >> 2);
    let zero_depth = TargetPoint {
        depth: 0,
        ..sampled
    };
    let min_fitness = targets
        .iter()
        .map(|p| p.fitness(zero_depth))
        .min()
        .unwrap_or(i64::MAX);
    let bias = square_i64(block_x as i64).wrapping_add(square_i64(block_z as i64));
    let fitness = min_fitness
        .wrapping_mul(square_i64(2048))
        .wrapping_add(bias);
    (block_x, block_z, fitness)
}

/// `Climate.RTree.Leaf` (`Climate`).
#[derive(Clone, Copy, Debug)]
struct Leaf<T: Copy> {
    parameter_space: [Parameter; PARAMETER_COUNT],
    value: T,
}

#[derive(Clone, Debug)]
enum Node<T: Copy> {
    Leaf(Leaf<T>),
    SubTree {
        parameter_space: [Parameter; PARAMETER_COUNT],
        children: Vec<Node<T>>,
    },
}

impl<T: Copy> Node<T> {
    fn parameter_space(&self) -> &[Parameter; PARAMETER_COUNT] {
        match self {
            Node::Leaf(l) => &l.parameter_space,
            Node::SubTree {
                parameter_space, ..
            } => parameter_space,
        }
    }

    fn subtree(children: Vec<Node<T>>) -> Self {
        Node::SubTree {
            parameter_space: build_parameter_space(&children),
            children,
        }
    }

    #[cfg(test)]
    /// `RTree.Node.distance` (`Climate`).
    fn distance(&self, target: &[i64; PARAMETER_COUNT]) -> i64 {
        let space = self.parameter_space();
        let mut distance = 0i64;
        for i in 0..PARAMETER_COUNT {
            distance = distance.wrapping_add(square_i64(space[i].distance_to(target[i])));
        }
        distance
    }

    #[cfg(test)]
    /// `RTree.Leaf/SubTree.search` (`Climate`). `closest` is the best leaf so far with its distance to
    /// `target`, `None` when there is none yet; the result is the best leaf with its distance. Each distance is
    /// measured once: a child is measured on the way down and the best distance is carried into the recursion, so
    /// the candidate is not measured again on entry or on return. The carried value is `node_distance` of the
    /// candidate's parameter space, the same number the recursion used to recompute.
    fn search(
        &self,
        target: &[i64; PARAMETER_COUNT],
        closest: Option<(Leaf<T>, i64)>,
    ) -> (Leaf<T>, i64) {
        match self {
            Node::Leaf(leaf) => (*leaf, node_distance(&leaf.parameter_space, target)),
            Node::SubTree { children, .. } => {
                let (mut closest, mut min_distance) = match closest {
                    None => (None, i64::MAX),
                    Some((leaf, distance)) => (Some(leaf), distance),
                };
                for child in children {
                    let child_distance = child.distance(target);
                    // Strict `>` — ties keep the current candidate (`Climate`).
                    if min_distance > child_distance {
                        // A leaf is its own result, at the distance it was just measured at.
                        let (leaf, leaf_distance) = match child {
                            Node::Leaf(leaf) => (*leaf, child_distance),
                            Node::SubTree { .. } => {
                                child.search(target, closest.map(|c| (c, min_distance)))
                            }
                        };
                        if min_distance > leaf_distance {
                            min_distance = leaf_distance;
                            closest = Some(leaf);
                        }
                    }
                }
                (
                    closest.expect("RTree.SubTree.search always visits a child"),
                    min_distance,
                )
            }
        }
    }
}

fn node_distance(space: &[Parameter; PARAMETER_COUNT], target: &[i64; PARAMETER_COUNT]) -> i64 {
    let mut distance = 0i64;
    for i in 0..PARAMETER_COUNT {
        distance = distance.wrapping_add(square_i64(space[i].distance_to(target[i])));
    }
    distance
}

/// One node of `RTree`'s immutable search tree, the build tree laid out in one `Box<[FlatNode]>`. A subtree's children
/// are one contiguous block, `children_start..children_end`, in the build tree's child order; each child subtree's own
/// block is placed after its parent's block, so the search reads every block in order.
/// Conservative bound ensuring `i32` subtraction `target - max` / `min - target`
/// can never overflow `i32` (quantized climate coordinates sit in `[-20_000, +20_000]`).
const SIMD_COORD_LIMIT: i64 = 500_000_000;

#[derive(Clone, Copy, Debug)]
struct FlatNode<T: Copy> {
    parameter_space: [Parameter; PARAMETER_COUNT],
    /// Packed `i32` bounds `[min0..min6, 0]` and `[max0..max6, 0]` for AVX2/AVX-512 `node_distance`.
    mins32: [i32; 8],
    maxs32: [i32; 8],
    /// The children block of a subtree; empty for a leaf.
    children_start: u32,
    children_end: u32,
    /// Start index into `RTree::soa_chunks` (`EG9` cross-child SIMD); 0 for leaves.
    soa_start: u32,
    /// The leaf's value; `None` for a subtree.
    value: Option<T>,
}

/// 8-child Structure-of-Arrays box bounds for cross-child AVX-512/AVX2 RTree scoring (`EG9`).
#[derive(Clone, Copy, Debug)]
struct ChildChunk8 {
    mins: [[i32; 8]; PARAMETER_COUNT],
    maxs: [[i32; 8]; PARAMETER_COUNT],
}

fn pack_bounds_i32(space: &[Parameter; PARAMETER_COUNT]) -> ([i32; 8], [i32; 8]) {
    let mut mins = [0i32; 8];
    let mut maxs = [0i32; 8];
    for i in 0..PARAMETER_COUNT {
        mins[i] = space[i].min as i32;
        maxs[i] = space[i].max.wrapping_sub(1) as i32;
    }
    (mins, maxs)
}

/// Lays the build tree out as `FlatNode`s, root at index 0. Each subtree's children are placed as one block in the
/// build tree's child order, and then each child's own block follows, so every children block is contiguous.
fn flatten<T: Copy>(root: &Node<T>) -> (Box<[FlatNode<T>]>, Box<[ChildChunk8]>) {
    fn unplaced<T: Copy>(node: &Node<T>) -> FlatNode<T> {
        match node {
            Node::Leaf(leaf) => {
                let (mins32, maxs32) = pack_bounds_i32(&leaf.parameter_space);
                FlatNode {
                    parameter_space: leaf.parameter_space,
                    mins32,
                    maxs32,
                    children_start: 0,
                    children_end: 0,
                    soa_start: 0,
                    value: Some(leaf.value),
                }
            }
            Node::SubTree {
                parameter_space, ..
            } => {
                let (mins32, maxs32) = pack_bounds_i32(parameter_space);
                FlatNode {
                    parameter_space: *parameter_space,
                    mins32,
                    maxs32,
                    children_start: 0,
                    children_end: 0,
                    soa_start: 0,
                    value: None,
                }
            }
        }
    }
    fn place<T: Copy>(
        node: &Node<T>,
        index: usize,
        flat: &mut Vec<FlatNode<T>>,
        soa: &mut Vec<ChildChunk8>,
    ) {
        let Node::SubTree { children, .. } = node else {
            return;
        };
        let start = flat.len();
        flat.extend(children.iter().map(unplaced));
        let end = flat.len();
        let soa_start = soa.len() as u32;
        for chunk in flat[start..end].chunks(8) {
            let mut mins = [[0i32; 8]; PARAMETER_COUNT];
            let mut maxs = [[0i32; 8]; PARAMETER_COUNT];
            for (lane, child) in chunk.iter().enumerate() {
                for d in 0..PARAMETER_COUNT {
                    mins[d][lane] = child.mins32[d];
                    maxs[d][lane] = child.maxs32[d];
                }
            }
            soa.push(ChildChunk8 { mins, maxs });
        }
        flat[index].children_start = start as u32;
        flat[index].children_end = end as u32;
        flat[index].soa_start = soa_start;
        for (offset, child) in children.iter().enumerate() {
            place(child, start + offset, flat, soa);
        }
    }
    let mut flat = vec![unplaced(root)];
    let mut soa = Vec::new();
    place(root, 0, &mut flat, &mut soa);
    (flat.into_boxed_slice(), soa.into_boxed_slice())
}

/// `RTree.buildParameterSpace` (`Climate`).
fn build_parameter_space<T: Copy>(children: &[Node<T>]) -> [Parameter; PARAMETER_COUNT] {
    let mut bounds: [Option<Parameter>; PARAMETER_COUNT] = [None; PARAMETER_COUNT];
    for child in children {
        let space = child.parameter_space();
        for d in 0..PARAMETER_COUNT {
            bounds[d] = Some(space[d].span_or(bounds[d]));
        }
    }
    bounds.map(|b| b.expect("SubTree needs at least one child"))
}

/// `RTree.cost` (`Climate`).
fn cost(parameter_space: &[Parameter; PARAMETER_COUNT]) -> i64 {
    let mut result = 0i64;
    for p in parameter_space {
        result = result.wrapping_add(java_abs_i64(p.max.wrapping_sub(p.min)));
    }
    result
}

fn center(node: &Node<impl Copy>, dimension: usize, absolute: bool) -> i64 {
    let p = node.parameter_space()[dimension];
    let c = p.min.wrapping_add(p.max) / 2;
    if absolute { java_abs_i64(c) } else { c }
}

fn total_magnitude<T: Copy>(node: &Node<T>, dimensions: usize) -> i64 {
    let mut total = 0i64;
    for dx in 0..dimensions {
        let p = node.parameter_space()[dx];
        total = total.wrapping_add(java_abs_i64(p.min.wrapping_add(p.max) / 2));
    }
    total
}

/// `RTree.sort` (`Climate`) — stable, signed long keys.
fn sort_nodes<T: Copy>(
    children: &mut [Node<T>],
    dimensions: usize,
    dimension: usize,
    absolute: bool,
) {
    children.sort_by(|a, b| {
        for d in 0..dimensions {
            let dim = (dimension + d) % dimensions;
            match center(a, dim, absolute).cmp(&center(b, dim, absolute)) {
                Ordering::Equal => continue,
                o => return o,
            }
        }
        Ordering::Equal
    });
}

/// `RTree.bucketize` (`Climate`).
fn bucketize<T: Copy>(nodes: &[Node<T>], children_per_node: usize) -> Vec<Vec<Node<T>>> {
    let expected = libm::pow(
        children_per_node as f64,
        mth::floor(libm::log(nodes.len() as f64 - 0.01) / libm::log(children_per_node as f64))
            as f64,
    ) as i32 as usize;
    let mut buckets = Vec::new();
    let mut children = Vec::new();
    for child in nodes {
        children.push(child.clone());
        if children.len() >= expected {
            buckets.push(std::mem::take(&mut children));
        }
    }
    if !children.is_empty() {
        buckets.push(children);
    }
    buckets
}

/// `RTree.build` (`Climate`).
fn build<T: Copy>(
    dimensions: usize,
    mut children: Vec<Node<T>>,
    children_per_node: usize,
) -> Node<T> {
    assert!(
        !children.is_empty(),
        "Need at least one child to build a node"
    );
    if children.len() == 1 {
        return children.pop().unwrap();
    }
    if children.len() <= children_per_node {
        children.sort_by_key(|leaf| total_magnitude(leaf, dimensions));
        return Node::subtree(children);
    }

    let mut min_cost = i64::MAX;
    let mut min_dimension = 0usize;
    let mut min_buckets: Vec<Vec<Node<T>>> = Vec::new();
    for d in 0..dimensions {
        sort_nodes(&mut children, dimensions, d, false);
        let buckets = bucketize(&children, children_per_node);
        let mut total_cost = 0i64;
        for bucket in &buckets {
            total_cost = total_cost.wrapping_add(cost(&build_parameter_space(bucket)));
        }
        if min_cost > total_cost {
            min_cost = total_cost;
            min_dimension = d;
            min_buckets = buckets;
        }
    }

    let mut min_nodes: Vec<Node<T>> = min_buckets.into_iter().map(Node::subtree).collect();
    sort_nodes(&mut min_nodes, dimensions, min_dimension, true);
    let built: Vec<Node<T>> = min_nodes
        .into_iter()
        .map(|b| match b {
            Node::SubTree { children, .. } => build(dimensions, children, children_per_node),
            leaf => leaf,
        })
        .collect();
    Node::subtree(built)
}

/// The build tree `RTree.create` searches: one leaf per value, built with `children_per_node`.
fn build_root<T: Copy>(values: &[(ParameterPoint, T)], children_per_node: usize) -> Node<T> {
    assert!(
        !values.is_empty(),
        "Need at least one value to build the search tree."
    );
    let leaves: Vec<Node<T>> = values
        .iter()
        .map(|(p, v)| {
            Node::Leaf(Leaf {
                parameter_space: p.parameter_space(),
                value: *v,
            })
        })
        .collect();
    build(PARAMETER_COUNT, leaves, children_per_node)
}

/// Immutable `Climate.RTree` topology and vectorized bounds. Only the
/// caller's `last_result` changes during a search.
struct RTree<T: Copy> {
    nodes: Box<[FlatNode<T>]>,
    soa_chunks: Box<[ChildChunk8]>,
    fits_i32: bool,
    /// Minimum squared distance on dim 6 (`offset`) from `target[6] = 0` across all leaves.
    /// Under 26.4 half-open `[min, max)` bounds, `offset = [0, 0]` has distance `1`, so every
    /// leaf in Overworld/Nether has `distance >= 1` (`dist == 0` is unreachable).
    min_leaf_offset_sq: i64,
    /// Distinct leaf `depth` spans (dim 4) when there are `<= 8` unique spans (Overworld has 3,
    /// Nether has 1), enabling an exact per-query depth lower bound.
    unique_depth_spans: [Parameter; 8],
    unique_depth_len: u8,
    /// Root bounding box with dim 6 (and dim 4 when `unique_depth_len > 0`) widened to
    /// `[-SIMD_COORD_LIMIT - 1, SIMD_COORD_LIMIT + 1]` so those dims contribute 0 to the SIMD
    /// root distance and are replaced by the exact leaf lower bounds above.
    floor_mins32: [i32; 8],
    floor_maxs32: [i32; 8],
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512dq,avx2")]
#[inline]
unsafe fn node_distance_avx512(
    mins: &[i32; 8],
    maxs: &[i32; 8],
    tgt: std::arch::x86_64::__m256i,
) -> i64 {
    use std::arch::x86_64::*;
    unsafe {
        let zero = _mm256_setzero_si256();
        let vmin = _mm256_loadu_si256(mins.as_ptr() as *const __m256i);
        let vmax = _mm256_loadu_si256(maxs.as_ptr() as *const __m256i);
        let above = _mm256_sub_epi32(tgt, vmax);
        let below = _mm256_sub_epi32(vmin, tgt);
        let d = _mm256_max_epi32(_mm256_max_epi32(above, below), zero);
        // Expand all 8 i32 differences into 8 i64 lanes (each fits in signed 32-bit,
        // so `_mm512_mul_epi32` computes all 8 i64 squares in one 512-bit instruction).
        let d64 = _mm512_cvtepi32_epi64(d);
        let sq = _mm512_mul_epi32(d64, d64);
        _mm512_reduce_add_epi64(sq)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn node_distance_neon(
    mins: &[i32; 8],
    maxs: &[i32; 8],
    tgt_lo: std::arch::aarch64::int32x4_t,
    tgt_hi: std::arch::aarch64::int32x4_t,
) -> i64 {
    use std::arch::aarch64::*;
    // SAFETY: NEON is mandatory on aarch64; mins/maxs have exact length 8.
    unsafe {
        let zero = vdupq_n_s32(0);
        let min0 = vld1q_s32(mins.as_ptr());
        let max0 = vld1q_s32(maxs.as_ptr());
        let d0 = vmaxq_s32(vmaxq_s32(vsubq_s32(tgt_lo, max0), vsubq_s32(min0, tgt_lo)), zero);

        let min1 = vld1q_s32(mins.as_ptr().add(4));
        let max1 = vld1q_s32(maxs.as_ptr().add(4));
        let d1 = vmaxq_s32(vmaxq_s32(vsubq_s32(tgt_hi, max1), vsubq_s32(min1, tgt_hi)), zero);

        let d0_lo = vget_low_s32(d0);
        let d0_hi = vget_high_s32(d0);
        let d1_lo = vget_low_s32(d1);
        let d1_hi = vget_high_s32(d1);

        let mut acc = vmull_s32(d0_lo, d0_lo);
        acc = vmlal_s32(acc, d0_hi, d0_hi);
        acc = vmlal_s32(acc, d1_lo, d1_lo);
        acc = vmlal_s32(acc, d1_hi, d1_hi);
        vaddvq_s64(acc)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn node_distance_avx2(mins: &[i32; 8], maxs: &[i32; 8], tgt: std::arch::x86_64::__m256i) -> i64 {
    use std::arch::x86_64::*;
    let zero = _mm256_setzero_si256();
    let vmin = unsafe { _mm256_loadu_si256(mins.as_ptr() as *const __m256i) };
    let vmax = unsafe { _mm256_loadu_si256(maxs.as_ptr() as *const __m256i) };
    let above = _mm256_sub_epi32(tgt, vmax);
    let below = _mm256_sub_epi32(vmin, tgt);
    let d = _mm256_max_epi32(_mm256_max_epi32(above, below), zero);
    let sq_even = _mm256_mul_epi32(d, d);
    let d_odd = _mm256_srli_epi64(d, 32);
    let sq_odd = _mm256_mul_epi32(d_odd, d_odd);
    let sum4 = _mm256_add_epi64(sq_even, sq_odd);
    let lo = _mm256_castsi256_si128(sum4);
    let hi = _mm256_extracti128_si256(sum4, 1);
    let sum2 = _mm_add_epi64(lo, hi);
    let hi64 = _mm_unpackhi_epi64(sum2, sum2);
    _mm_cvtsi128_si64(_mm_add_epi64(sum2, hi64))
}

impl<T: Copy> RTree<T> {
    fn from_flat(nodes: Box<[FlatNode<T>]>, soa_chunks: Box<[ChildChunk8]>) -> Self {
        let fits_i32 = nodes.iter().all(|n| {
            n.parameter_space.iter().all(|p| {
                (-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&p.min)
                    && (-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&p.max)
            })
        });
        let mut min_leaf_offset_sq = i64::MAX;
        let mut unique_depth_spans = [Parameter { min: 0, max: 0 }; 8];
        let mut unique_depth_len = 0usize;
        let mut depth_overflow = false;
        if fits_i32 {
            for n in nodes.iter() {
                if n.value.is_some() {
                    let d_off = n.parameter_space[6].distance_to(0);
                    let sq = d_off * d_off;
                    if sq < min_leaf_offset_sq {
                        min_leaf_offset_sq = sq;
                    }
                    if !depth_overflow {
                        let dp = n.parameter_space[4];
                        if !unique_depth_spans[..unique_depth_len].contains(&dp) {
                            if unique_depth_len < 8 {
                                unique_depth_spans[unique_depth_len] = dp;
                                unique_depth_len += 1;
                            } else {
                                depth_overflow = true;
                                unique_depth_len = 0;
                            }
                        }
                    }
                }
            }
        }
        if min_leaf_offset_sq == i64::MAX {
            min_leaf_offset_sq = 0;
        }
        let mut floor_mins32 = nodes[0].mins32;
        let mut floor_maxs32 = nodes[0].maxs32;
        const WIDE: i32 = (SIMD_COORD_LIMIT as i32) + 1;
        floor_mins32[6] = -WIDE;
        floor_maxs32[6] = WIDE;
        if unique_depth_len > 0 {
            floor_mins32[4] = -WIDE;
            floor_maxs32[4] = WIDE;
        }
        Self {
            nodes,
            soa_chunks,
            fits_i32,
            min_leaf_offset_sq,
            unique_depth_spans,
            unique_depth_len: unique_depth_len as u8,
            floor_mins32,
            floor_maxs32,
        }
    }

    #[inline(always)]
    fn floor_depth_plus_offset_sq(&self, depth: i64) -> i64 {
        let mut base = self.min_leaf_offset_sq;
        let n = self.unique_depth_len as usize;
        if n > 0 {
            let mut best = i64::MAX;
            for i in 0..n {
                let d = self.unique_depth_spans[i].distance_to(depth);
                let sq = d * d;
                if sq < best {
                    best = sq;
                }
            }
            base += best;
        }
        base
    }

    fn create(values: &[(ParameterPoint, T)], children_per_node: usize) -> Self {
        let root = build_root(values, children_per_node);
        let (nodes, soa_chunks) = flatten(&root);
        Self::from_flat(nodes, soa_chunks)
    }

    /// `RTree.search` (`Climate`).
    fn search(&self, target: TargetPoint, last_result: &Cell<Option<u32>>) -> T {
        let arr = target.to_parameter_array();
        #[cfg(target_arch = "x86_64")]
        if self.fits_i32
            && arr
                .iter()
                .all(|&v| (-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&v))
        {
            if crate::has_fast_avx512() {
                return unsafe { self.search_avx512(&arr, last_result) };
            }
            #[cfg(target_feature = "avx2")]
            {
                return unsafe { self.search_avx2(&arr, last_result) };
            }
            #[cfg(not(target_feature = "avx2"))]
            if std::arch::is_x86_feature_detected!("avx2") {
                return unsafe { self.search_avx2(&arr, last_result) };
            }
        }
        #[cfg(target_arch = "aarch64")]
        if self.fits_i32
            && arr
                .iter()
                .all(|&v| (-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&v))
        {
            return self.search_neon(&arr, last_result);
        }
        // The warm start is the previous result, measured once against this target.
        let candidate = last_result.get().map(|leaf| {
            (
                leaf,
                node_distance(&self.nodes[leaf as usize].parameter_space, &arr),
            )
        });
        let nonneg_safe = self.fits_i32
            && arr
                .iter()
                .all(|&v| (-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&v));
        if nonneg_safe {
            let mut floor_dist = self.floor_depth_plus_offset_sq(arr[4]);
            let root_space = &self.nodes[0].parameter_space;
            for d in 0..6 {
                if d == 4 && self.unique_depth_len > 0 {
                    continue;
                }
                let dist = root_space[d].distance_to(arr[d]);
                floor_dist += dist * dist;
            }
            if let Some((leaf, dist)) = candidate {
                if dist <= floor_dist {
                    return self.nodes[leaf as usize]
                        .value
                        .expect("RTree search ends at a leaf");
                }
            }
        }
        let (leaf, _) = self.search_node(0, &arr, candidate);
        last_result.set(Some(leaf));
        self.nodes[leaf as usize]
            .value
            .expect("RTree search ends at a leaf")
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512vl,avx512dq,avx2")]
    unsafe fn search_avx512(&self, arr: &[i64; PARAMETER_COUNT], last_result: &Cell<Option<u32>>) -> T {
        use std::arch::x86_64::*;
        let tgt_arr = [
            arr[0] as i32,
            arr[1] as i32,
            arr[2] as i32,
            arr[3] as i32,
            arr[4] as i32,
            arr[5] as i32,
            arr[6] as i32,
            0i32,
        ];
        let tgt = unsafe { _mm256_loadu_si256(tgt_arr.as_ptr() as *const __m256i) };
        let floor_dist = unsafe { node_distance_avx512(&self.floor_mins32, &self.floor_maxs32, tgt) }
            + self.floor_depth_plus_offset_sq(arr[4]);
        let candidate = last_result.get().map(|leaf| {
            let n = &self.nodes[leaf as usize];
            (leaf, unsafe { node_distance_avx512(&n.mins32, &n.maxs32, tgt) })
        });
        if let Some((leaf, dist)) = candidate {
            if dist <= floor_dist {
                return self.nodes[leaf as usize]
                    .value
                    .expect("RTree search ends at a leaf");
            }
        }
        let tgt_dims = [
            _mm256_set1_epi32(tgt_arr[0]),
            _mm256_set1_epi32(tgt_arr[1]),
            _mm256_set1_epi32(tgt_arr[2]),
            _mm256_set1_epi32(tgt_arr[3]),
            _mm256_set1_epi32(tgt_arr[4]),
            _mm256_set1_epi32(tgt_arr[5]),
            _mm256_set1_epi32(tgt_arr[6]),
        ];
        let (leaf, _) = unsafe { self.search_node_avx512(0, tgt, &tgt_dims, candidate, floor_dist) };
        last_result.set(Some(leaf));
        self.nodes[leaf as usize]
            .value
            .expect("RTree search ends at a leaf")
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512vl,avx512dq,avx2")]
    unsafe fn search_node_avx512(
        &self,
        index: usize,
        tgt: std::arch::x86_64::__m256i,
        tgt_dims: &[std::arch::x86_64::__m256i; PARAMETER_COUNT],
        closest: Option<(u32, i64)>,
        floor_dist: i64,
    ) -> (u32, i64) {
        use std::arch::x86_64::*;
        let node = &self.nodes[index];
        if node.value.is_some() {
            return (index as u32, unsafe { node_distance_avx512(&node.mins32, &node.maxs32, tgt) });
        }
        let (mut closest, mut min_distance) = match closest {
            None => (None, i64::MAX),
            Some((leaf, distance)) => (Some(leaf), distance),
        };
        let first = node.children_start;
        let count = (node.children_end - first) as usize;
        let soa_base = node.soa_start as usize;
        let zero = _mm256_setzero_si256();
        let mut offset = 0usize;
        let mut chunk_idx = 0usize;
        while offset < count {
            let c = unsafe { self.soa_chunks.get_unchecked(soa_base + chunk_idx) };
            let mut acc = _mm512_setzero_si512();
            for d in 0..PARAMETER_COUNT {
                let vmin = unsafe { _mm256_loadu_si256(c.mins[d].as_ptr() as *const __m256i) };
                let vmax = unsafe { _mm256_loadu_si256(c.maxs[d].as_ptr() as *const __m256i) };
                let vt = tgt_dims[d];
                let above = _mm256_sub_epi32(vt, vmax);
                let below = _mm256_sub_epi32(vmin, vt);
                let diff = _mm256_max_epi32(_mm256_max_epi32(above, below), zero);
                let d64 = _mm512_cvtepi32_epi64(diff);
                acc = _mm512_add_epi64(acc, _mm512_mul_epi32(d64, d64));
            }
            let rem = (count - offset).min(8);
            let valid_mask: u8 = if rem == 8 { 0xFF } else { (1u8 << rem) - 1 };
            let mut mask =
                _mm512_cmpgt_epi64_mask(_mm512_set1_epi64(min_distance), acc) & valid_mask;
            if mask != 0 {
                let mut dists = [0i64; 8];
                unsafe { _mm512_storeu_si512(dists.as_mut_ptr() as *mut __m512i, acc) };
                while mask != 0 {
                    let lane = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let child_distance = dists[lane];
                    if min_distance > child_distance {
                        let child = first + (offset + lane) as u32;
                        let child_node = unsafe { self.nodes.get_unchecked(child as usize) };
                        let (leaf, leaf_distance) = if child_node.value.is_some() {
                            (child, child_distance)
                        } else {
                            unsafe {
                                self.search_node_avx512(
                                    child as usize,
                                    tgt,
                                    tgt_dims,
                                    closest.map(|c| (c, min_distance)),
                                    floor_dist,
                                )
                            }
                        };
                        if min_distance > leaf_distance {
                            min_distance = leaf_distance;
                            closest = Some(leaf);
                            if min_distance <= floor_dist {
                                return (leaf, min_distance);
                            }
                        }
                    }
                }
            }
            offset += 8;
            chunk_idx += 1;
        }
        (
            closest.expect("RTree.SubTree.search always visits a child"),
            min_distance,
        )
    }

    #[cfg(target_arch = "aarch64")]
    fn search_neon(&self, arr: &[i64; PARAMETER_COUNT], last_result: &Cell<Option<u32>>) -> T {
        use std::arch::aarch64::*;
        let tgt_arr = [
            arr[0] as i32,
            arr[1] as i32,
            arr[2] as i32,
            arr[3] as i32,
            arr[4] as i32,
            arr[5] as i32,
            arr[6] as i32,
            0i32,
        ];
        // SAFETY: NEON is mandatory on aarch64; tgt_arr has length 8.
        let (tgt_lo, tgt_hi) = unsafe {
            (vld1q_s32(tgt_arr.as_ptr()), vld1q_s32(tgt_arr.as_ptr().add(4)))
        };
        let floor_dist = node_distance_neon(&self.floor_mins32, &self.floor_maxs32, tgt_lo, tgt_hi)
            + self.floor_depth_plus_offset_sq(arr[4]);
        let candidate = last_result.get().map(|leaf| {
            let n = &self.nodes[leaf as usize];
            (leaf, node_distance_neon(&n.mins32, &n.maxs32, tgt_lo, tgt_hi))
        });
        if let Some((leaf, dist)) = candidate {
            if dist <= floor_dist {
                return self.nodes[leaf as usize]
                    .value
                    .expect("RTree search ends at a leaf");
            }
        }
        let (leaf, _) = self.search_node_neon(0, tgt_lo, tgt_hi, candidate, floor_dist);
        last_result.set(Some(leaf));
        self.nodes[leaf as usize]
            .value
            .expect("RTree search ends at a leaf")
    }

    #[cfg(target_arch = "aarch64")]
    fn search_node_neon(
        &self,
        index: usize,
        tgt_lo: std::arch::aarch64::int32x4_t,
        tgt_hi: std::arch::aarch64::int32x4_t,
        closest: Option<(u32, i64)>,
        floor_dist: i64,
    ) -> (u32, i64) {
        let node = &self.nodes[index];
        if node.value.is_some() {
            return (index as u32, node_distance_neon(&node.mins32, &node.maxs32, tgt_lo, tgt_hi));
        }
        let (mut closest, mut min_distance) = match closest {
            None => (None, i64::MAX),
            Some((leaf, distance)) => (Some(leaf), distance),
        };
        let first = node.children_start;
        let children = &self.nodes[node.children_start as usize..node.children_end as usize];
        for (offset, child_node) in children.iter().enumerate() {
            let child = first + offset as u32;
            let child_distance = node_distance_neon(&child_node.mins32, &child_node.maxs32, tgt_lo, tgt_hi);
            if min_distance > child_distance {
                let (leaf, leaf_distance) = if child_node.value.is_some() {
                    (child, child_distance)
                } else {
                    self.search_node_neon(child as usize, tgt_lo, tgt_hi, closest.map(|c| (c, min_distance)), floor_dist)
                };
                if min_distance > leaf_distance {
                    min_distance = leaf_distance;
                    closest = Some(leaf);
                    if min_distance <= floor_dist {
                        return (leaf, min_distance);
                    }
                }
            }
        }
        (
            closest.expect("RTree.SubTree.search always visits a child"),
            min_distance,
        )
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn search_avx2(&self, arr: &[i64; PARAMETER_COUNT], last_result: &Cell<Option<u32>>) -> T {
        use std::arch::x86_64::*;
        let tgt_arr = [
            arr[0] as i32,
            arr[1] as i32,
            arr[2] as i32,
            arr[3] as i32,
            arr[4] as i32,
            arr[5] as i32,
            arr[6] as i32,
            0i32,
        ];
        let tgt = unsafe { _mm256_loadu_si256(tgt_arr.as_ptr() as *const __m256i) };
        let floor_dist = unsafe { node_distance_avx2(&self.floor_mins32, &self.floor_maxs32, tgt) }
            + self.floor_depth_plus_offset_sq(arr[4]);
        let candidate = last_result.get().map(|leaf| {
            let n = &self.nodes[leaf as usize];
            (leaf, unsafe { node_distance_avx2(&n.mins32, &n.maxs32, tgt) })
        });
        if let Some((leaf, dist)) = candidate {
            if dist <= floor_dist {
                return self.nodes[leaf as usize]
                    .value
                    .expect("RTree search ends at a leaf");
            }
        }
        let tgt_dims = [
            _mm256_set1_epi32(tgt_arr[0]),
            _mm256_set1_epi32(tgt_arr[1]),
            _mm256_set1_epi32(tgt_arr[2]),
            _mm256_set1_epi32(tgt_arr[3]),
            _mm256_set1_epi32(tgt_arr[4]),
            _mm256_set1_epi32(tgt_arr[5]),
            _mm256_set1_epi32(tgt_arr[6]),
        ];
        let (leaf, _) = unsafe { self.search_node_avx2(0, tgt, &tgt_dims, candidate, floor_dist) };
        last_result.set(Some(leaf));
        self.nodes[leaf as usize]
            .value
            .expect("RTree search ends at a leaf")
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn search_node_avx2(
        &self,
        index: usize,
        tgt: std::arch::x86_64::__m256i,
        tgt_dims: &[std::arch::x86_64::__m256i; PARAMETER_COUNT],
        closest: Option<(u32, i64)>,
        floor_dist: i64,
    ) -> (u32, i64) {
        use std::arch::x86_64::*;
        let node = &self.nodes[index];
        if node.value.is_some() {
            return (index as u32, unsafe { node_distance_avx2(&node.mins32, &node.maxs32, tgt) });
        }
        let (mut closest, mut min_distance) = match closest {
            None => (None, i64::MAX),
            Some((leaf, distance)) => (Some(leaf), distance),
        };
        let first = node.children_start;
        let count = (node.children_end - first) as usize;
        let soa_base = node.soa_start as usize;
        let zero = _mm256_setzero_si256();
        let mut offset = 0usize;
        let mut chunk_idx = 0usize;
        while offset < count {
            let c = unsafe { self.soa_chunks.get_unchecked(soa_base + chunk_idx) };
            let mut acc_lo = _mm256_setzero_si256();
            let mut acc_hi = _mm256_setzero_si256();
            for d in 0..PARAMETER_COUNT {
                let vmin = unsafe { _mm256_loadu_si256(c.mins[d].as_ptr() as *const __m256i) };
                let vmax = unsafe { _mm256_loadu_si256(c.maxs[d].as_ptr() as *const __m256i) };
                let vt = tgt_dims[d];
                let above = _mm256_sub_epi32(vt, vmax);
                let below = _mm256_sub_epi32(vmin, vt);
                let diff = _mm256_max_epi32(_mm256_max_epi32(above, below), zero);
                let d_lo = _mm256_cvtepi32_epi64(_mm256_castsi256_si128(diff));
                let d_hi = _mm256_cvtepi32_epi64(_mm256_extracti128_si256(diff, 1));
                acc_lo = _mm256_add_epi64(acc_lo, _mm256_mul_epi32(d_lo, d_lo));
                acc_hi = _mm256_add_epi64(acc_hi, _mm256_mul_epi32(d_hi, d_hi));
            }
            let rem = (count - offset).min(8);
            let valid_mask: u8 = if rem == 8 { 0xFF } else { (1u8 << rem) - 1 };
            let vmin_d = _mm256_set1_epi64x(min_distance);
            let m_lo =
                _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpgt_epi64(vmin_d, acc_lo))) as u8;
            let m_hi =
                _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpgt_epi64(vmin_d, acc_hi))) as u8;
            let mut mask = (m_lo | (m_hi << 4)) & valid_mask;
            if mask != 0 {
                let mut dists = [0i64; 8];
                unsafe {
                    _mm256_storeu_si256(dists.as_mut_ptr() as *mut __m256i, acc_lo);
                    _mm256_storeu_si256(dists.as_mut_ptr().add(4) as *mut __m256i, acc_hi);
                }
                while mask != 0 {
                    let lane = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let child_distance = dists[lane];
                    if min_distance > child_distance {
                        let child = first + (offset + lane) as u32;
                        let child_node = unsafe { self.nodes.get_unchecked(child as usize) };
                        let (leaf, leaf_distance) = if child_node.value.is_some() {
                            (child, child_distance)
                        } else {
                            unsafe {
                                self.search_node_avx2(
                                    child as usize,
                                    tgt,
                                    tgt_dims,
                                    closest.map(|c| (c, min_distance)),
                                    floor_dist,
                                )
                            }
                        };
                        if min_distance > leaf_distance {
                            min_distance = leaf_distance;
                            closest = Some(leaf);
                            if min_distance <= floor_dist {
                                return (leaf, min_distance);
                            }
                        }
                    }
                }
            }
            offset += 8;
            chunk_idx += 1;
        }
        (
            closest.expect("RTree.SubTree.search always visits a child"),
            min_distance,
        )
    }

    /// `RTree.Leaf/SubTree.search` (`Climate`) over the flat array, with the same carried distances and
    /// strict `>` as `Node::search`. `closest` is the best leaf so far (by index) with its distance to `target`; the
    /// result is the best leaf's index with its distance.
    fn search_node(
        &self,
        index: usize,
        target: &[i64; PARAMETER_COUNT],
        closest: Option<(u32, i64)>,
    ) -> (u32, i64) {
        let node = &self.nodes[index];
        if node.value.is_some() {
            return (index as u32, node_distance(&node.parameter_space, target));
        }
        let (mut closest, mut min_distance) = match closest {
            None => (None, i64::MAX),
            Some((leaf, distance)) => (Some(leaf), distance),
        };
        // The children are one block: walk it in order, measuring each child once.
        let first = node.children_start;
        let children = &self.nodes[node.children_start as usize..node.children_end as usize];
        for (offset, child_node) in children.iter().enumerate() {
            let child = first + offset as u32;
            let child_distance = node_distance(&child_node.parameter_space, target);
            // Strict `>` — ties keep the current candidate (`Climate`).
            if min_distance > child_distance {
                // A leaf is its own result, at the distance it was just measured at.
                let (leaf, leaf_distance) = if child_node.value.is_some() {
                    (child, child_distance)
                } else {
                    self.search_node(child as usize, target, closest.map(|c| (c, min_distance)))
                };
                if min_distance > leaf_distance {
                    min_distance = leaf_distance;
                    closest = Some(leaf);
                }
            }
        }
        (
            closest.expect("RTree.SubTree.search always visits a child"),
            min_distance,
        )
    }
}

/// Both the input order and the packed bounds are seed-independent.
pub(crate) struct ParameterIndex<T: Copy> {
    values: Vec<(ParameterPoint, T)>,
    tree: RTree<T>,
}

/// `Climate.ParameterList` with a private search cursor per biome source.
/// Sharing the cursor would make a tie depend on another worker's last query.
pub struct ParameterList<T: Copy> {
    data: Arc<ParameterIndex<T>>,
    last_result: Cell<Option<u32>>,
}

impl<T: Copy> ParameterList<T> {
    pub fn new(values: Vec<(ParameterPoint, T)>) -> Self {
        let tree = RTree::create(&values, CHILDREN_PER_NODE);
        Self {
            data: Arc::new(ParameterIndex { values, tree }),
            last_result: Cell::new(None),
        }
    }

    pub(crate) fn into_index(self) -> Arc<ParameterIndex<T>> {
        self.data
    }

    pub(crate) fn from_index(index: &Arc<ParameterIndex<T>>) -> Self {
        Self { data: Arc::clone(index), last_result: Cell::new(None) }
    }

    /// Cheap shallow clone sharing the immutable `Arc<ParameterIndex<T>>` with a fresh
    /// `None` RTree warm-start cursor (zero data cloning).
    pub(crate) fn clone_fresh(&self) -> Self {
        Self { data: Arc::clone(&self.data), last_result: Cell::new(None) }
    }

    pub fn values(&self) -> &[(ParameterPoint, T)] {
        &self.data.values
    }

    /// `ParameterList.findValue` → `findValueIndex` (`Climate`).
    pub fn find_value(&self, target: TargetPoint) -> T {
        self.data.tree.search(target, &self.last_result)
    }

    /// An independent probe (map pixel, tooltip or seed predicate) must
    /// neither inherit nor change a generator's tie-breaking cursor.
    pub fn find_value_cold(&self, target: TargetPoint) -> T {
        self.data.tree.search(target, &Cell::new(None))
    }

    /// Install a warm start only if every possible predecessor would leave
    /// exactly this leaf (not merely the same biome id). A tied minimum means
    /// the skipped prefix can be observable, so restore the incoming state.
    pub(crate) fn prime_if_unique(&self, target: TargetPoint) -> bool {
        let coords = target.to_parameter_array();
        let tree = &self.data.tree;
        if !tree.fits_i32 || coords.iter().any(|&v| !(-SIMD_COORD_LIMIT..=SIMD_COORD_LIMIT).contains(&v)) {
            return false; // Wrapped squared distances do not admit box pruning.
        }
        let previous = self.last_result.get();
        self.find_value(target);
        let winner = self.last_result.get().expect("search ends on a leaf");
        let best = node_distance(&tree.nodes[winner as usize].parameter_space, &coords);
        fn other<T: Copy>(
            tree: &RTree<T>, idx: u32, winner: u32, target: &[i64; PARAMETER_COUNT], best: i64,
        ) -> bool {
            let node = &tree.nodes[idx as usize];
            if idx == winner || node_distance(&node.parameter_space, target) > best {
                return false;
            }
            node.value.is_some() || (node.children_start..node.children_end)
                .any(|child| other(tree, child, winner, target, best))
        }
        if other(tree, 0, winner, &coords, best) {
            self.last_result.set(previous);
            return false;
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn warm_leaf(&self) -> Option<u32> {
        self.last_result.get()
    }

    /// `ParameterList.findValueBruteForce` (`Climate`).
    pub fn find_value_brute_force(&self, target: TargetPoint) -> T {
        let mut iter = self.values().iter();
        let first = iter.next().expect("non-empty");
        let mut best_fitness = first.0.fitness(target);
        let mut best = first.1;
        for &(point, value) in iter {
            let fitness = point.fitness(target);
            if fitness < best_fitness {
                best_fitness = fitness;
                best = value;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    //! The flat RTree search checked against the build tree it is laid out from, and against the recursion before
    //! the distances were carried down (`reference_search`). All three see the same target sequence with their own
    //! warm starts (`last_result`), so any history dependence is compared too.

    use super::*;

    /// `RTree.SubTree.search` as it was before the distances were carried down (candidate and leaf distances recomputed).
    fn reference_search<T: Copy>(
        node: &Node<T>,
        target: &[i64; PARAMETER_COUNT],
        candidate: Option<Leaf<T>>,
    ) -> Leaf<T> {
        match node {
            Node::Leaf(leaf) => *leaf,
            Node::SubTree { children, .. } => {
                let mut min_distance = match candidate {
                    None => i64::MAX,
                    Some(c) => node_distance(&c.parameter_space, target),
                };
                let mut closest = candidate;
                for child in children {
                    let child_distance = child.distance(target);
                    if min_distance > child_distance {
                        let leaf = reference_search(child, target, closest);
                        let leaf_distance = if matches!(child, Node::Leaf(_)) {
                            child_distance
                        } else {
                            node_distance(&leaf.parameter_space, target)
                        };
                        if min_distance > leaf_distance {
                            min_distance = leaf_distance;
                            closest = Some(leaf);
                        }
                    }
                }
                closest.expect("RTree.SubTree.search always visits a child")
            }
        }
    }

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        /// A value in `[-range, range]`.
        fn signed(&mut self, range: i64) -> i64 {
            (self.next() % (2 * range as u64 + 1)) as i64 - range
        }
    }

    fn random_parameter(rng: &mut XorShift) -> Parameter {
        let a = rng.signed(20_000);
        let b = rng.signed(20_000);
        Parameter {
            min: a.min(b),
            max: a.max(b),
        }
    }

    fn random_point(rng: &mut XorShift) -> ParameterPoint {
        ParameterPoint::new(
            random_parameter(rng),
            random_parameter(rng),
            random_parameter(rng),
            random_parameter(rng),
            random_parameter(rng),
            random_parameter(rng),
            rng.signed(2_000),
        )
    }

    /// Random targets, half of them on a point's own bounds (distance zero or ties), half anywhere.
    fn random_target(rng: &mut XorShift, points: &[(ParameterPoint, u32)]) -> TargetPoint {
        if rng.next() % 2 == 0 {
            let (p, _) = points[(rng.next() % points.len() as u64) as usize];
            let pick =
                |rng: &mut XorShift, q: Parameter| if rng.next() % 2 == 0 { q.min } else { q.max };
            TargetPoint {
                temperature: pick(rng, p.temperature),
                humidity: pick(rng, p.humidity),
                continentalness: pick(rng, p.continentalness),
                erosion: pick(rng, p.erosion),
                depth: pick(rng, p.depth),
                weirdness: pick(rng, p.weirdness),
            }
        } else {
            TargetPoint {
                temperature: rng.signed(20_000),
                humidity: rng.signed(20_000),
                continentalness: rng.signed(20_000),
                erosion: rng.signed(20_000),
                depth: rng.signed(20_000),
                weirdness: rng.signed(20_000),
            }
        }
    }

    /// Every flat search returns the leaf both recursions return, for random trees of 1 to 400 points, with each
    /// warm start carried from one search to the next.
    #[test]
    fn search_matches_the_recursion_it_replaced() {
        let mut rng = XorShift(0x2545_F491_4F6C_DD1D);
        for round in 0..60 {
            let n = 1 + (rng.next() % 400) as usize;
            let values: Vec<(ParameterPoint, u32)> =
                (0..n).map(|i| (random_point(&mut rng), i as u32)).collect();
            let root = build_root(&values, CHILDREN_PER_NODE);
            let (nodes, soa_chunks) = flatten(&root);
            let tree = RTree::from_flat(nodes, soa_chunks);
            let last_result = Cell::new(None);
            let mut reference_last: Option<Leaf<u32>> = None;
            let mut tree_last: Option<Leaf<u32>> = None;
            for step in 0..300 {
                let target = random_target(&mut rng, &values);
                let arr = target.to_parameter_array();
                let want = reference_search(&root, &arr, reference_last);
                reference_last = Some(want);
                let candidate =
                    tree_last.map(|leaf| (leaf, node_distance(&leaf.parameter_space, &arr)));
                let (current, _) = root.search(&arr, candidate);
                tree_last = Some(current);
                let got = tree.search(target, &last_result);
                assert_eq!(
                    current.value, want.value,
                    "round {round} step {step}: build tree leaf for {target:?}"
                );
                assert_eq!(
                    got, want.value,
                    "round {round} step {step}: flat leaf for {target:?}"
                );
            }
        }
    }

    #[test]
    fn shared_preset_cursors_break_ties_independently() {
        let mut a = ParameterPoint::parameters_f(0., 0., 0., 0., 0., 0., 0.);
        a.temperature = Parameter { min: -50, max: 0 };
        let mut b = a;
        b.temperature = Parameter { min: 1, max: 50 };
        let data = ParameterList::new(vec![(a, 4), (b, 9)]).into_index();
        let west = ParameterList::from_index(&data);
        let east = ParameterList::from_index(&data);
        let tie = TargetPoint::target(0., 0., 0., 0., 0., 0.);
        west.find_value(TargetPoint { temperature: -30, ..tie });
        east.find_value(TargetPoint { temperature: 30, ..tie });
        assert_eq!(west.find_value_cold(tie), east.find_value_cold(tie));
        assert_eq!(west.find_value(tie), 4);
        assert_eq!(east.find_value(tie), 9);
    }

    #[test]
    fn parameter_distance_26_4_uses_half_open_upper_bound() {
        let lower = Parameter::span(-1.0, 0.0);
        let upper = Parameter::span(0.0, 1.0);
        assert_eq!(lower.distance_to(-1), 0);
        assert_eq!(lower.distance_to(0), 1);
        assert_eq!(lower.distance_to(1), 2);
        assert_eq!(upper.distance_to(-1), 1);
        assert_eq!(upper.distance_to(0), 0);
        assert_eq!(upper.distance_to(9999), 0);
        assert_eq!(upper.distance_to(10000), 1);

        let pt = Parameter::point(0.0);
        assert_eq!(pt.distance_to(-1), 1);
        assert_eq!(pt.distance_to(0), 1);
        assert_eq!(pt.distance_to(1), 2);

        // At boundary 0, the upper span [0, 1) strictly beats [-1, 0) regardless of warm-start.
        let p_low = ParameterPoint::parameters(lower, pt, pt, pt, pt, pt, 0.0);
        let p_high = ParameterPoint::parameters(upper, pt, pt, pt, pt, pt, 0.0);
        let list = ParameterList::new(vec![(p_low, 1u16), (p_high, 2u16)]);
        let neg = TargetPoint { temperature: -5000, humidity: 0, continentalness: 0, erosion: 0, depth: 0, weirdness: 0 };
        let tie = TargetPoint { temperature: 0, humidity: 0, continentalness: 0, erosion: 0, depth: 0, weirdness: 0 };
        assert_eq!(list.find_value(neg), 1);
        assert_eq!(list.find_value(tie), 2);
    }

    #[test]
    fn rtree_i64_min_target_does_not_panic_or_truncate() {
        let low = ParameterPoint {
            temperature: Parameter::span(-1.0, -0.5),
            humidity: Parameter::point(0.0),
            continentalness: Parameter::point(0.0),
            erosion: Parameter::point(0.0),
            depth: Parameter::point(0.0),
            weirdness: Parameter::point(0.0),
            offset: 0,
        };
        let zero = ParameterPoint {
            temperature: Parameter::point(0.0),
            humidity: Parameter::point(0.0),
            continentalness: Parameter::point(0.0),
            erosion: Parameter::point(0.0),
            depth: Parameter::point(0.0),
            weirdness: Parameter::point(0.0),
            offset: 0,
        };
        let tree = RTree::create(&[(low, 1u16), (zero, 2u16)], CHILDREN_PER_NODE);
        let extreme = TargetPoint {
            temperature: i64::MIN,
            humidity: 0,
            continentalness: 0,
            erosion: 0,
            depth: 0,
            weirdness: 0,
        };
        // Previously `i64::MIN.abs()` panicked in debug and wrapped in release,
        // truncating `i64::MIN as i32 == 0` and returning `2` instead of `1`.
        let got = tree.search(extreme, &Cell::new(None));
        let expected_leaf = reference_search(
            &build_root(&[(low, 1u16), (zero, 2u16)], CHILDREN_PER_NODE),
            &extreme.to_parameter_array(),
            None,
        );
        assert_eq!(got, expected_leaf.value);
    }

    /// `EG7` parity: `PaletteSampler` 16-wide SIMD batching matches scalar `Sampler::sample`
    /// bit-for-bit across all 6 climate channels on Overworld and Nether chunks.
    #[test]
    fn palette_sampler_batch16_matches_scalar_sampler() {
        for preset in ["minecraft:overworld", "minecraft:nether"] {
            let rs = crate::random_state::RandomState::create(preset, 332303982);
            let sampler = Sampler::from_router(rs.router());
            let (min_y, height) = if preset == "minecraft:overworld" { (-64, 384) } else { (0, 128) };
            for (cx, cz) in [(0, 0), (-7, 13), (42, -19)] {
                let qmin = (cx * 4, min_y >> 2, cz * 4);
                let qh = (height >> 2) as usize;
                let ps = PaletteSampler::new(&sampler, qmin, qh);
                for x in 0..4 {
                    for z in 0..4 {
                        for y in [0usize, 1, qh / 2, qh - 1] {
                            let qx = qmin.0 + x;
                            let qy = qmin.1 + y as i32;
                            let qz = qmin.2 + z;
                            let got = ps.sample(qx, qy, qz);
                            let want = sampler.sample(qx, qy, qz);
                            assert_eq!(
                                got, want,
                                "{preset} chunk ({cx},{cz}) quart ({qx},{qy},{qz})"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The flat array is the build tree with each subtree's children in one block (`children_start..children_end`, in
    /// the build tree's child order) and each child's own block after its parent's. Walking the build tree and the flat
    /// array together matches every node, and every flat node is reached exactly once.
    #[test]
    fn flat_layout_is_the_build_tree_with_child_blocks() {
        /// Checks the flat node at `index` against `node`, recursing into its children block in order; returns how many
        /// flat nodes the walk reached.
        fn check(node: &Node<u32>, flat: &[FlatNode<u32>], index: usize) -> usize {
            let entry = &flat[index];
            match node {
                Node::Leaf(leaf) => {
                    assert_eq!(
                        entry.parameter_space, leaf.parameter_space,
                        "node {index} parameter space"
                    );
                    assert_eq!(entry.value, Some(leaf.value), "leaf {index} value");
                    assert!(
                        entry.children_start == entry.children_end,
                        "leaf {index} has children"
                    );
                    1
                }
                Node::SubTree {
                    parameter_space,
                    children,
                } => {
                    assert_eq!(
                        entry.parameter_space, *parameter_space,
                        "node {index} parameter space"
                    );
                    assert_eq!(entry.value, None, "subtree {index} has a value");
                    assert_eq!(
                        (entry.children_end - entry.children_start) as usize,
                        children.len(),
                        "subtree {index} child count"
                    );
                    let mut reached = 1;
                    for (offset, child) in children.iter().enumerate() {
                        reached += check(child, flat, entry.children_start as usize + offset);
                    }
                    reached
                }
            }
        }
        let mut rng = XorShift(0x0BAD_5EED_1234_5678);
        for round in 0..60 {
            let n = 1 + (rng.next() % 400) as usize;
            let values: Vec<(ParameterPoint, u32)> =
                (0..n).map(|i| (random_point(&mut rng), i as u32)).collect();
            let root = build_root(&values, CHILDREN_PER_NODE);
            let (flat, _) = flatten(&root);
            assert_eq!(
                check(&root, &flat, 0),
                flat.len(),
                "round {round}: every flat node is reached once"
            );
        }
    }

    /// Timing for the change notes (`--release --ignored --nocapture`): per-search cost of the flat search, of the
    /// build tree's carried-distance recursion and of the recursion it replaced, on a 64-leaf and a 400-leaf tree,
    /// warm-started as in worldgen.
    #[test]
    #[ignore = "timing only"]
    fn search_timing() {
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        for n in [64usize, 400] {
            let values: Vec<(ParameterPoint, u32)> =
                (0..n).map(|i| (random_point(&mut rng), i as u32)).collect();
            let root = build_root(&values, CHILDREN_PER_NODE);
            let (nodes, soa_chunks) = flatten(&root);
            let tree = RTree::from_flat(nodes, soa_chunks);
            let last_result = Cell::new(None);
            let targets: Vec<TargetPoint> = (0..200_000)
                .map(|_| random_target(&mut rng, &values))
                .collect();
            let mut sink = 0u64;
            let t = std::time::Instant::now();
            for target in &targets {
                sink = sink.wrapping_add(tree.search(*target, &last_result) as u64);
            }
            let flat_ns = t.elapsed().as_nanos() as f64 / targets.len() as f64;
            let mut last: Option<Leaf<u32>> = None;
            let t = std::time::Instant::now();
            for target in &targets {
                let arr = target.to_parameter_array();
                let candidate = last.map(|leaf| (leaf, node_distance(&leaf.parameter_space, &arr)));
                let (leaf, _) = root.search(&arr, candidate);
                last = Some(leaf);
                sink = sink.wrapping_add(leaf.value as u64);
            }
            let tree_ns = t.elapsed().as_nanos() as f64 / targets.len() as f64;
            let mut last: Option<Leaf<u32>> = None;
            let t = std::time::Instant::now();
            for target in &targets {
                let leaf = reference_search(&root, &target.to_parameter_array(), last);
                last = Some(leaf);
                sink = sink.wrapping_add(leaf.value as u64);
            }
            let ref_ns = t.elapsed().as_nanos() as f64 / targets.len() as f64;
            println!(
                "RTree n={n}: flat {flat_ns:.1} ns/search, build tree {tree_ns:.1} ns/search, recursion it replaced {ref_ns:.1} ns/search; sink {sink}"
            );
        }
    }

    /// Full 16-probe `Sampler::sample_segment`s (negative quart coords,
    /// non-zero `quart_y`, repeated passes) match scalar `Sampler::sample`
    /// exactly on the overworld and nether climate fields, and on a sampler
    /// whose temperature graph the batch evaluator declines (`final_density`
    /// reaches `Interpolated`/`Beardifier` nodes), where the segment must
    /// fall back to direct scalar `sample` per probe.
    #[test]
    fn sampler_segment_matches_scalar_sample() {
        let zero = TargetPoint {
            temperature: 0,
            humidity: 0,
            continentalness: 0,
            erosion: 0,
            depth: 0,
            weirdness: 0,
        };
        for preset in ["minecraft:overworld", "minecraft:nether"] {
            let rs = crate::random_state::RandomState::create(preset, 332303982);
            let sampler = Sampler::from_router(rs.router());
            for _pass in 0..2 {
                for quart_y in [-16, 0, 16] {
                    for start_x in [-100, -7, 0, 12_345] {
                        let probes: Vec<(i32, i32)> =
                            (0..16).map(|i| (start_x + i, -999)).collect();
                        let mut out = [zero; 16];
                        sampler.sample_segment(quart_y, &probes, &mut out);
                        for (lane, &(qx, qz)) in probes.iter().enumerate() {
                            assert_eq!(
                                out[lane],
                                sampler.sample(qx, quart_y, qz),
                                "{preset} pass {_pass} quart_y {quart_y} probe ({qx},{qz})"
                            );
                        }
                    }
                }
            }
        }
        // Unsupported graph: `final_density` is declined by `try_eval_batch16`,
        // so every segment takes the direct scalar fallback.
        let rs = crate::random_state::RandomState::create("minecraft:overworld", 332303982);
        let mut sampler = Sampler::from_router(rs.router());
        sampler.temperature = rs.router().fields["final_density"].clone();
        let probes: Vec<(i32, i32)> = (0..16).map(|i| (-100 + i, 999)).collect();
        let mut out = [zero; 16];
        sampler.sample_segment(0, &probes, &mut out);
        for (lane, &(qx, qz)) in probes.iter().enumerate() {
            assert_eq!(
                out[lane],
                sampler.sample(qx, 0, qz),
                "unsupported probe ({qx},{qz})"
            );
        }
    }
}
