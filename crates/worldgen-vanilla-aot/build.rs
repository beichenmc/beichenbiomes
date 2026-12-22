//! Compile-time JSON -> Rust AOT transpiler for the vanilla 26.3 Overworld
//! and Nether density functions (`overworld/final_density`,
//! `overworld/preliminary_surface_level`, `overworld/ore_vein/*`, and
//! `nether` `final_density`).

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum UnaryKind {
    Abs, Square, Cube, Sqrt, HalfNegative, QuarterNegative,
    Reciprocal, Negate, Squeeze, Log, Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BinaryKind { Add, Sub, Mul, Div, Min, Max }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Axis { X, Y, Z }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TilingMode { ClampToEdge, Repeat, MirroredRepeat }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ShiftKind { Shift, ShiftA, ShiftB }

#[derive(Clone, Debug)]
struct Spline {
    coordinate: u32,
    locations: Vec<f32>,
    values: Vec<SplineValue>,
    derivatives: Vec<f32>,
}

#[derive(Clone, Debug)]
enum SplineValue {
    Constant(f32),
    Multi(Box<Spline>),
}

#[derive(Clone, Debug)]
enum Node {
    Constant(f32),
    Unary(UnaryKind, u32),
    Binary(BinaryKind, u32, u32),
    BinaryConst(BinaryKind, u32, f32, bool),
    Clamp { input: u32, min: f32, max: f32 },
    Lerp { alpha: u32, first: u32, second: u32 },
    Gradient {
        axis: Axis, tiling: TilingMode,
        from_coordinate: i32, to_coordinate: i32,
        from_value: f32, to_value: f32,
    },
    Slice { axis: Axis, coordinate: i32, input: u32 },
    Noise {
        noise_id: usize, xz_scale: f64, y_scale: f64,
        shift_x: Option<u32>, shift_z: Option<u32>,
    },
    Shift { kind: ShiftKind, noise_id: usize },
    BlendAlpha,
    BlendOffset,
    Beardifier,
    BlendDensity(u32),
    RangeChoice {
        input: u32, min_inclusive: f32, max_exclusive: f32,
        when_in_range: u32, when_out_of_range: u32,
    },
    IntervalSelect { input: u32, thresholds: Vec<f32>, functions: Vec<u32> },
    Spline(Box<Spline>),
    Cache(u32),
    Interpolated { input: u32, cell_size_xz: i32, cell_size_y: i32 },
    FindTopSurface { density: u32, upper_bound: u32, lower_bound: i32, cell_height: i32 },
    OldBlendedNoise { y_scale: f64, smear_scale_multiplier: f64 },
}

fn compute_normal_noise_range_max(v: &Value) -> f32 {
    let base_amplitude = v.get("base_amplitude").and_then(|x| x.as_f64()).unwrap_or(1.0);
    let base_octave = v.get("base_octave").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
    let mods: Vec<f64> = v
        .get("amplitude_modifiers")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().map(|x| x.as_f64().unwrap()).collect())
        .unwrap_or_default();
    let octave_count = v
        .get("octave_count")
        .and_then(|x| x.as_i64())
        .map(|x| x as i32)
        .unwrap_or_else(|| if mods.is_empty() { 1 } else { mods.len() as i32 });
    let norm_mode = v.get("normalize").and_then(|x| x.as_str()).unwrap_or("enabled");

    let normalize = norm_mode != "disabled";
    let mut frequency = 2.0f64.powi(base_octave);
    let mut amplitude = base_amplitude;
    if normalize {
        amplitude *= 0.5f64.powf(-(octave_count as f64 - 1.0))
            / (0.5f64.powf(-(octave_count as f64)) - 1.0);
    }
    let mut octaves: Vec<(f64, f64)> = Vec::new();
    for i in 0..octave_count {
        let m = if mods.is_empty() { 1.0 } else { mods[i as usize] };
        if m != 0.0 {
            octaves.push((frequency, amplitude * m));
        }
        frequency *= 2.0;
        amplitude *= 0.5;
    }
    let target_amplitude: f64 = octaves.iter().map(|&(_, a)| a.abs()).sum();
    let mut variance = 0.0f64;
    for &(_, a) in &octaves {
        let dev = 0.2702247831245211 * a.abs();
        variance += dev * dev;
    }
    let input_dev = variance.sqrt();
    let mut norm_factor = if input_dev == 0.0 {
        0.0
    } else {
        (target_amplitude * 0.3333333333333333) / (input_dev * 2.0f64.sqrt())
    };
    if norm_mode == "legacy" && norm_factor != 0.0 {
        let (mut min_o, mut max_o) = (i32::MAX, i32::MIN);
        for i in 0..octave_count {
            let m = if mods.is_empty() { 1.0 } else { mods[i as usize] };
            if m != 0.0 {
                min_o = min_o.min(i);
                max_o = max_o.max(i);
            }
        }
        let span = max_o.wrapping_sub(min_o);
        let expected_dev = 0.1 * (1.0 + 1.0 / (span as f64 + 1.0));
        norm_factor = base_amplitude * 0.5 * 0.3333333333333333 / expected_dev;
    }
    let mut total = 0.0f32;
    for &(_, a) in &octaves {
        let vf = (norm_factor * a) as f32;
        total += 2.0f32 * vf.abs();
        total += 2.0f32 * vf.abs();
    }
    total
}

fn compute_blended_noise_range_max(y_scale: f64, smear_scale_multiplier: f64) -> f32 {
    let y_mult = 684.412 * y_scale;
    let fudge_base = y_mult * smear_scale_multiplier;
    let max_val = 0.9999847412109375f64;
    let mut sum_amp = 0.0f64;
    let mut a = 1.0f64;
    for _ in 0..16 { sum_amp += a; a *= 0.5; }
    let scale = max_val / sum_amp;
    let mut total = 0.0f32;
    let mut freq = 2.0f64.powi(-15);
    let mut amp = 1.0f64;
    for _ in 0..16 {
        let fudge = fudge_base * freq;
        let r = (fudge.abs() + 2.0) as f32;
        total += r * ((amp * scale) as f32).abs();
        freq *= 2.0;
        amp *= 0.5;
    }
    total
}

struct Graph {
    nodes: Vec<Node>,
    min_v: Vec<f32>,
    max_v: Vec<f32>,
    y_inv: Vec<bool>,
    root: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum NodeKey {
    Constant(u32),
    Unary(UnaryKind, u32),
    Binary(BinaryKind, u32, u32),
    BinaryConst(BinaryKind, u32, u32, bool),
    Clamp(u32, u32, u32),
    Lerp(u32, u32, u32),
    Gradient(Axis, TilingMode, i32, i32, u32, u32),
    Slice(Axis, i32, u32),
    Noise(usize, u64, u64, Option<u32>, Option<u32>),
    Shift(ShiftKind, usize),
    BlendAlpha,
    BlendOffset,
    Beardifier,
    RangeChoice(u32, u32, u32, u32, u32),
    IntervalSelect(u32, Vec<u32>, Vec<u32>),
    Interpolated(u32, i32, i32),
    FindTopSurface(u32, u32, i32, i32),
    OldBlendedNoise(u64, u64),
}

fn node_key(n: &Node) -> Option<NodeKey> {
    Some(match n {
        Node::Constant(c) => NodeKey::Constant(c.to_bits()),
        Node::Unary(k, a) => NodeKey::Unary(*k, *a),
        Node::Binary(k, a, b) => NodeKey::Binary(*k, *a, *b),
        Node::BinaryConst(k, o, c, l) => NodeKey::BinaryConst(*k, *o, c.to_bits(), *l),
        Node::Clamp { input, min, max } => NodeKey::Clamp(*input, min.to_bits(), max.to_bits()),
        Node::Lerp { alpha, first, second } => NodeKey::Lerp(*alpha, *first, *second),
        Node::Gradient { axis, tiling, from_coordinate, to_coordinate, from_value, to_value } => {
            NodeKey::Gradient(*axis, *tiling, *from_coordinate, *to_coordinate, from_value.to_bits(), to_value.to_bits())
        }
        Node::Slice { axis, coordinate, input } => NodeKey::Slice(*axis, *coordinate, *input),
        Node::Noise { noise_id, xz_scale, y_scale, shift_x, shift_z } => {
            NodeKey::Noise(*noise_id, xz_scale.to_bits(), y_scale.to_bits(), *shift_x, *shift_z)
        }
        Node::Shift { kind, noise_id } => NodeKey::Shift(*kind, *noise_id),
        Node::BlendAlpha => NodeKey::BlendAlpha,
        Node::BlendOffset => NodeKey::BlendOffset,
        Node::Beardifier => NodeKey::Beardifier,
        Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } => {
            NodeKey::RangeChoice(*input, min_inclusive.to_bits(), max_exclusive.to_bits(), *when_in_range, *when_out_of_range)
        }
        Node::IntervalSelect { input, thresholds, functions } => {
            NodeKey::IntervalSelect(*input, thresholds.iter().map(|t| t.to_bits()).collect(), functions.clone())
        }
        Node::Interpolated { input, cell_size_xz, cell_size_y } => NodeKey::Interpolated(*input, *cell_size_xz, *cell_size_y),
        Node::FindTopSurface { density, upper_bound, lower_bound, cell_height } => {
            NodeKey::FindTopSurface(*density, *upper_bound, *lower_bound, *cell_height)
        }
        Node::OldBlendedNoise { y_scale, smear_scale_multiplier } => {
            NodeKey::OldBlendedNoise(y_scale.to_bits(), smear_scale_multiplier.to_bits())
        }
        Node::Spline(_) | Node::Cache(_) | Node::BlendDensity(_) => return None,
    })
}

struct Compiler<'a> {
    density_json: &'a BTreeMap<String, Value>,
    noise_ranges: &'a BTreeMap<String, f32>,
    noise_table: &'a mut Vec<String>,
    noise_ids: &'a mut HashMap<String, usize>,
    nodes: Vec<Node>,
    named: HashMap<String, u32>,
    dedup: HashMap<NodeKey, u32>,
}

fn canon(id: &str) -> String {
    if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") }
}

fn ty_name(t: &str) -> &str { t.strip_prefix("minecraft:").unwrap_or(t) }

fn is_zero_reference(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.strip_prefix("minecraft:").unwrap_or(s) == "zero",
        _ => false,
    }
}

impl<'a> Compiler<'a> {
    fn new(
        density_json: &'a BTreeMap<String, Value>,
        noise_ranges: &'a BTreeMap<String, f32>,
        noise_table: &'a mut Vec<String>,
        noise_ids: &'a mut HashMap<String, usize>,
    ) -> Self {
        Self {
            density_json, noise_ranges, noise_table, noise_ids,
            nodes: Vec::new(), named: HashMap::new(), dedup: HashMap::new(),
        }
    }

    fn push(&mut self, n: Node) -> u32 {
        // Exact algebraic folding & wrapper elision for unblended AOT graphs.
        let n = match n {
            Node::BlendAlpha => Node::Constant(1.0),
            Node::BlendOffset => Node::Constant(0.0),
            Node::BlendDensity(inner) | Node::Cache(inner) => return inner,
            Node::Lerp { alpha, first, second } => match self.nodes[alpha as usize] {
                Node::Constant(a) if a == 0.0 => return first,
                Node::Constant(a) if a == 1.0 => return second,
                _ => Node::Lerp { alpha, first, second },
            },
            Node::Unary(kind, a) => match self.nodes[a as usize] {
                Node::Constant(c) => Node::Constant(unary_apply(kind, c)),
                _ => Node::Unary(kind, a),
            },
            Node::BinaryConst(BinaryKind::Mul, other, c, _) if c == 1.0 => return other,
            other => other,
        };
        if let Some(key) = node_key(&n) {
            if let Some(&existing) = self.dedup.get(&key) {
                return existing;
            }
            let i = self.nodes.len() as u32;
            self.nodes.push(n);
            self.dedup.insert(key, i);
            return i;
        }
        let i = self.nodes.len() as u32;
        self.nodes.push(n);
        i
    }

    fn intern_noise(&mut self, v: &Value) -> usize {
        let id = canon(v.as_str().expect("noise id string"));
        if let Some(&idx) = self.noise_ids.get(&id) { return idx; }
        let idx = self.noise_table.len();
        self.noise_table.push(id.clone());
        self.noise_ids.insert(id, idx);
        idx
    }

    fn compile_named(&mut self, name: &str) -> u32 {
        let key = canon(name);
        if let Some(&idx) = self.named.get(&key) { return idx; }
        let json = self.density_json.get(&key).unwrap_or_else(|| panic!("unknown df {key}")).clone();
        let idx = self.compile_value(&json);
        self.named.insert(key, idx);
        idx
    }

    fn compile_value(&mut self, v: &Value) -> u32 {
        if let Some(n) = v.as_f64() { return self.push(Node::Constant(n as f32)); }
        if let Some(s) = v.as_str() { return self.compile_named(s); }
        let t = ty_name(v["type"].as_str().expect("density type"));
        match t {
            "constant" => self.push(Node::Constant(v["value"].as_f64().unwrap() as f32)),
            "abs" => self.unary(UnaryKind::Abs, v),
            "square" => self.unary(UnaryKind::Square, v),
            "cube" => self.unary(UnaryKind::Cube, v),
            "sqrt" => self.unary(UnaryKind::Sqrt, v),
            "half_negative" => self.unary(UnaryKind::HalfNegative, v),
            "quarter_negative" => self.unary(UnaryKind::QuarterNegative, v),
            "reciprocal" => self.unary(UnaryKind::Reciprocal, v),
            "negate" => self.unary(UnaryKind::Negate, v),
            "squeeze" => self.unary(UnaryKind::Squeeze, v),
            "log" => self.unary(UnaryKind::Log, v),
            "sign" => self.unary(UnaryKind::Sign, v),
            "add" => self.binary(BinaryKind::Add, v),
            "sub" => self.binary(BinaryKind::Sub, v),
            "mul" => self.binary(BinaryKind::Mul, v),
            "div" => self.binary(BinaryKind::Div, v),
            "min" => self.binary(BinaryKind::Min, v),
            "max" => self.binary(BinaryKind::Max, v),
            "clamp" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Clamp { input, min: v["min"].as_f64().unwrap() as f32, max: v["max"].as_f64().unwrap() as f32 })
            }
            "lerp" => {
                let alpha = self.compile_value(&v["alpha"]);
                let first = self.compile_value(&v["first"]);
                let second = self.compile_value(&v["second"]);
                self.push(Node::Lerp { alpha, first, second })
            }
            "gradient" => {
                let axis = match v["axis"].as_str().unwrap() { "x" => Axis::X, "y" => Axis::Y, "z" => Axis::Z, o => panic!("{o}") };
                let tiling = match v.get("tiling").and_then(|t| t.as_str()) {
                    None | Some("clamp_to_edge") => TilingMode::ClampToEdge,
                    Some("repeat") => TilingMode::Repeat,
                    Some("mirrored_repeat") => TilingMode::MirroredRepeat,
                    Some(o) => panic!("{o}"),
                };
                self.push(Node::Gradient {
                    axis, tiling,
                    from_coordinate: v["from_coordinate"].as_i64().unwrap() as i32,
                    to_coordinate: v["to_coordinate"].as_i64().unwrap() as i32,
                    from_value: v["from_value"].as_f64().unwrap() as f32,
                    to_value: v["to_value"].as_f64().unwrap() as f32,
                })
            }
            "slice" => {
                let input = self.compile_value(&v["input"]);
                let axis = match v["axis"].as_str().unwrap() { "x" => Axis::X, "y" => Axis::Y, "z" => Axis::Z, o => panic!("{o}") };
                self.push(Node::Slice { axis, coordinate: v["coordinate"].as_i64().unwrap() as i32, input })
            }
            "interpolated" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: v["cell_size_xz"].as_i64().unwrap() as i32,
                    cell_size_y: v["cell_size_y"].as_i64().unwrap() as i32,
                })
            }
            "upscale" => {
                let input = self.compile_value(&v["input"]);
                let cx = v["x"]["cell_size"].as_i64().unwrap() as i32;
                let cy = v["y"]["cell_size"].as_i64().unwrap() as i32;
                let cz = v["z"]["cell_size"].as_i64().unwrap() as i32;
                assert_eq!(cx, cz, "asymmetric upscale x/z cell_size unsupported in AOT");
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: cx,
                    cell_size_y: cy,
                })
            }
            "cache" => { let input = self.compile_value(&v["input"]); self.push(Node::Cache(input)) }
            "blend_alpha" => self.push(Node::BlendAlpha),
            "blend_offset" => self.push(Node::BlendOffset),
            "blend_density" => { let input = self.compile_value(&v["input"]); self.push(Node::BlendDensity(input)) }
            "beardifier" => self.push(Node::Beardifier),
            "noise" => {
                let noise_id = self.intern_noise(&v["noise"]);
                let xz_scale = v["xz_scale"].as_f64().unwrap();
                let y_scale = v["y_scale"].as_f64().unwrap();
                let shift_x = self.optional_shift(v.get("shift_x"));
                let shift_z = self.optional_shift(v.get("shift_z"));
                self.push(Node::Noise { noise_id, xz_scale, y_scale, shift_x, shift_z })
            }
            "shift" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::Shift, noise_id }) }
            "shift_a" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::ShiftA, noise_id }) }
            "shift_b" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::ShiftB, noise_id }) }
            "range_choice" => {
                let input = self.compile_value(&v["input"]);
                let when_in_range = self.compile_value(&v["when_in_range"]);
                let when_out_of_range = self.compile_value(&v["when_out_of_range"]);
                self.push(Node::RangeChoice {
                    input,
                    min_inclusive: v["min_inclusive"].as_f64().unwrap() as f32,
                    max_exclusive: v["max_exclusive"].as_f64().unwrap() as f32,
                    when_in_range, when_out_of_range,
                })
            }
            "interval_select" => {
                let input = self.compile_value(&v["input"]);
                let thresholds = v["thresholds"].as_array().unwrap().iter().map(|t| t.as_f64().unwrap() as f32).collect();
                let functions = v["functions"].as_array().unwrap().iter().map(|f| self.compile_value(f)).collect();
                self.push(Node::IntervalSelect { input, thresholds, functions })
            }
            "spline" => { let s = self.compile_spline(&v["spline"]); self.push(Node::Spline(Box::new(s))) }
            "old_blended_noise" => self.push(Node::OldBlendedNoise {
                y_scale: v["y_scale"].as_f64().unwrap(),
                smear_scale_multiplier: v["smear_scale_multiplier"].as_f64().unwrap(),
            }),
            "find_top_surface" => {
                let density = self.compile_value(&v["density"]);
                let upper_bound = self.compile_value(&v["upper_bound"]);
                self.push(Node::FindTopSurface {
                    density, upper_bound,
                    lower_bound: v["lower_bound"].as_i64().unwrap() as i32,
                    cell_height: v["cell_height"].as_i64().unwrap() as i32,
                })
            }
            other => panic!("unsupported overworld AOT density type: {other}"),
        }
    }

    fn optional_shift(&mut self, v: Option<&Value>) -> Option<u32> {
        let v = v?;
        if is_zero_reference(v) { return None; }
        let idx = self.compile_value(v);
        match self.nodes[idx as usize] { Node::Constant(c) if c == 0.0 => None, _ => Some(idx) }
    }

    fn unary(&mut self, kind: UnaryKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        self.push(Node::Unary(kind, input))
    }

    fn binary(&mut self, kind: BinaryKind, v: &Value) -> u32 {
        let (left_v, right_v) = (&v["left"], &v["right"]);
        match (left_v.as_f64(), right_v.as_f64()) {
            (Some(c), _) => {
                let other = self.compile_value(right_v);
                self.push(Node::BinaryConst(kind, other, c as f32, true))
            }
            (None, Some(c)) => {
                let other = self.compile_value(left_v);
                if kind == BinaryKind::Div {
                    return self.push(Node::BinaryConst(BinaryKind::Mul, other, 1.0 / c as f32, false));
                }
                self.push(Node::BinaryConst(kind, other, c as f32, false))
            }
            (None, None) => {
                let a = self.compile_value(left_v);
                let b = self.compile_value(right_v);
                self.push(Node::Binary(kind, a, b))
            }
        }
    }

    fn compile_spline(&mut self, v: &Value) -> Spline {
        let coordinate = self.compile_value(&v["coordinate"]);
        let (mut locations, mut values, mut derivatives) = (Vec::new(), Vec::new(), Vec::new());
        for p in v["points"].as_array().unwrap() {
            locations.push(p["location"].as_f64().unwrap() as f32);
            derivatives.push(p["derivative"].as_f64().unwrap() as f32);
            let val = &p["value"];
            if val.is_object() && val.get("coordinate").is_some() {
                values.push(SplineValue::Multi(Box::new(self.compile_spline(val))));
            } else {
                values.push(SplineValue::Constant(val.as_f64().unwrap() as f32));
            }
        }
        Spline { coordinate, locations, values, derivatives }
    }

    fn finish(self, root: u32) -> Graph {
        let n = self.nodes.len();
        let (mut min_v, mut max_v, mut y_inv) = (vec![0.0f32; n], vec![0.0f32; n], vec![false; n]);
        for i in 0..n {
            let (lo, hi) = compute_node_bounds(&self.nodes[i], &min_v, &max_v, self.noise_table, self.noise_ranges);
            min_v[i] = lo; max_v[i] = hi;
            y_inv[i] = compute_y_inv(&self.nodes[i], &y_inv);
        }
        Graph { nodes: self.nodes, min_v, max_v, y_inv, root }
    }
}

fn compute_y_inv(node: &Node, y_inv: &[bool]) -> bool {
    match node {
        Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset => true,
        Node::Gradient { axis, .. } => !matches!(axis, Axis::Y),
        Node::Slice { axis: Axis::Y, .. } => true,
        Node::Slice { input, .. } | Node::Cache(input) | Node::Unary(_, input)
        | Node::BinaryConst(_, input, _, _) | Node::Clamp { input, .. }
        | Node::BlendDensity(input) => y_inv[*input as usize],
        Node::Binary(_, a, b) => y_inv[*a as usize] && y_inv[*b as usize],
        Node::Lerp { alpha, first, second } => y_inv[*alpha as usize] && y_inv[*first as usize] && y_inv[*second as usize],
        Node::Noise { y_scale, shift_x, shift_z, .. } => {
            *y_scale == 0.0 && shift_x.map_or(true, |s| y_inv[s as usize]) && shift_z.map_or(true, |s| y_inv[s as usize])
        }
        Node::Shift { kind, .. } => !matches!(kind, ShiftKind::Shift),
        Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
            y_inv[*input as usize] && y_inv[*when_in_range as usize] && y_inv[*when_out_of_range as usize]
        }
        Node::IntervalSelect { input, functions, .. } => y_inv[*input as usize] && functions.iter().all(|&f| y_inv[f as usize]),
        Node::Spline(s) => spline_y_inv(s, y_inv),
        Node::Beardifier | Node::Interpolated { .. } | Node::FindTopSurface { .. } | Node::OldBlendedNoise { .. } => false,
    }
}

fn spline_y_inv(s: &Spline, y_inv: &[bool]) -> bool {
    y_inv[s.coordinate as usize] && s.values.iter().all(|v| match v {
        SplineValue::Constant(_) => true,
        SplineValue::Multi(inner) => spline_y_inv(inner, y_inv),
    })
}

fn unary_apply(kind: UnaryKind, input: f32) -> f32 {
    match kind {
        UnaryKind::Abs => input.abs(),
        UnaryKind::Square => input * input,
        UnaryKind::Cube => input * input * input,
        UnaryKind::Sqrt => input.sqrt(),
        UnaryKind::HalfNegative => if input > 0.0 { input } else { input * 0.5 },
        UnaryKind::QuarterNegative => if input > 0.0 { input } else { input * 0.25 },
        UnaryKind::Reciprocal => 1.0 / input,
        UnaryKind::Negate => -input,
        UnaryKind::Squeeze => { let c = input.clamp(-1.0, 1.0); c / 2.0 - c * c * c / 24.0 }
        UnaryKind::Log => if input > 0.0 { input.ln().max(0.0) } else { 0.0 },
        UnaryKind::Sign => if input == 0.0 { 0.0 } else if input > 0.0 { 1.0 } else { -1.0 },
    }
}

fn mul_bounds(min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    let lo = (min1 * min2).min(min1 * max2).min(max1 * min2).min(max1 * max2);
    let hi = (min1 * min2).max(min1 * max2).max(max1 * min2).max(max1 * max2);
    (lo, hi)
}

fn binary_bounds(kind: BinaryKind, min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    match kind {
        BinaryKind::Add => (min1 + min2, max1 + max2),
        BinaryKind::Sub => (min1 - max2, max1 - min2),
        BinaryKind::Mul => mul_bounds(min1, max1, min2, max2),
        BinaryKind::Div => if min2 > 0.0 || max2 < 0.0 { mul_bounds(min1, max1, 1.0 / max2, 1.0 / min2) } else { (f32::NEG_INFINITY, f32::INFINITY) },
        BinaryKind::Min => (min1.min(min2), max1.min(max2)),
        BinaryKind::Max => (min1.max(min2), max1.max(max2)),
    }
}

fn spline_bounds(s: &Spline) -> (f32, f32) {
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for v in &s.values {
        let (a, b) = match v { SplineValue::Constant(c) => (*c, *c), SplineValue::Multi(inner) => spline_bounds(inner) };
        lo = lo.min(a); hi = hi.max(b);
    }
    (lo, hi)
}

fn compute_node_bounds(n: &Node, min_v: &[f32], max_v: &[f32], noise_table: &[String], noise_ranges: &BTreeMap<String, f32>) -> (f32, f32) {
    let inf = f32::INFINITY;
    match n {
        Node::Constant(c) => (*c, *c),
        Node::Unary(kind, input) => {
            let (lo, hi) = (min_v[*input as usize], max_v[*input as usize]);
            match kind {
                UnaryKind::Abs => { let (a, b) = (lo.abs(), hi.abs()); if lo <= 0.0 && hi >= 0.0 { (0.0, a.max(b)) } else { (a.min(b), a.max(b)) } }
                UnaryKind::Square => { let (a, b) = (lo * lo, hi * hi); if lo <= 0.0 && hi >= 0.0 { (0.0, a.max(b)) } else { (a.min(b), a.max(b)) } }
                UnaryKind::Cube => (lo * lo * lo, hi * hi * hi),
                UnaryKind::Sqrt => { let (a, b) = (lo.max(0.0).sqrt(), hi.max(0.0).sqrt()); (a.min(b), a.max(b)) }
                UnaryKind::HalfNegative => (lo.min(lo * 0.5), hi.max(hi * 0.5)),
                UnaryKind::QuarterNegative => (lo.min(lo * 0.25), hi.max(hi * 0.25)),
                UnaryKind::Reciprocal => (-inf, inf),
                UnaryKind::Negate => (-hi, -lo),
                UnaryKind::Squeeze => { let (a, b) = (unary_apply(UnaryKind::Squeeze, lo), unary_apply(UnaryKind::Squeeze, hi)); (a.min(b), a.max(b)) }
                UnaryKind::Log => (unary_apply(UnaryKind::Log, lo), unary_apply(UnaryKind::Log, hi)),
                UnaryKind::Sign => (-1.0, 1.0),
            }
        }
        Node::Binary(kind, a, b) => binary_bounds(*kind, min_v[*a as usize], max_v[*a as usize], min_v[*b as usize], max_v[*b as usize]),
        Node::BinaryConst(kind, other, c, value_is_left) => {
            let (min1, max1, min2, max2) = if *value_is_left { (*c, *c, min_v[*other as usize], max_v[*other as usize]) } else { (min_v[*other as usize], max_v[*other as usize], *c, *c) };
            binary_bounds(*kind, min1, max1, min2, max2)
        }
        Node::Clamp { input, min, max } => (min_v[*input as usize].max(*min).min(*max), max_v[*input as usize].max(*min).min(*max)),
        Node::Lerp { first, second, .. } => (min_v[*first as usize].min(min_v[*second as usize]), max_v[*first as usize].max(max_v[*second as usize])),
        Node::Gradient { from_value, to_value, .. } => (from_value.min(*to_value), from_value.max(*to_value)),
        Node::Slice { input, .. } | Node::BlendDensity(input) | Node::Cache(input) | Node::Interpolated { input, .. } => (min_v[*input as usize], max_v[*input as usize]),
        Node::Noise { noise_id, .. } => { let m = noise_ranges[&noise_table[*noise_id]]; (-m, m) }
        Node::Shift { noise_id, .. } => { let m = noise_ranges[&noise_table[*noise_id]] * 4.0; (-m, m) }
        Node::BlendAlpha => (0.0, 1.0),
        Node::BlendOffset | Node::Beardifier => (-inf, inf),
        Node::RangeChoice { when_in_range, when_out_of_range, .. } => (min_v[*when_in_range as usize].min(min_v[*when_out_of_range as usize]), max_v[*when_in_range as usize].max(max_v[*when_out_of_range as usize])),
        Node::IntervalSelect { functions, .. } => (functions.iter().map(|&f| min_v[f as usize]).fold(inf, f32::min), functions.iter().map(|&f| max_v[f as usize]).fold(f32::NEG_INFINITY, f32::max)),
        Node::Spline(s) => spline_bounds(s),
        Node::FindTopSurface { lower_bound, .. } => (*lower_bound as f32, inf),
        Node::OldBlendedNoise { y_scale, smear_scale_multiplier } => { let m = compute_blended_noise_range_max(*y_scale, *smear_scale_multiplier); (-m, m) }
    }
}

fn f32_lit(v: f32) -> String { format!("f32::from_bits({:#010x}_u32)", v.to_bits()) }
fn f64_lit(v: f64) -> String { format!("f64::from_bits({:#018x}_u64)", v.to_bits()) }

struct SliceCodegen<'a> {
    g: &'a Graph,
    yinv_slot: HashMap<u32, usize>,
    yvar_slot: HashMap<u32, usize>,
    col_noise_slot: HashMap<(usize, u64, u64), usize>,
    col_noise_list: Vec<(usize, f64, f64)>,
    col_deep_only: Vec<bool>,
    col_arm_filter: Vec<Option<(usize, Option<f32>, Option<f32>)>>,
    has_blended: bool,
    fn_nodes: Vec<u32>,
}

impl<'a> SliceCodegen<'a> {
    fn analyze(g: &'a Graph, root: u32) -> Self {
        let mut ref_count = vec![0usize; g.nodes.len()];
        let mut visited = vec![false; g.nodes.len()];
        fn visit(g: &Graph, idx: u32, rc: &mut [usize], vis: &mut [bool]) {
            rc[idx as usize] += 1;
            if vis[idx as usize] { return; }
            vis[idx as usize] = true;
            match &g.nodes[idx as usize] {
                Node::Unary(_, a) | Node::BinaryConst(_, a, _, _) | Node::Clamp { input: a, .. }
                | Node::Slice { input: a, .. } | Node::BlendDensity(a) | Node::Cache(a)
                | Node::Interpolated { input: a, .. } => visit(g, *a, rc, vis),
                Node::Binary(_, a, b) => { visit(g, *a, rc, vis); visit(g, *b, rc, vis); }
                Node::Lerp { alpha, first, second } => { visit(g, *alpha, rc, vis); visit(g, *first, rc, vis); visit(g, *second, rc, vis); }
                Node::Noise { shift_x, shift_z, .. } => {
                    if let Some(sx) = shift_x { visit(g, *sx, rc, vis); }
                    if let Some(sz) = shift_z { visit(g, *sz, rc, vis); }
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    visit(g, *input, rc, vis); visit(g, *when_in_range, rc, vis); visit(g, *when_out_of_range, rc, vis);
                }
                Node::IntervalSelect { input, functions, .. } => {
                    visit(g, *input, rc, vis);
                    for &f in functions { visit(g, f, rc, vis); }
                }
                Node::Spline(s) => {
                    fn visit_sp(g: &Graph, s: &Spline, rc: &mut [usize], vis: &mut [bool]) {
                        visit(g, s.coordinate, rc, vis);
                        for v in &s.values { if let SplineValue::Multi(inner) = v { visit_sp(g, inner, rc, vis); } }
                    }
                    visit_sp(g, s, rc, vis);
                }
                Node::FindTopSurface { density, upper_bound, .. } => { visit(g, *density, rc, vis); visit(g, *upper_bound, rc, vis); }
                _ => {}
            }
        }
        visit(g, root, &mut ref_count, &mut visited);

        let (mut yinv_slot, mut yvar_slot) = (HashMap::new(), HashMap::new());
        let (mut col_noise_slot, mut col_noise_list) = (HashMap::new(), Vec::new());
        let mut has_blended = false;
        let mut fn_nodes = Vec::new();
        for i in 0..g.nodes.len() {
            if !visited[i] { continue; }
            let idx = i as u32;
            let node = &g.nodes[i];
            if matches!(node, Node::OldBlendedNoise { .. }) { has_blended = true; }
            if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = node {
                if *y_scale != 0.0 {
                    let key = (*noise_id, xz_scale.to_bits(), y_scale.to_bits());
                    if !col_noise_slot.contains_key(&key) {
                        col_noise_slot.insert(key, col_noise_list.len());
                        col_noise_list.push((*noise_id, *xz_scale, *y_scale));
                    }
                }
            }
            let is_trivial = matches!(node, Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::Gradient { .. });
            if g.y_inv[i] && !is_trivial {
                if matches!(node, Node::Cache(_) | Node::Spline(_) | Node::Noise { .. } | Node::Shift { .. }) || ref_count[i] > 1 {
                    yinv_slot.insert(idx, yinv_slot.len());
                    fn_nodes.push(idx);
                }
            } else if !g.y_inv[i] && !is_trivial && (matches!(node, Node::Cache(_)) || ref_count[i] > 1) {
                yvar_slot.insert(idx, yvar_slot.len());
                fn_nodes.push(idx);
            }
        }

        // Classify `deep_only` (reachable exclusively under `RangeChoice(sloped_cheese, -1e6, 1.5625)`'s
        // `when_out_of_range` arm) and `col_arm_filter` (exclusively inside one `IntervalSelect` arm).
        let ncn = col_noise_list.len();
        let mut col_deep_only = vec![false; ncn];
        let mut col_arm_filter: Vec<Option<(usize, Option<f32>, Option<f32>)>> = vec![None; ncn];
        if ncn > 0 && ncn <= 32 {
            let sc_node = (0..g.nodes.len()).find(|&i| {
                visited[i]
                    && matches!(g.nodes[i], Node::Binary(BinaryKind::Add, _, b) if matches!(g.nodes[b as usize], Node::OldBlendedNoise { .. }))
            }).map(|i| i as u32);
            let unwrap_node = |mut u: u32| -> u32 {
                loop {
                    match g.nodes[u as usize] {
                        Node::Cache(inner) | Node::BlendDensity(inner) => u = inner,
                        _ => return u,
                    }
                }
            };
            if let Some(sc_idx) = sc_node {
                let mut reach_shallow = vec![false; g.nodes.len()];
                let mut reach_deep = vec![false; g.nodes.len()];
                let mut dummy_rc = vec![0usize; g.nodes.len()];
                for i in 0..g.nodes.len() {
                    if !visited[i] { continue; }
                    if let Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } = g.nodes[i] {
                        if unwrap_node(input) == sc_idx
                            && min_inclusive == -1_000_000.0f32
                            && max_exclusive == 1.5625f32
                        {
                            visit(g, when_in_range, &mut dummy_rc, &mut reach_shallow);
                            visit(g, when_out_of_range, &mut dummy_rc, &mut reach_deep);
                        }
                    }
                }
                for s in 0..ncn {
                    let mut seen_deep = false;
                    let mut seen_shallow = false;
                    for i in 0..g.nodes.len() {
                        if !visited[i] { continue; }
                        if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = g.nodes[i] {
                            if y_scale != 0.0 && col_noise_slot.get(&(noise_id, xz_scale.to_bits(), y_scale.to_bits())) == Some(&s) {
                                if reach_deep[i] { seen_deep = true; }
                                if reach_shallow[i] { seen_shallow = true; }
                            }
                        }
                    }
                    col_deep_only[s] = seen_deep && !seen_shallow;
                }
            }
            let mut slot_arm_count = vec![0usize; ncn];
            let mut slot_total_nodes = vec![0usize; ncn];
            for i in 0..g.nodes.len() {
                if !visited[i] { continue; }
                if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = g.nodes[i] {
                    if y_scale != 0.0 {
                        if let Some(&s) = col_noise_slot.get(&(noise_id, xz_scale.to_bits(), y_scale.to_bits())) {
                            slot_total_nodes[s] += 1;
                        }
                    }
                }
            }
            for i in 0..g.nodes.len() {
                if !visited[i] { continue; }
                if let Node::IntervalSelect { input, thresholds, functions } = &g.nodes[i] {
                    let inp_u = unwrap_node(*input);
                    let Some(&in_slot) = (match g.nodes[inp_u as usize] {
                        Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } if y_scale != 0.0 => {
                            col_noise_slot.get(&(noise_id, xz_scale.to_bits(), y_scale.to_bits()))
                        }
                        _ => None,
                    }) else { continue };
                    for (arm_i, &arm_root) in functions.iter().enumerate() {
                        let lo = if arm_i == 0 { None } else { Some(thresholds[arm_i - 1]) };
                        let hi = thresholds.get(arm_i).copied();
                        let mut arm_vis = vec![false; g.nodes.len()];
                        let mut dummy_rc = vec![0usize; g.nodes.len()];
                        visit(g, arm_root, &mut dummy_rc, &mut arm_vis);
                        for j in 0..g.nodes.len() {
                            if !arm_vis[j] { continue; }
                            if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = g.nodes[j] {
                                if y_scale != 0.0 {
                                    if let Some(&s) = col_noise_slot.get(&(noise_id, xz_scale.to_bits(), y_scale.to_bits())) {
                                        if s != in_slot {
                                            slot_arm_count[s] += 1;
                                            match col_arm_filter[s] {
                                                None => col_arm_filter[s] = Some((in_slot, lo, hi)),
                                                Some(prev) if prev == (in_slot, lo, hi) => {}
                                                _ => col_arm_filter[s] = Some((usize::MAX, None, None)),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for s in 0..ncn {
                if let Some((in_slot, _, _)) = col_arm_filter[s] {
                    if in_slot == usize::MAX || slot_arm_count[s] != slot_total_nodes[s] {
                        col_arm_filter[s] = None;
                    }
                }
            }
        }
        Self { g, yinv_slot, yvar_slot, col_noise_slot, col_noise_list, col_deep_only, col_arm_filter, has_blended, fn_nodes }
    }

    fn emit_struct(&self, struct_name: &str, root: u32, is_column_slice: bool, noises_trait: &str, out: &mut String) {
        let (nyi, nyv, ncn) = (self.yinv_slot.len(), self.yvar_slot.len(), self.col_noise_list.len());
        let use_col_batch = is_column_slice && ncn > 0 && ncn <= 32;
        let use_blended_batch = is_column_slice && self.has_blended && ncn == 0;
        let keep_ncols = ncn > 0 && !use_col_batch;
        let keep_blended_col = self.has_blended && !use_col_batch && !use_blended_batch;
        writeln!(out, "struct {struct_name}<'a, N: {noises_trait}> {{").unwrap();
        writeln!(out, "    noises: &'a N, x: i32, z: i32,").unwrap();
        if nyi > 0 { writeln!(out, "    yinv: [Option<f32>; {nyi}],").unwrap(); }
        if nyv > 0 { writeln!(out, "    yvar: [Option<f32>; {nyv}],").unwrap(); }
        if keep_ncols { writeln!(out, "    ncols: [Option<N::Col>; {ncn}],").unwrap(); }
        if use_col_batch {
            writeln!(out, "    batch_ys: [i32; 64], batch_len: usize, batch_pos: usize, deep_mask: u64,").unwrap();
            writeln!(out, "    batch_vals: [[f32; 64]; {ncn}], batch_filled: u32,").unwrap();
        }
        if use_blended_batch {
            writeln!(out, "    blended_batch: [f32; 64], blended_batch_len: usize, blended_batch_pos: usize,").unwrap();
        }
        if keep_blended_col { writeln!(out, "    blended_col: Option<N::BlendedCol>,").unwrap(); }
        writeln!(out, "}}").unwrap();
        writeln!(out, "#[allow(clippy::all, unused_parens, unused_variables)]").unwrap();
        writeln!(out, "impl<'a, N: {noises_trait}> {struct_name}<'a, N> {{").unwrap();
        writeln!(out, "    #[inline] fn new(noises: &'a N, x: i32, z: i32) -> Self {{ Self {{ noises, x, z,").unwrap();
        if nyi > 0 { writeln!(out, "        yinv: [None; {nyi}],").unwrap(); }
        if nyv > 0 { writeln!(out, "        yvar: [None; {nyv}],").unwrap(); }
        if keep_ncols { writeln!(out, "        ncols: [const {{ None }}; {ncn}],").unwrap(); }
        if use_col_batch {
            writeln!(out, "        batch_ys: [0; 64], batch_len: 0, batch_pos: 0, deep_mask: 0,").unwrap();
            writeln!(out, "        batch_vals: [[0.0f32; 64]; {ncn}], batch_filled: 0,").unwrap();
        }
        if use_blended_batch {
            writeln!(out, "        blended_batch: [0.0f32; 64], blended_batch_len: 0, blended_batch_pos: 0,").unwrap();
        }
        if keep_blended_col { writeln!(out, "        blended_col: None,").unwrap(); }
        writeln!(out, "    }} }}").unwrap();
        if is_column_slice && nyv > 0 {
            writeln!(out, "    #[inline(always)] fn reset_y(&mut self) {{ self.yvar = [None; {nyv}]; }}").unwrap();
        }
        if use_col_batch {
            let yinv_reset = if nyi > 0 { format!("self.yinv = [None; {nyi}]; ") } else { String::new() };
            let yvar_reset = if nyv > 0 { format!("self.yvar = [None; {nyv}]; ") } else { String::new() };
            writeln!(out, "    #[inline(always)] fn reset_col(&mut self, x: i32, z: i32) {{ self.x = x; self.z = z; {yinv_reset}{yvar_reset}self.batch_len = 0; self.batch_pos = 0; self.batch_filled = 0; }}").unwrap();
            if nyi > 0 {
                writeln!(out, "    #[inline(always)] fn reset_col_yinv(&mut self, x: i32, z: i32, yinv: [Option<f32>; {nyi}]) {{ self.x = x; self.z = z; self.yinv = yinv; {yvar_reset}self.batch_len = 0; self.batch_pos = 0; self.batch_filled = 0; }}").unwrap();
            }
            writeln!(out, "    #[inline(always)] fn set_batch(&mut self, ys: &[i32], deep_mask: u64) {{ let n = ys.len().min(64); self.batch_ys[..n].copy_from_slice(&ys[..n]); self.batch_len = n; self.batch_pos = 0; self.deep_mask = deep_mask; self.batch_filled = 0; }}").unwrap();
            writeln!(out, "    #[inline(always)] fn set_batch_pos(&mut self, pos: usize) {{ self.batch_pos = pos; }}").unwrap();
        }
        if use_blended_batch {
            writeln!(out, "    #[inline(always)] fn prefill_blended_batch(&mut self, ys: &[i32]) {{ let n = ys.len().min(64); self.noises.blended_column(self.x, self.z, &ys[..n], &mut self.blended_batch[..n]); self.blended_batch_len = n; self.blended_batch_pos = 0; }}").unwrap();
            writeln!(out, "    #[inline(always)] fn set_blended_batch_pos(&mut self, pos: usize) {{ self.blended_batch_pos = pos; }}").unwrap();
        }
        for (slot, &(noise_id, xz_scale, y_scale)) in self.col_noise_list.iter().enumerate() {
            if use_col_batch {
                let deep_only = self.col_deep_only[slot];
                let arm = self.col_arm_filter[slot];
                writeln!(out, "    #[inline] fn sample_ncol_{slot}(&mut self, y: i32, y_scaled: f64) -> f32 {{").unwrap();
                writeln!(out, "        if self.batch_len > 0 && y == self.batch_ys[self.batch_pos] {{").unwrap();
                writeln!(out, "            if (self.batch_filled & (1u32 << {slot})) == 0 {{").unwrap();
                writeln!(out, "                self.batch_filled |= 1u32 << {slot};").unwrap();
                match arm {
                    None if !deep_only => {
                        writeln!(out, "                let start = self.batch_pos; let len = self.batch_len;").unwrap();
                        writeln!(out, "                self.noises.noise_column_ys({noise_id}, self.x as f64 * {}, self.z as f64 * {}, {}, &self.batch_ys[start..len], &mut self.batch_vals[{slot}][start..len]);", f64_lit(xz_scale), f64_lit(xz_scale), f64_lit(y_scale)).unwrap();
                    }
                    None => {
                        writeln!(out, "                let mut sub_ys = [0i32; 64]; let mut sub_ks = [0u8; 64]; let mut m = 0usize;").unwrap();
                        writeln!(out, "                for k in self.batch_pos..self.batch_len {{ if ((self.deep_mask >> k) & 1) != 0 {{ sub_ys[m] = self.batch_ys[k]; sub_ks[m] = k as u8; m += 1; }} }}").unwrap();
                        writeln!(out, "                let mut sub_out = [0.0f32; 64];").unwrap();
                        writeln!(out, "                self.noises.noise_column_ys({noise_id}, self.x as f64 * {}, self.z as f64 * {}, {}, &sub_ys[..m], &mut sub_out[..m]);", f64_lit(xz_scale), f64_lit(xz_scale), f64_lit(y_scale)).unwrap();
                        writeln!(out, "                for j in 0..m {{ self.batch_vals[{slot}][sub_ks[j] as usize] = sub_out[j]; }}").unwrap();
                    }
                    Some((in_slot, lo, hi)) => {
                        let cond = match (lo, hi) {
                            (None, Some(h)) => format!("v < {}", f32_lit(h)),
                            (Some(l), Some(h)) => format!("v >= {} && v < {}", f32_lit(l), f32_lit(h)),
                            (Some(l), None) => format!("v >= {}", f32_lit(l)),
                            (None, None) => "true".to_string(),
                        };
                        let deep_cond = if deep_only { "((self.deep_mask >> k) & 1) != 0 && " } else { "" };
                        writeln!(out, "                let mut sub_ys = [0i32; 64]; let mut sub_ks = [0u8; 64]; let mut m = 0usize;").unwrap();
                        writeln!(out, "                if (self.batch_filled & (1u32 << {in_slot})) != 0 {{").unwrap();
                        writeln!(out, "                    for k in self.batch_pos..self.batch_len {{ if {deep_cond}{{ let v = self.batch_vals[{in_slot}][k]; {cond} }} {{ sub_ys[m] = self.batch_ys[k]; sub_ks[m] = k as u8; m += 1; }} }}").unwrap();
                        writeln!(out, "                }} else {{").unwrap();
                        writeln!(out, "                    sub_ys[0] = y; sub_ks[0] = self.batch_pos as u8; m = 1;").unwrap();
                        writeln!(out, "                }}").unwrap();
                        writeln!(out, "                let mut sub_out = [0.0f32; 64];").unwrap();
                        writeln!(out, "                self.noises.noise_column_ys({noise_id}, self.x as f64 * {}, self.z as f64 * {}, {}, &sub_ys[..m], &mut sub_out[..m]);", f64_lit(xz_scale), f64_lit(xz_scale), f64_lit(y_scale)).unwrap();
                        writeln!(out, "                for j in 0..m {{ self.batch_vals[{slot}][sub_ks[j] as usize] = sub_out[j]; }}").unwrap();
                    }
                }
                writeln!(out, "            }}").unwrap();
                writeln!(out, "            return self.batch_vals[{slot}][self.batch_pos];").unwrap();
                writeln!(out, "        }}").unwrap();
                writeln!(out, "        self.noises.noise({noise_id}, self.x as f64 * {}, y_scaled, self.z as f64 * {})", f64_lit(xz_scale), f64_lit(xz_scale)).unwrap();
                writeln!(out, "    }}").unwrap();
            } else {
                writeln!(out, "    #[inline] fn sample_ncol_{slot}(&mut self, _y: i32, y_scaled: f64) -> f32 {{").unwrap();
                writeln!(out, "        let col = self.ncols[{slot}].get_or_insert_with(|| self.noises.prepare_col({noise_id}, self.x as f64 * {}, self.z as f64 * {}));", f64_lit(xz_scale), f64_lit(xz_scale)).unwrap();
                writeln!(out, "        self.noises.sample_col({noise_id}, col, y_scaled)").unwrap();
                writeln!(out, "    }}").unwrap();
            }
        }
        if self.has_blended {
            writeln!(out, "    #[inline] fn sample_blended(&mut self, y: i32) -> f32 {{").unwrap();
            if use_blended_batch {
                writeln!(out, "        if self.blended_batch_pos < self.blended_batch_len {{ return self.blended_batch[self.blended_batch_pos]; }}").unwrap();
            }
            if keep_blended_col {
                writeln!(out, "        let col = self.blended_col.get_or_insert_with(|| self.noises.prepare_blended_col(self.x, self.z));").unwrap();
                writeln!(out, "        self.noises.sample_blended_col(col, y)").unwrap();
            } else {
                writeln!(out, "        let mut out = [0.0f32; 1]; self.noises.blended_column(self.x, self.z, &[y], &mut out); out[0]").unwrap();
            }
            writeln!(out, "    }}").unwrap();
        }
        let mut spline_fns = String::new();
        let mut spline_counter = 0usize;
        for &idx in &self.fn_nodes {
            let body = self.emit_node_body(idx, &mut spline_fns, &mut spline_counter);
            if let Some(&slot) = self.yinv_slot.get(&idx) {
                writeln!(out, "    #[inline] fn n_{idx}(&mut self) -> f32 {{ if let Some(v) = self.yinv[{slot}] {{ return v; }} let y = 0i32; let v = {body}; self.yinv[{slot}] = Some(v); v }}").unwrap();
            } else if let Some(&slot) = self.yvar_slot.get(&idx) {
                writeln!(out, "    #[inline] fn n_{idx}(&mut self, y: i32) -> f32 {{ if let Some(v) = self.yvar[{slot}] {{ return v; }} let v = {body}; self.yvar[{slot}] = Some(v); v }}").unwrap();
            }
        }
        let root_expr = self.emit_ref(root, &mut spline_fns, &mut spline_counter);
        // If this graph contains `sloped_cheese = sc_base + OldBlendedNoise`, emit
        // `eval_sc_base` / `set_sc_cached` helpers so chunk-level sky pruning can
        // evaluate `sloped_cheese` once and skip cave noises on proven all-air sky cells.
        if is_column_slice && self.has_blended {
            let mut found_sc: Option<(u32, u32, usize)> = None;
            for &idx in &self.fn_nodes {
                if let Node::Binary(BinaryKind::Add, base_n, blend_n) = self.g.nodes[idx as usize] {
                    if matches!(self.g.nodes[blend_n as usize], Node::OldBlendedNoise { .. }) {
                        if let Some(&slot) = self.yvar_slot.get(&idx) {
                            found_sc = Some((idx, base_n, slot));
                            break;
                        }
                    }
                }
            }
            if let Some((_sc_idx, base_n, slot)) = found_sc {
                let base_expr = self.emit_ref(base_n, &mut spline_fns, &mut spline_counter);
                writeln!(out, "    #[inline(always)] fn eval_sc_base(&mut self, y: i32) -> f32 {{ {base_expr} }}").unwrap();
                writeln!(out, "    #[inline(always)] fn set_sc_cached(&mut self, val: f32) {{ self.yvar[{slot}] = Some(val); }}").unwrap();
            }
        }
        out.push_str(&spline_fns);
        writeln!(out, "    #[inline(always)] fn eval_root(&mut self, y: i32) -> f32 {{ {root_expr} }}").unwrap();
        writeln!(out, "}}").unwrap();
    }

    fn emit_ref(&self, idx: u32, sf: &mut String, sc: &mut usize) -> String {
        if self.yinv_slot.contains_key(&idx) { return format!("self.n_{idx}()"); }
        if self.yvar_slot.contains_key(&idx) { return format!("self.n_{idx}(y)"); }
        self.emit_node_body(idx, sf, sc)
    }

    fn emit_node_body(&self, idx: u32, sf: &mut String, sc: &mut usize) -> String {
        match &self.g.nodes[idx as usize] {
            Node::Constant(c) => f32_lit(*c),
            Node::BlendAlpha => f32_lit(1.0),
            Node::BlendOffset | Node::Beardifier => f32_lit(0.0),
            Node::BlendDensity(inner) | Node::Cache(inner) => self.emit_ref(*inner, sf, sc),
            Node::Unary(kind, input) => emit_unary(*kind, &self.emit_ref(*input, sf, sc)),
            Node::Binary(kind, a, b) => emit_binary(*kind, &self.emit_ref(*a, sf, sc), &self.emit_ref(*b, sf, sc), Some((self.g.min_v[*b as usize], self.g.max_v[*b as usize]))),
            Node::BinaryConst(kind, other, c, left) => {
                let (eo, ec) = (self.emit_ref(*other, sf, sc), f32_lit(*c));
                if *left { emit_binary(*kind, &ec, &eo, None) } else { emit_binary(*kind, &eo, &ec, None) }
            }
            Node::Clamp { input, min, max } => format!("clamp_f32({}, {}, {})", self.emit_ref(*input, sf, sc), f32_lit(*min), f32_lit(*max)),
            Node::Lerp { alpha, first, second } => {
                let (ea, ef, es) = (self.emit_ref(*alpha, sf, sc), self.emit_ref(*first, sf, sc), self.emit_ref(*second, sf, sc));
                format!("{{ let a = {ea}; if a == 0.0f32 {{ {ef} }} else if a == 1.0f32 {{ {es} }} else {{ lerp_f32(a, {ef}, {es}) }} }}")
            }
            Node::Gradient { axis, tiling, from_coordinate, to_coordinate, from_value, to_value } => {
                let coord = match axis { Axis::X => "self.x", Axis::Y => "y", Axis::Z => "self.z" };
                emit_gradient(coord, *tiling, *from_coordinate, *to_coordinate, *from_value, *to_value)
            }
            Node::Slice { axis: Axis::Y, coordinate, input } => format!("{{ let y = {coordinate}i32; {} }}", self.emit_ref(*input, sf, sc)),
            Node::Slice { .. } => panic!("unexpected X/Z slice"),
            Node::Noise { noise_id, xz_scale, y_scale, shift_x, shift_z } => {
                if shift_x.is_none() && shift_z.is_none() && *y_scale != 0.0 {
                    let slot = self.col_noise_slot[&(*noise_id, xz_scale.to_bits(), y_scale.to_bits())];
                    format!("self.sample_ncol_{slot}(y, y as f64 * {})", f64_lit(*y_scale))
                } else {
                    let sx = match shift_x { None => format!("self.x as f64 * {} + 0.0", f64_lit(*xz_scale)), Some(s) => format!("self.x as f64 * {} + ({}) as f64", f64_lit(*xz_scale), self.emit_ref(*s, sf, sc)) };
                    let sy = if *y_scale == 0.0 { "0.0f64".to_string() } else { format!("y as f64 * {}", f64_lit(*y_scale)) };
                    let sz = match shift_z { None => format!("self.z as f64 * {} + 0.0", f64_lit(*xz_scale)), Some(s) => format!("self.z as f64 * {} + ({}) as f64", f64_lit(*xz_scale), self.emit_ref(*s, sf, sc)) };
                    format!("self.noises.noise({noise_id}, {sx}, {sy}, {sz})")
                }
            }
            Node::Shift { kind, noise_id } => match kind {
                ShiftKind::Shift => format!("4.0f32 * self.noises.noise({noise_id}, self.x as f64 * 0.25, y as f64 * 0.25, self.z as f64 * 0.25)"),
                ShiftKind::ShiftA => format!("4.0f32 * self.noises.noise({noise_id}, self.x as f64 * 0.25, 0.0, self.z as f64 * 0.25)"),
                ShiftKind::ShiftB => format!("4.0f32 * self.noises.noise({noise_id}, self.z as f64 * 0.25, self.x as f64 * 0.25, 0.0)"),
            },
            Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } => {
                format!("{{ let v = {}; if v >= {} && v < {} {{ {} }} else {{ {} }} }}", self.emit_ref(*input, sf, sc), f32_lit(*min_inclusive), f32_lit(*max_exclusive), self.emit_ref(*when_in_range, sf, sc), self.emit_ref(*when_out_of_range, sf, sc))
            }
            Node::IntervalSelect { input, thresholds, functions } => {
                let mut s = format!("{{ let v = {}; ", self.emit_ref(*input, sf, sc));
                for (i, &t) in thresholds.iter().enumerate() {
                    let ef = self.emit_ref(functions[i], sf, sc);
                    if i == 0 { write!(s, "if v < {} {{ {ef} }} ", f32_lit(t)).unwrap(); }
                    else { write!(s, "else if v < {} {{ {ef} }} ", f32_lit(t)).unwrap(); }
                }
                write!(s, "else {{ {} }} }}", self.emit_ref(*functions.last().unwrap(), sf, sc)).unwrap();
                s
            }
            Node::Spline(sp) => self.emit_spline_fn(sp, sf, sc),
            Node::OldBlendedNoise { .. } => "self.sample_blended(y)".to_string(),
            Node::FindTopSurface { density, upper_bound, lower_bound, cell_height } => {
                let (eu, ed) = (self.emit_ref(*upper_bound, sf, sc), self.emit_ref(*density, sf, sc));
                format!("{{ let upper = {eu}; let top_y = floor_f32(upper / {}) * {cell_height}i32; if top_y <= {lower_bound}i32 {{ {} }} else {{ let mut probe_y = top_y; let mut found = {}; while probe_y >= {lower_bound}i32 {{ let y = probe_y; if {ed} > 0.0f32 {{ found = probe_y as f32; break; }} probe_y -= {cell_height}i32; }} found }} }}", f32_lit(*cell_height as f32), f32_lit(*lower_bound as f32), f32_lit(*lower_bound as f32))
            }
            Node::Interpolated { .. } => panic!("unexpected nested Interpolated"),
        }
    }

    fn emit_spline_fn(&self, sp: &Spline, sf: &mut String, sc: &mut usize) -> String {
        let id = *sc;
        *sc += 1;
        let val_exprs: Vec<String> = sp.values.iter().map(|sv| match sv {
            SplineValue::Constant(c) => f32_lit(*c),
            SplineValue::Multi(inner) => self.emit_spline_fn(inner, sf, sc),
        }).collect();
        let coord = self.emit_ref(sp.coordinate, sf, sc);
        let n = sp.locations.len();
        let mut body = format!("let inp = {coord}; ");
        let ext = |val: &str, d: f32, loc: f32| if d == 0.0 { val.to_string() } else { format!("({val}) + {} * (inp - {})", f32_lit(d), f32_lit(loc)) };
        if n == 1 {
            write!(body, "{}", ext(&val_exprs[0], sp.derivatives[0], sp.locations[0])).unwrap();
        } else {
            write!(body, "if inp < {} {{ {} }} ", f32_lit(sp.locations[0]), ext(&val_exprs[0], sp.derivatives[0], sp.locations[0])).unwrap();
            for k in 0..(n - 1) {
                let (x1, x2, d1, d2) = (sp.locations[k], sp.locations[k + 1], sp.derivatives[k], sp.derivatives[k + 1]);
                let (y1, y2) = (&val_exprs[k], &val_exprs[k + 1]);
                write!(body, "else if inp < {} {{ let t = (inp - {}) / ({} - {}); let y1 = {y1}; let y2 = {y2}; let a = {} * ({} - {}) - (y2 - y1); let b = {} * ({} - {}) + (y2 - y1); lerp_f32(t, y1, y2) + t * (1.0f32 - t) * lerp_f32(t, a, b) }} ",
                    f32_lit(x2), f32_lit(x1), f32_lit(x2), f32_lit(x1), f32_lit(d1), f32_lit(x2), f32_lit(x1), f32_lit(-d2), f32_lit(x2), f32_lit(x1)).unwrap();
            }
            write!(body, "else {{ {} }}", ext(&val_exprs[n - 1], sp.derivatives[n - 1], sp.locations[n - 1])).unwrap();
        }
        writeln!(sf, "    fn sp_{id}(&mut self, y: i32) -> f32 {{ {body} }}").unwrap();
        format!("self.sp_{id}(y)")
    }
}
fn emit_unary(kind: UnaryKind, a: &str) -> String {
    match kind {
        UnaryKind::Abs => format!("({a}).abs()"),
        UnaryKind::Square => format!("{{ let x = {a}; x * x }}"),
        UnaryKind::Cube => format!("{{ let x = {a}; x * x * x }}"),
        UnaryKind::Sqrt => format!("({a}).sqrt()"),
        UnaryKind::HalfNegative => format!("{{ let x = {a}; if x > 0.0f32 {{ x }} else {{ x * 0.5f32 }} }}"),
        UnaryKind::QuarterNegative => format!("{{ let x = {a}; if x > 0.0f32 {{ x }} else {{ x * 0.25f32 }} }}"),
        UnaryKind::Reciprocal => format!("(1.0f32 / ({a}))"),
        UnaryKind::Negate => format!("(-({a}))"),
        UnaryKind::Squeeze => format!("squeeze_f32({a})"),
        UnaryKind::Log => format!("{{ let x = {a}; if x > 0.0f32 {{ x.ln().max(0.0f32) }} else {{ 0.0f32 }} }}"),
        UnaryKind::Sign => format!("{{ let x = {a}; if x == 0.0f32 {{ 0.0f32 }} else if x > 0.0f32 {{ 1.0f32 }} else {{ -1.0f32 }} }}"),
    }
}

fn emit_binary(kind: BinaryKind, ea: &str, eb: &str, right_bounds: Option<(f32, f32)>) -> String {
    match kind {
        BinaryKind::Add => format!("(({ea}) + ({eb}))"),
        BinaryKind::Sub => format!("(({ea}) - ({eb}))"),
        BinaryKind::Mul => format!("{{ let l = {ea}; if l == 0.0f32 {{ 0.0f32 }} else {{ l * ({eb}) }} }}"),
        BinaryKind::Div => format!("{{ let l = {ea}; if l == 0.0f32 {{ 0.0f32 }} else {{ l / ({eb}) }} }}"),
        BinaryKind::Min => match right_bounds {
            Some((min_b, _)) if min_b.is_finite() => format!("{{ let l = {ea}; if l <= {} {{ l }} else {{ l.min({eb}) }} }}", f32_lit(min_b)),
            _ => format!("({ea}).min({eb})"),
        },
        BinaryKind::Max => match right_bounds {
            Some((_, max_b)) if max_b.is_finite() => format!("{{ let l = {ea}; if l >= {} {{ l }} else {{ l.max({eb}) }} }}", f32_lit(max_b)),
            _ => format!("({ea}).max({eb})"),
        },
    }
}

fn emit_gradient(coord: &str, tiling: TilingMode, from_c: i32, to_c: i32, from_v: f32, to_v: f32) -> String {
    let range = to_c - from_c;
    let factor = (to_v - from_v) / range as f32;
    match tiling {
        TilingMode::ClampToEdge => format!("({} + ({coord}.clamp({}i32, {}i32) - {from_c}i32) as f32 * {})", f32_lit(from_v), from_c.min(to_c), from_c.max(to_c), f32_lit(factor)),
        TilingMode::Repeat => format!("({} + ({coord} - {from_c}i32).rem_euclid({range}i32) as f32 * {})", f32_lit(from_v), f32_lit(factor)),
        TilingMode::MirroredRepeat => format!("{{ let rel = {coord} - {from_c}i32; let ti = rel.div_euclid({range}i32); let loc = rel - ti * {range}i32; if ti & 1 == 0 {{ {} + loc as f32 * {} }} else {{ {} + ({range}i32 - loc) as f32 * {} }} }}", f32_lit(from_v), f32_lit(factor), f32_lit(from_v), f32_lit(factor)),
    }
}

fn emit_cell_expr(g: &Graph, idx: u32, interp_map: &HashMap<u32, usize>, with_beardifier: bool) -> String {
    if let Some(&slot) = interp_map.get(&idx) { return format!("i{slot}[k]"); }
    match &g.nodes[idx as usize] {
        Node::Constant(c) => f32_lit(*c),
        Node::Beardifier => if with_beardifier { "beardifier(sx + bx, sy + by, sz + bz)".to_string() } else { f32_lit(0.0) },
        Node::Unary(kind, a) => emit_unary(*kind, &emit_cell_expr(g, *a, interp_map, with_beardifier)),
        Node::Binary(kind, a, b) => {
            let (ea, eb) = (emit_cell_expr(g, *a, interp_map, with_beardifier), emit_cell_expr(g, *b, interp_map, with_beardifier));
            if *kind == BinaryKind::Add && !with_beardifier && matches!(g.nodes[*b as usize], Node::Beardifier) {
                return format!("(({ea}) + 0.0f32)");
            }
            emit_binary(*kind, &ea, &eb, Some((g.min_v[*b as usize], g.max_v[*b as usize])))
        }
        Node::BinaryConst(kind, other, c, left) => {
            let (eo, ec) = (emit_cell_expr(g, *other, interp_map, with_beardifier), f32_lit(*c));
            if *left { emit_binary(*kind, &ec, &eo, None) } else { emit_binary(*kind, &eo, &ec, None) }
        }
        Node::Clamp { input, min, max } => format!("clamp_f32({}, {}, {})", emit_cell_expr(g, *input, interp_map, with_beardifier), f32_lit(*min), f32_lit(*max)),
        Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } => format!(
            "{{ let v = {}; if v >= {} && v < {} {{ {} }} else {{ {} }} }}",
            emit_cell_expr(g, *input, interp_map, with_beardifier), f32_lit(*min_inclusive), f32_lit(*max_exclusive),
            emit_cell_expr(g, *when_in_range, interp_map, with_beardifier), emit_cell_expr(g, *when_out_of_range, interp_map, with_beardifier)
        ),
        other => panic!("unexpected node above interpolators: {other:?}"),
    }
}

struct RangeNoiseColumn {
    y_min: i32, y_max: i32, noise_id: usize, xz_scale: f64, y_scale: f64,
    mul: Option<f32>, add: Option<f32>, out_const: f32,
}

fn match_range_noise_column(g: &Graph, idx: u32) -> Option<RangeNoiseColumn> {
    let Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } = g.nodes[idx as usize] else { return None };
    let Node::Gradient { axis: Axis::Y, tiling: TilingMode::ClampToEdge, from_coordinate, to_coordinate, from_value, to_value } = g.nodes[input as usize] else { return None };
    if from_value != from_coordinate as f32 || to_value != to_coordinate as f32 || min_inclusive < from_value || max_exclusive > to_value { return None; }
    let Node::Constant(out_const) = g.nodes[when_out_of_range as usize] else { return None };
    let (mut cur, mut add, mut mul) = (when_in_range, None, None);
    if let Node::BinaryConst(BinaryKind::Add, other, c, false) = g.nodes[cur as usize] { add = Some(c); cur = other; }
    if let Node::BinaryConst(BinaryKind::Mul, other, c, false) = g.nodes[cur as usize] { mul = Some(c); cur = other; }
    let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = g.nodes[cur as usize] else { return None };
    Some(RangeNoiseColumn { y_min: min_inclusive.ceil() as i32, y_max: max_exclusive.ceil() as i32, noise_id, xz_scale, y_scale, mul, add, out_const })
}

fn collect_files(dir: &Path, root: &Path, out: &mut BTreeMap<String, Value>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { collect_files(&path, root, out); }
        else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            println!("cargo:rerun-if-changed={}", path.display());
            let key = path.strip_prefix(root).unwrap().with_extension("").to_string_lossy().replace('\\', "/");
            out.insert(format!("minecraft:{key}"), serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=BEICHEN_DATA_DIR");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut candidates = Vec::new();
    if let Ok(dir) = env::var("BEICHEN_DATA_DIR")
        && !dir.trim().is_empty()
    {
        candidates.push(PathBuf::from(dir).join("worldgen/worldgen"));
    }
    candidates.push(manifest_dir.join("../../vanilla-data/worldgen/worldgen"));
    candidates.push(manifest_dir.join("../worldgen/assets/worldgen"));

    let assets_root = candidates
        .into_iter()
        .find(|p| p.join("density_function").is_dir())
        .unwrap_or_else(|| {
            panic!(
                "Missing locally extracted Minecraft worldgen assets in `vanilla-data/worldgen/worldgen/` \
                 (or `BEICHEN_DATA_DIR/worldgen/worldgen/` / `crates/worldgen/assets/worldgen/`).\n\
                 BeichenMC does not redistribute Mojang assets in git (Minecraft EULA compliance).\n\
                 Extract them locally first:\n\
                 \n\
                 \tcargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data\n"
            );
        });
    println!("cargo:rerun-if-changed={}", assets_root.join("noise_settings/overworld.json").display());
    println!("cargo:rerun-if-changed={}", assets_root.join("noise_settings/nether.json").display());

    let mut density_json = BTreeMap::new();
    collect_files(&assets_root.join("density_function"), &assets_root.join("density_function"), &mut density_json);
    let mut noise_json = BTreeMap::new();
    collect_files(&assets_root.join("noise"), &assets_root.join("noise"), &mut noise_json);
    let noise_ranges: BTreeMap<String, f32> = noise_json.iter().map(|(k, v)| (k.clone(), compute_normal_noise_range_max(v))).collect();

    let (mut noise_table, mut noise_ids) = (Vec::new(), HashMap::new());
    let final_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        let root = c.compile_named("minecraft:overworld/final_density");
        c.finish(root)
    };
    let mut interps: Vec<(u32, u32)> = Vec::new();
    for (i, n) in final_graph.nodes.iter().enumerate() {
        if let Node::Interpolated { input, cell_size_xz, cell_size_y } = *n {
            assert_eq!((cell_size_xz, cell_size_y), (4, 8));
            interps.push((i as u32, input));
        }
    }
    assert_eq!(interps.len(), 5);
    let interp_map: HashMap<u32, usize> = interps.iter().enumerate().map(|(k, &(idx, _))| (idx, k)).collect();

    let prelim_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        let root = c.compile_named("minecraft:overworld/preliminary_surface_level");
        c.finish(root)
    };

    let (ore_veininess_id, ore_vein_a_id, ore_vein_b_id, ore_gap_id) = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        (
            c.intern_noise(&Value::String("minecraft:ore_veininess".into())),
            c.intern_noise(&Value::String("minecraft:ore_vein_a".into())),
            c.intern_noise(&Value::String("minecraft:ore_vein_b".into())),
            c.intern_noise(&Value::String("minecraft:ore_gap".into())),
        )
    };

    let mut code = String::with_capacity(64 * 1024);
    writeln!(code, "// @generated by crates/worldgen-vanilla-aot/build.rs").unwrap();
    writeln!(code, "pub const OVERWORLD_NOISE_NAMES: &[&str] = &[").unwrap();
    for name in &noise_table { writeln!(code, "    {name:?},").unwrap(); }
    writeln!(code, "];").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEININESS: usize = {ore_veininess_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEIN_A: usize = {ore_vein_a_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEIN_B: usize = {ore_vein_b_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_GAP: usize = {ore_gap_id};").unwrap();

    let cg0 = SliceCodegen::analyze(&final_graph, interps[0].1);
    cg0.emit_struct("FinalInterp0", interps[0].1, true, "OverworldNoises", &mut code);

    // Compute exact proven upper bound of `OldBlendedNoise` for sky-air pruning.
    let blended_max_abs = final_graph
        .nodes
        .iter()
        .enumerate()
        .find_map(|(i, n)| matches!(n, Node::OldBlendedNoise { .. }).then(|| final_graph.max_v[i] + 1e-3f32))
        .expect("overworld final_density contains old_blended_noise");
    let noodle_pats: Vec<RangeNoiseColumn> = interps
        .iter()
        .skip(1)
        .map(|&(_, inner)| match_range_noise_column(&final_graph, inner).expect("noodle column pattern"))
        .collect();
    assert_eq!(noodle_pats.len(), 4);

    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_final_slice<N: OverworldNoises>(noises: &N, x: i32, z: i32, y_start: i32, y_step: i32, out0: &mut [f32], out1: &mut [f32], out2: &mut [f32], out3: &mut [f32], out4: &mut [f32]) {{").unwrap();
    writeln!(code, "    let mut eval0 = FinalInterp0::new(noises, x, z);").unwrap();
    writeln!(code, "    if out0.len() <= 64 {{").unwrap();
    writeln!(code, "        let ny = out0.len();").unwrap();
    writeln!(code, "        let mut ys = [0i32; 64]; let mut sb_arr = [0.0f32; 64]; let mut blend_ys = [0i32; 64]; let mut blend_is = [0u8; 64]; let mut bn = 0usize;").unwrap();
    writeln!(code, "        for i in 0..ny {{ let y = y_start + i as i32 * y_step; ys[i] = y; if y > -64 && y < 256 {{ sb_arr[i] = eval0.eval_sc_base(y); blend_ys[bn] = y; blend_is[bn] = i as u8; bn += 1; }} }}").unwrap();
    writeln!(code, "        let mut sc_vals = [0.0f32; 64]; let mut sc_has = 0u64; let mut deep_mask = 0u64;").unwrap();
    writeln!(code, "        if bn > 0 {{").unwrap();
    writeln!(code, "            let mut blend_out = [0.0f32; 64];").unwrap();
    writeln!(code, "            noises.blended_column(x, z, &blend_ys[..bn], &mut blend_out[..bn]);").unwrap();
    writeln!(code, "            for k in 0..bn {{ let i = blend_is[k] as usize; let v = sb_arr[i] + blend_out[k]; sc_vals[i] = v; sc_has |= 1u64 << i; if !(v >= -1_000_000.0f32 && v < 1.5625f32) {{ deep_mask |= 1u64 << i; }} }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "        eval0.set_batch(&ys[..ny], deep_mask);").unwrap();
    writeln!(code, "        for i in 0..ny {{").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "            eval0.reset_y();").unwrap(); }
    writeln!(code, "            eval0.set_batch_pos(i);").unwrap();
    writeln!(code, "            if ((sc_has >> i) & 1) != 0 {{ eval0.set_sc_cached(sc_vals[i]); }}").unwrap();
    writeln!(code, "            out0[i] = eval0.eval_root(ys[i]);").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }} else {{").unwrap();
    writeln!(code, "        for (i, dst) in out0.iter_mut().enumerate() {{").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "            eval0.reset_y();").unwrap(); }
    writeln!(code, "            *dst = eval0.eval_root(y_start + i as i32 * y_step);").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();
    for (k, pat) in noodle_pats.iter().enumerate() {
        let slot = k + 1;
        writeln!(code, "    {{ let out = out{slot}; let len = out.len();").unwrap();
        writeln!(code, "      let lo = (0..len).position(|i| {{ let y = y_start + i as i32 * y_step; y >= {} && y < {} }}).unwrap_or(len);", pat.y_min, pat.y_max).unwrap();
        writeln!(code, "      let hi = (lo..len).position(|i| {{ let y = y_start + i as i32 * y_step; !(y >= {} && y < {}) }}).map_or(len, |d| lo + d);", pat.y_min, pat.y_max).unwrap();
        writeln!(code, "      out[..lo].fill({}); out[hi..].fill({});", f32_lit(pat.out_const), f32_lit(pat.out_const)).unwrap();
        writeln!(code, "      if lo < hi {{ noises.noise_column({}, x as f64 * {} + 0.0, z as f64 * {} + 0.0, y_start + lo as i32 * y_step, y_step, {}, &mut out[lo..hi]);", pat.noise_id, f64_lit(pat.xz_scale), f64_lit(pat.xz_scale), f64_lit(pat.y_scale)).unwrap();
        if let Some(m) = pat.mul {
            if let Some(a) = pat.add {
                writeln!(code, "        for v in &mut out[lo..hi] {{ let l = *v; let p = if l == 0.0f32 {{ 0.0f32 }} else {{ l * {} }}; *v = p + {}; }}", f32_lit(m), f32_lit(a)).unwrap();
            } else {
                writeln!(code, "        for v in &mut out[lo..hi] {{ let l = *v; *v = if l == 0.0f32 {{ 0.0f32 }} else {{ l * {} }}; }}", f32_lit(m)).unwrap();
            }
        } else if let Some(a) = pat.add {
            writeln!(code, "        for v in &mut out[lo..hi] {{ *v += {}; }}", f32_lit(a)).unwrap();
        }
        writeln!(code, "      }} }}").unwrap();
    }
    writeln!(code, "}}").unwrap();

    // Chunk-wide exact pruned Overworld AOT kernel for 4×4 XZ cell chunks (`5 × 5 × ny`, `ny <= 64`):
    // 1. When `!has_beardifier && sky_prune_above_y < y_max`, evaluates `sloped_cheese` first (skipping
    //    `old_blended_noise` above `sky_prune_above_y` where `sc_base <= -BLENDED_MAX`) and omits all 8
    //    3D entrance/spaghetti cave noises on corners whose incident cells are all-air sky above `sky_prune_above_y`.
    // 2. Evaluates `noodle` toggle (`out1`) only on Y spans touching cells with `max(out0) > -0.320f32`.
    // 3. Evaluates `noodle_thickness` / `noodle_ridge_a` / `noodle_ridge_b` (`out2..out4`) only on Y spans
    //    touching cells where `max(out0) > -0.320f32` AND `out1` can reach `>= 0.0` (eliminating ~97% of noodle noise).
    let p1 = &noodle_pats[0];
    let p2 = &noodle_pats[1];
    let p3 = &noodle_pats[2];
    let p4 = &noodle_pats[3];
    assert_eq!((p1.y_min, p1.y_max), (p2.y_min, p2.y_max));
    assert_eq!((p1.y_min, p1.y_max), (p3.y_min, p3.y_max));
    assert_eq!((p1.y_min, p1.y_max), (p4.y_min, p4.y_max));
    assert!(p1.mul.is_none() && p1.add.is_none());
    assert!(p3.mul.is_none() && p3.add.is_none());
    assert!(p4.mul.is_none() && p4.add.is_none());
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_chunk_slices<N: OverworldNoises>(").unwrap();
    writeln!(code, "    noises: &N, bx0: i32, bz0: i32, y_start: i32, y_step: i32, ny: usize,").unwrap();
    writeln!(code, "    sky_prune_above_y: i32, has_beardifier: bool,").unwrap();
    writeln!(code, "    out0: &mut [f32], out1: &mut [f32], out2: &mut [f32], out3: &mut [f32], out4: &mut [f32],").unwrap();
    writeln!(code, ") {{").unwrap();
    writeln!(code, "    debug_assert!(ny <= 64 && out0.len() >= 25 * ny && out1.len() >= 25 * ny && out2.len() >= 25 * ny && out3.len() >= 25 * ny && out4.len() >= 25 * ny);").unwrap();
    writeln!(code, "    let y_max = y_start + (ny as i32 - 1) * y_step;").unwrap();
    writeln!(code, "    let can_cache_border = y_start == -64 && y_step == 8 && ny == 49;").unwrap();
    writeln!(code, "    let valid_cells_mask: u64 = if ny >= 2 {{ (1u64 << (ny - 1)) - 1 }} else {{ 0 }};").unwrap();
    writeln!(code, "    let all_ny_mask: u64 = if ny == 64 {{ !0u64 }} else {{ (1u64 << ny) - 1 }};").unwrap();
    writeln!(code, "    let mut border_hit = [false; 25];").unwrap();
    writeln!(code, "    let mut cached_out0 = [[0.0f32; 49]; 25];").unwrap();
    writeln!(code, "    let mut cached_exact = [0u64; 25];").unwrap();
    writeln!(code, "    let mut sc_pos_mask = [0u64; 25];").unwrap();
    writeln!(code, "    if can_cache_border {{").unwrap();
    writeln!(code, "        for gx in 0..5usize {{").unwrap();
    writeln!(code, "            let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "            for gz in 0..5usize {{").unwrap();
    writeln!(code, "                if gx != 0 && gx != 4 && gz != 0 && gz != 4 {{ continue; }}").unwrap();
    writeln!(code, "                let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "                if let Some(c) = noises.get_border_col(bx, bz) {{").unwrap();
    writeln!(code, "                    let col = gx * 5 + gz;").unwrap();
    writeln!(code, "                    border_hit[col] = true;").unwrap();
    writeln!(code, "                    cached_out0[col] = c.out0;").unwrap();
    writeln!(code, "                    cached_exact[col] = c.exact_mask;").unwrap();
    writeln!(code, "                    sc_pos_mask[col] = c.sc_pos_mask;").unwrap();
    writeln!(code, "                }}").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();
    writeln!(code, "    let mut out0_gt_noodle = [0u64; 25];").unwrap();
    writeln!(code, "    let mut eval0 = FinalInterp0::new(noises, bx0, bz0);").unwrap();
    // Discover Pass-1 2D shifted climate slots (`ShiftA`, `ShiftB`, and shifted 2D `continentalness`/`erosion`/`ridge`)
    // so we can batch-evaluate all non-border-hit columns of Pass 1 via SIMD `noise_xz_batch`.
    let mut shift_a_info: Option<(u32, usize, usize)> = None;
    let mut shift_b_info: Option<(u32, usize, usize)> = None;
    for (&node_idx, &slot) in &cg0.yinv_slot {
        match cg0.g.nodes[node_idx as usize] {
            Node::Shift { kind: ShiftKind::ShiftA, noise_id } => shift_a_info = Some((node_idx, slot, noise_id)),
            Node::Shift { kind: ShiftKind::ShiftB, noise_id } => shift_b_info = Some((node_idx, slot, noise_id)),
            _ => {}
        }
    }
    let mut shifted_2d_info: Vec<(usize, usize, f64)> = Vec::new();
    if let (Some((sa_idx, _, _)), Some((sb_idx, _, _))) = (shift_a_info, shift_b_info) {
        let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
        for (&node_idx, &slot) in &cg0.yinv_slot {
            if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: Some(sx), shift_z: Some(sz) } = cg0.g.nodes[node_idx as usize] {
                if y_scale == 0.0 && sx == sa_idx && sz == sb_idx {
                    pairs.push((slot, noise_id, xz_scale));
                }
            }
        }
        pairs.sort_by_key(|&(slot, _, _)| slot);
        shifted_2d_info = pairs;
    }
    writeln!(code, "    if !has_beardifier && sky_prune_above_y < y_max && y_step > 0 {{").unwrap();
    writeln!(code, "        const BLENDED_MAX: f32 = {};", f32_lit(blended_max_abs)).unwrap();
    writeln!(code, "        let mut sc_grid = [0.0f32; 25 * 64];").unwrap();
    writeln!(code, "        let mut sc_approx = [0u64; 25];").unwrap();
    let yinv_len = cg0.yinv_slot.len();
    if yinv_len > 0 {
        writeln!(code, "        let mut yinv_saved = [[None::<f32>; {yinv_len}]; 25];").unwrap();
    }
    if let (Some((_, sa_slot, sa_nid)), Some((_, sb_slot, sb_nid))) = (shift_a_info, shift_b_info) {
        if !shifted_2d_info.is_empty() && yinv_len > 0 {
            writeln!(code, "        let mut miss_cols = [0u8; 25]; let mut mxs = [0.0f64; 25]; let mut mzs = [0.0f64; 25]; let mut mc = 0usize;").unwrap();
            writeln!(code, "        for gx in 0..5usize {{ let bx = (bx0 + (gx as i32) * 4) as f64; for gz in 0..5usize {{ let col = gx * 5 + gz; if !border_hit[col] {{ miss_cols[mc] = col as u8; mxs[mc] = bx * 0.25; mzs[mc] = (bz0 + (gz as i32) * 4) as f64 * 0.25; mc += 1; }} }} }}").unwrap();
            writeln!(code, "        if mc > 0 {{").unwrap();
            writeln!(code, "            let mut sa_out = [0.0f32; 25]; noises.noise_xz_batch({sa_nid}, &mxs[..mc], &mzs[..mc], &mut sa_out[..mc]);").unwrap();
            writeln!(code, "            let mut sxs = [0.0f64; 25]; let mut szs = [0.0f64; 25];").unwrap();
            writeln!(code, "            for k in 0..mc {{").unwrap();
            writeln!(code, "                let col = miss_cols[k] as usize;").unwrap();
            writeln!(code, "                let sa = 4.0f32 * sa_out[k];").unwrap();
            writeln!(code, "                let sb = 4.0f32 * noises.noise({sb_nid}, mzs[k], mxs[k], 0.0);").unwrap();
            writeln!(code, "                yinv_saved[col][{sa_slot}] = Some(sa);").unwrap();
            writeln!(code, "                yinv_saved[col][{sb_slot}] = Some(sb);").unwrap();
            writeln!(code, "                sxs[k] = mxs[k] + sa as f64; szs[k] = mzs[k] + sb as f64;").unwrap();
            writeln!(code, "            }}").unwrap();
            let first_scale = shifted_2d_info[0].2;
            let same_scale = shifted_2d_info.iter().all(|&(_, _, s)| s == 0.25 && s == first_scale);
            if same_scale {
                writeln!(code, "            let mut n2d_out = [0.0f32; 25];").unwrap();
                for &(slot, nid, _) in &shifted_2d_info {
                    writeln!(code, "            noises.noise_xz_batch({nid}, &sxs[..mc], &szs[..mc], &mut n2d_out[..mc]);").unwrap();
                    writeln!(code, "            for k in 0..mc {{ yinv_saved[miss_cols[k] as usize][{slot}] = Some(n2d_out[k]); }}").unwrap();
                }
            }
            writeln!(code, "        }}").unwrap();
        }
    }
    writeln!(code, "        for gx in 0..5usize {{").unwrap();
    writeln!(code, "            let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "            for gz in 0..5usize {{").unwrap();
    writeln!(code, "                let col = gx * 5 + gz;").unwrap();
    writeln!(code, "                if border_hit[col] {{ continue; }}").unwrap();
    writeln!(code, "                let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "                let base = col * ny;").unwrap();
    if yinv_len > 0 {
        writeln!(code, "                eval0.reset_col_yinv(bx, bz, yinv_saved[col]);").unwrap();
    } else {
        writeln!(code, "                eval0.reset_col(bx, bz);").unwrap();
    }
    writeln!(code, "                let mut pos_m = 0u64;").unwrap();
    writeln!(code, "                let mut sb_arr = [0.0f32; 64]; let mut blend_ys = [0i32; 64]; let mut blend_yis = [0u8; 64]; let mut blend_n = 0usize;").unwrap();
    writeln!(code, "                for yi in 0..ny {{").unwrap();
    writeln!(code, "                    let y = y_start + (yi as i32) * y_step;").unwrap();
    writeln!(code, "                    if y <= -64 {{").unwrap();
    writeln!(code, "                        sc_grid[base + yi] = 1.0f32;").unwrap();
    writeln!(code, "                        pos_m |= 1u64 << yi;").unwrap();
    writeln!(code, "                    }} else if y >= 256 {{").unwrap();
    writeln!(code, "                        sc_grid[base + yi] = -1.0f32;").unwrap();
    writeln!(code, "                    }} else {{").unwrap();
    writeln!(code, "                        let sb = eval0.eval_sc_base(y);").unwrap();
    writeln!(code, "                        if y > sky_prune_above_y && sb <= -BLENDED_MAX {{").unwrap();
    writeln!(code, "                            sc_grid[base + yi] = -10.0f32;").unwrap();
    writeln!(code, "                            sc_approx[col] |= 1u64 << yi;").unwrap();
    writeln!(code, "                        }} else {{").unwrap();
    writeln!(code, "                            sb_arr[yi] = sb; blend_ys[blend_n] = y; blend_yis[blend_n] = yi as u8; blend_n += 1;").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                }}").unwrap();
    writeln!(code, "                if blend_n > 0 {{").unwrap();
    writeln!(code, "                    let mut blend_out = [0.0f32; 64];").unwrap();
    writeln!(code, "                    noises.blended_column(bx, bz, &blend_ys[..blend_n], &mut blend_out[..blend_n]);").unwrap();
    writeln!(code, "                    for k in 0..blend_n {{").unwrap();
    writeln!(code, "                        let yi = blend_yis[k] as usize;").unwrap();
    writeln!(code, "                        let v = sb_arr[yi] + blend_out[k];").unwrap();
    writeln!(code, "                        sc_grid[base + yi] = v;").unwrap();
    writeln!(code, "                        if v > 0.0f32 {{ pos_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                }}").unwrap();
    writeln!(code, "                sc_pos_mask[col] = pos_m;").unwrap();
    if yinv_len > 0 {
        writeln!(code, "                yinv_saved[col] = eval0.yinv;").unwrap();
    }
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "        let mut low_y_mask = 0u64;").unwrap();
    writeln!(code, "        for cy in 0..(ny - 1) {{ if y_start + (cy as i32) * y_step <= sky_prune_above_y {{ low_y_mask |= 1u64 << cy; }} }}").unwrap();
    writeln!(code, "        let mut need_exact = [0u64; 25];").unwrap();
    writeln!(code, "        for cx in 0..4usize {{").unwrap();
    writeln!(code, "            for cz in 0..4usize {{").unwrap();
    writeln!(code, "                let c00 = cx * 5 + cz; let c10 = (cx + 1) * 5 + cz;").unwrap();
    writeln!(code, "                let c01 = cx * 5 + cz + 1; let c11 = (cx + 1) * 5 + cz + 1;").unwrap();
    writeln!(code, "                let pos_any = sc_pos_mask[c00] | sc_pos_mask[c10] | sc_pos_mask[c01] | sc_pos_mask[c11];").unwrap();
    writeln!(code, "                let active_cells = (low_y_mask | pos_any | (pos_any >> 1)) & valid_cells_mask;").unwrap();
    writeln!(code, "                let corner_mask = active_cells | (active_cells << 1);").unwrap();
    writeln!(code, "                need_exact[c00] |= corner_mask; need_exact[c10] |= corner_mask;").unwrap();
    writeln!(code, "                need_exact[c01] |= corner_mask; need_exact[c11] |= corner_mask;").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "        for gx in 0..5usize {{").unwrap();
    writeln!(code, "            let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "            for gz in 0..5usize {{").unwrap();
    writeln!(code, "                let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "                let col = gx * 5 + gz;").unwrap();
    writeln!(code, "                let base = col * ny;").unwrap();
    writeln!(code, "                let dst = &mut out0[base..base + ny];").unwrap();
    writeln!(code, "                let is_border = gx == 0 || gx == 4 || gz == 0 || gz == 4;").unwrap();
    writeln!(code, "                if border_hit[col] {{").unwrap();
    writeln!(code, "                    let c_exact = cached_exact[col];").unwrap();
    writeln!(code, "                    let mut gt_m = 0u64;").unwrap();
    writeln!(code, "                    for yi in 0..ny {{").unwrap();
    writeln!(code, "                        let v = if ((c_exact >> yi) & 1) != 0 {{ cached_out0[col][yi] }} else {{ -1.0f32 }};").unwrap();
    writeln!(code, "                        dst[yi] = v;").unwrap();
    writeln!(code, "                        if v > -0.320f32 {{ gt_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    let missing = need_exact[col] & !c_exact;").unwrap();
    writeln!(code, "                    if missing != 0 {{").unwrap();
    writeln!(code, "                        eval0.reset_col(bx, bz);").unwrap();
    writeln!(code, "                        let mut b_ys = [0i32; 64]; let mut b_yis = [0u8; 64]; let mut bn = 0usize;").unwrap();
    writeln!(code, "                        let mut m = missing;").unwrap();
    writeln!(code, "                        while m != 0 {{ let yi = m.trailing_zeros() as usize; m &= m - 1; b_ys[bn] = y_start + (yi as i32) * y_step; b_yis[bn] = yi as u8; bn += 1; }}").unwrap();
    writeln!(code, "                        eval0.set_batch(&b_ys[..bn], !0u64);").unwrap();
    writeln!(code, "                        for bi in 0..bn {{").unwrap();
    writeln!(code, "                            let yi = b_yis[bi] as usize;").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "                            eval0.reset_y();").unwrap(); }
    writeln!(code, "                            eval0.set_batch_pos(bi);").unwrap();
    writeln!(code, "                            let v = eval0.eval_root(b_ys[bi]);").unwrap();
    writeln!(code, "                            dst[yi] = v;").unwrap();
    writeln!(code, "                            if v > -0.320f32 {{ gt_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                        let mut arr = cached_out0[col];").unwrap();
    writeln!(code, "                        for bi in 0..bn {{ let yi = b_yis[bi] as usize; arr[yi] = dst[yi]; }}").unwrap();
    writeln!(code, "                        noises.put_border_col(bx, bz, &CachedBorderCol {{ out0: arr, exact_mask: c_exact | missing, sc_pos_mask: sc_pos_mask[col] }});").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    out0_gt_noodle[col] = gt_m;").unwrap();
    writeln!(code, "                }} else {{").unwrap();
    writeln!(code, "                    dst.fill(-1.0f32);").unwrap();
    writeln!(code, "                    let mut gt_m = 0u64;").unwrap();
    writeln!(code, "                    let mut m = need_exact[col];").unwrap();
    writeln!(code, "                    if m != 0 {{").unwrap();
    writeln!(code, "                        let approx = sc_approx[col];").unwrap();
    if yinv_len > 0 {
        writeln!(code, "                        eval0.reset_col_yinv(bx, bz, yinv_saved[col]);").unwrap();
    } else {
        writeln!(code, "                        eval0.reset_col(bx, bz);").unwrap();
    }
    writeln!(code, "                        let mut b_ys = [0i32; 64]; let mut b_yis = [0u8; 64]; let mut bn = 0usize; let mut dm = 0u64;").unwrap();
    writeln!(code, "                        while m != 0 {{").unwrap();
    writeln!(code, "                            let yi = m.trailing_zeros() as usize; m &= m - 1;").unwrap();
    writeln!(code, "                            let y = y_start + (yi as i32) * y_step;").unwrap();
    writeln!(code, "                            b_ys[bn] = y; b_yis[bn] = yi as u8;").unwrap();
    writeln!(code, "                            if y > -64 && y < 256 {{").unwrap();
    writeln!(code, "                                if ((approx >> yi) & 1) != 0 {{ dm |= 1u64 << bn; }} else {{ let sc = sc_grid[base + yi]; if !(sc >= -1_000_000.0f32 && sc < 1.5625f32) {{ dm |= 1u64 << bn; }} }}").unwrap();
    writeln!(code, "                            }}").unwrap();
    writeln!(code, "                            bn += 1;").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                        eval0.set_batch(&b_ys[..bn], dm);").unwrap();
    writeln!(code, "                        for bi in 0..bn {{").unwrap();
    writeln!(code, "                            let yi = b_yis[bi] as usize; let y = b_ys[bi];").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "                            eval0.reset_y();").unwrap(); }
    writeln!(code, "                            eval0.set_batch_pos(bi);").unwrap();
    writeln!(code, "                            if ((approx >> yi) & 1) == 0 && y > -64 && y < 256 {{").unwrap();
    writeln!(code, "                                eval0.set_sc_cached(sc_grid[base + yi]);").unwrap();
    writeln!(code, "                            }}").unwrap();
    writeln!(code, "                            let v = eval0.eval_root(y);").unwrap();
    writeln!(code, "                            dst[yi] = v;").unwrap();
    writeln!(code, "                            if v > -0.320f32 {{ gt_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    out0_gt_noodle[col] = gt_m;").unwrap();
    writeln!(code, "                    if can_cache_border && is_border {{").unwrap();
    writeln!(code, "                        let mut arr = [0.0f32; 49];").unwrap();
    writeln!(code, "                        arr.copy_from_slice(dst);").unwrap();
    writeln!(code, "                        noises.put_border_col(bx, bz, &CachedBorderCol {{ out0: arr, exact_mask: need_exact[col], sc_pos_mask: sc_pos_mask[col] }});").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                }}").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }} else {{").unwrap();
    writeln!(code, "        for gx in 0..5usize {{").unwrap();
    writeln!(code, "            let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "            for gz in 0..5usize {{").unwrap();
    writeln!(code, "                let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "                let col = gx * 5 + gz;").unwrap();
    writeln!(code, "                let base = col * ny;").unwrap();
    writeln!(code, "                let dst = &mut out0[base..base + ny];").unwrap();
    writeln!(code, "                let is_border = gx == 0 || gx == 4 || gz == 0 || gz == 4;").unwrap();
    writeln!(code, "                let mut gt_m = 0u64;").unwrap();
    writeln!(code, "                if border_hit[col] {{").unwrap();
    writeln!(code, "                    let c_exact = cached_exact[col];").unwrap();
    writeln!(code, "                    for yi in 0..ny {{ if ((c_exact >> yi) & 1) != 0 {{ let v = cached_out0[col][yi]; dst[yi] = v; if v > -0.320f32 {{ gt_m |= 1u64 << yi; }} }} }}").unwrap();
    writeln!(code, "                    let mut missing = all_ny_mask & !c_exact;").unwrap();
    writeln!(code, "                    if missing != 0 {{").unwrap();
    writeln!(code, "                        eval0.reset_col(bx, bz);").unwrap();
    writeln!(code, "                        let mut b_ys = [0i32; 64]; let mut b_yis = [0u8; 64]; let mut bn = 0usize;").unwrap();
    writeln!(code, "                        while missing != 0 {{ let yi = missing.trailing_zeros() as usize; missing &= missing - 1; b_ys[bn] = y_start + (yi as i32) * y_step; b_yis[bn] = yi as u8; bn += 1; }}").unwrap();
    writeln!(code, "                        eval0.set_batch(&b_ys[..bn], !0u64);").unwrap();
    writeln!(code, "                        for bi in 0..bn {{").unwrap();
    writeln!(code, "                            let yi = b_yis[bi] as usize;").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "                            eval0.reset_y();").unwrap(); }
    writeln!(code, "                            eval0.set_batch_pos(bi);").unwrap();
    writeln!(code, "                            let v = eval0.eval_root(b_ys[bi]);").unwrap();
    writeln!(code, "                            dst[yi] = v;").unwrap();
    writeln!(code, "                            if v > -0.320f32 {{ gt_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                        let mut arr = [0.0f32; 49];").unwrap();
    writeln!(code, "                        arr.copy_from_slice(dst);").unwrap();
    writeln!(code, "                        noises.put_border_col(bx, bz, &CachedBorderCol {{ out0: arr, exact_mask: all_ny_mask, sc_pos_mask: sc_pos_mask[col] }});").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                }} else {{").unwrap();
    writeln!(code, "                    eval0.reset_col(bx, bz);").unwrap();
    writeln!(code, "                    let mut pos_m = 0u64;").unwrap();
    writeln!(code, "                    let mut ys = [0i32; 64]; let mut sb_arr = [0.0f32; 64]; let mut blend_ys = [0i32; 64]; let mut blend_yis = [0u8; 64]; let mut blend_n = 0usize;").unwrap();
    writeln!(code, "                    for yi in 0..ny {{").unwrap();
    writeln!(code, "                        let y = y_start + (yi as i32) * y_step; ys[yi] = y;").unwrap();
    writeln!(code, "                        if y <= -64 {{ pos_m |= 1u64 << yi; }} else if y < 256 {{ sb_arr[yi] = eval0.eval_sc_base(y); blend_ys[blend_n] = y; blend_yis[blend_n] = yi as u8; blend_n += 1; }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    let mut sc_vals = [0.0f32; 64]; let mut sc_has = 0u64; let mut dm = 0u64;").unwrap();
    writeln!(code, "                    if blend_n > 0 {{").unwrap();
    writeln!(code, "                        let mut blend_out = [0.0f32; 64];").unwrap();
    writeln!(code, "                        noises.blended_column(bx, bz, &blend_ys[..blend_n], &mut blend_out[..blend_n]);").unwrap();
    writeln!(code, "                        for k in 0..blend_n {{").unwrap();
    writeln!(code, "                            let yi = blend_yis[k] as usize; let v = sb_arr[yi] + blend_out[k];").unwrap();
    writeln!(code, "                            sc_vals[yi] = v; sc_has |= 1u64 << yi;").unwrap();
    writeln!(code, "                            if v > 0.0f32 {{ pos_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                            if !(v >= -1_000_000.0f32 && v < 1.5625f32) {{ dm |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                        }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    eval0.set_batch(&ys[..ny], dm);").unwrap();
    writeln!(code, "                    for yi in 0..ny {{").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "                        eval0.reset_y();").unwrap(); }
    writeln!(code, "                        eval0.set_batch_pos(yi);").unwrap();
    writeln!(code, "                        if ((sc_has >> yi) & 1) != 0 {{ eval0.set_sc_cached(sc_vals[yi]); }}").unwrap();
    writeln!(code, "                        let v = eval0.eval_root(ys[yi]);").unwrap();
    writeln!(code, "                        dst[yi] = v;").unwrap();
    writeln!(code, "                        if v > -0.320f32 {{ gt_m |= 1u64 << yi; }}").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                    if can_cache_border && is_border {{").unwrap();
    writeln!(code, "                        let mut arr = [0.0f32; 49];").unwrap();
    writeln!(code, "                        arr.copy_from_slice(dst);").unwrap();
    writeln!(code, "                        noises.put_border_col(bx, bz, &CachedBorderCol {{ out0: arr, exact_mask: all_ny_mask, sc_pos_mask: pos_m }});").unwrap();
    writeln!(code, "                    }}").unwrap();
    writeln!(code, "                }}").unwrap();
    writeln!(code, "                out0_gt_noodle[col] = gt_m;").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();

    // Pass 3: Noodle toggle (`out1`) only on cells where `max(out0) > -0.320f32`
    // (`squeeze(-0.320) = -0.158635 < -0.15833333 = 0xbe222222`, where noodle is never read).
    writeln!(code, "    let mut need_n1 = [0u64; 25];").unwrap();
    writeln!(code, "    if has_beardifier {{").unwrap();
    writeln!(code, "        need_n1.fill(all_ny_mask);").unwrap();
    writeln!(code, "    }} else {{").unwrap();
    writeln!(code, "        for cx in 0..4usize {{").unwrap();
    writeln!(code, "            for cz in 0..4usize {{").unwrap();
    writeln!(code, "                let c00 = cx * 5 + cz; let c10 = (cx + 1) * 5 + cz;").unwrap();
    writeln!(code, "                let c01 = cx * 5 + cz + 1; let c11 = (cx + 1) * 5 + cz + 1;").unwrap();
    writeln!(code, "                let gt_any = out0_gt_noodle[c00] | out0_gt_noodle[c10] | out0_gt_noodle[c01] | out0_gt_noodle[c11];").unwrap();
    writeln!(code, "                let active_cells = (gt_any | (gt_any >> 1)) & valid_cells_mask;").unwrap();
    writeln!(code, "                let corner_mask = active_cells | (active_cells << 1);").unwrap();
    writeln!(code, "                need_n1[c00] |= corner_mask; need_n1[c10] |= corner_mask;").unwrap();
    writeln!(code, "                need_n1[c01] |= corner_mask; need_n1[c11] |= corner_mask;").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();
    writeln!(code, "    let mut valid_noodle_mask = 0u64;").unwrap();
    writeln!(code, "    for yi in 0..ny {{ let y = y_start + (yi as i32) * y_step; if y >= {} && y < {} {{ valid_noodle_mask |= 1u64 << yi; }} }}", p1.y_min, p1.y_max).unwrap();
    writeln!(code, "    let mut n1_unsafe = [0u64; 25];").unwrap();
    writeln!(code, "    for gx in 0..5usize {{").unwrap();
    writeln!(code, "        let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "        for gz in 0..5usize {{").unwrap();
    writeln!(code, "            let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "            let col = gx * 5 + gz; let base = col * ny;").unwrap();
    writeln!(code, "            let dst = &mut out1[base..base + ny];").unwrap();
    writeln!(code, "            dst.fill({});", f32_lit(p1.out_const)).unwrap();
    writeln!(code, "            let m = need_n1[col] & valid_noodle_mask;").unwrap();
    writeln!(code, "            if m != 0 {{").unwrap();
    writeln!(code, "                let lo = m.trailing_zeros() as usize;").unwrap();
    writeln!(code, "                let hi = 64 - m.leading_zeros() as usize;").unwrap();
    writeln!(code, "                noises.noise_column({}, bx as f64 * {} + 0.0, bz as f64 * {} + 0.0, y_start + (lo as i32) * y_step, y_step, {}, &mut dst[lo..hi]);", p1.noise_id, f64_lit(p1.xz_scale), f64_lit(p1.xz_scale), f64_lit(p1.y_scale)).unwrap();
    writeln!(code, "                let mut u_m = 0u64;").unwrap();
    writeln!(code, "                for yi in lo..hi {{ let v = dst[yi]; if !(v >= -999_999.0f32 && v <= -1e-4f32) {{ u_m |= 1u64 << yi; }} }}").unwrap();
    writeln!(code, "                n1_unsafe[col] = u_m;").unwrap();
    writeln!(code, "            }}").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();

    // Pass 4: Noodle detail noises (`out2..out4`) only on cells where BOTH `max(out0) > -0.320f32`
    // AND `out1` can escape `[-1_000_000, 0.0)` (~3% of cells!).
    writeln!(code, "    let mut need_n234 = [0u64; 25];").unwrap();
    writeln!(code, "    for cx in 0..4usize {{").unwrap();
    writeln!(code, "        for cz in 0..4usize {{").unwrap();
    writeln!(code, "            let c00 = cx * 5 + cz; let c10 = (cx + 1) * 5 + cz;").unwrap();
    writeln!(code, "            let c01 = cx * 5 + cz + 1; let c11 = (cx + 1) * 5 + cz + 1;").unwrap();
    writeln!(code, "            let u_any = n1_unsafe[c00] | n1_unsafe[c10] | n1_unsafe[c01] | n1_unsafe[c11];").unwrap();
    writeln!(code, "            let u_cells = (u_any | (u_any >> 1)) & valid_cells_mask;").unwrap();
    writeln!(code, "            let active_cells = if has_beardifier {{ u_cells }} else {{").unwrap();
    writeln!(code, "                let gt_any = out0_gt_noodle[c00] | out0_gt_noodle[c10] | out0_gt_noodle[c01] | out0_gt_noodle[c11];").unwrap();
    writeln!(code, "                u_cells & (gt_any | (gt_any >> 1))").unwrap();
    writeln!(code, "            }};").unwrap();
    writeln!(code, "            let corner_mask = active_cells | (active_cells << 1);").unwrap();
    writeln!(code, "            need_n234[c00] |= corner_mask; need_n234[c10] |= corner_mask;").unwrap();
    writeln!(code, "            need_n234[c01] |= corner_mask; need_n234[c11] |= corner_mask;").unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();
    writeln!(code, "    for gx in 0..5usize {{").unwrap();
    writeln!(code, "        let bx = bx0 + (gx as i32) * 4;").unwrap();
    writeln!(code, "        for gz in 0..5usize {{").unwrap();
    writeln!(code, "            let bz = bz0 + (gz as i32) * 4;").unwrap();
    writeln!(code, "            let col = gx * 5 + gz; let base = col * ny;").unwrap();
    writeln!(code, "            if need_n234[col] == 0 {{ continue; }}").unwrap();
    writeln!(code, "            let m = need_n234[col] & valid_noodle_mask;").unwrap();
    writeln!(code, "            let d2 = &mut out2[base..base + ny];").unwrap();
    writeln!(code, "            let d3 = &mut out3[base..base + ny];").unwrap();
    writeln!(code, "            let d4 = &mut out4[base..base + ny];").unwrap();
    writeln!(code, "            if m == 0 {{ d2.fill({}); d3.fill({}); d4.fill({}); continue; }}", f32_lit(p2.out_const), f32_lit(p3.out_const), f32_lit(p4.out_const)).unwrap();
    writeln!(code, "            let lo = m.trailing_zeros() as usize;").unwrap();
    writeln!(code, "            let hi = 64 - m.leading_zeros() as usize;").unwrap();
    writeln!(code, "            d2[..lo].fill({}); d2[hi..].fill({});", f32_lit(p2.out_const), f32_lit(p2.out_const)).unwrap();
    writeln!(code, "            noises.noise_column({}, bx as f64 * {} + 0.0, bz as f64 * {} + 0.0, y_start + (lo as i32) * y_step, y_step, {}, &mut d2[lo..hi]);", p2.noise_id, f64_lit(p2.xz_scale), f64_lit(p2.xz_scale), f64_lit(p2.y_scale)).unwrap();
    if let Some(m) = p2.mul {
        if let Some(a) = p2.add {
            writeln!(code, "            for v in &mut d2[lo..hi] {{ let l = *v; let p = if l == 0.0f32 {{ 0.0f32 }} else {{ l * {} }}; *v = p + {}; }}", f32_lit(m), f32_lit(a)).unwrap();
        }
    }
    writeln!(code, "            d3[..lo].fill({}); d3[hi..].fill({});", f32_lit(p3.out_const), f32_lit(p3.out_const)).unwrap();
    writeln!(code, "            noises.noise_column({}, bx as f64 * {} + 0.0, bz as f64 * {} + 0.0, y_start + (lo as i32) * y_step, y_step, {}, &mut d3[lo..hi]);", p3.noise_id, f64_lit(p3.xz_scale), f64_lit(p3.xz_scale), f64_lit(p3.y_scale)).unwrap();
    writeln!(code, "            d4[..lo].fill({}); d4[hi..].fill({});", f32_lit(p4.out_const), f32_lit(p4.out_const)).unwrap();
    writeln!(code, "            noises.noise_column({}, bx as f64 * {} + 0.0, bz as f64 * {} + 0.0, y_start + (lo as i32) * y_step, y_step, {}, &mut d4[lo..hi]);", p4.noise_id, f64_lit(p4.xz_scale), f64_lit(p4.xz_scale), f64_lit(p4.y_scale)).unwrap();
    writeln!(code, "        }}").unwrap();
    writeln!(code, "    }}").unwrap();
    writeln!(code, "}}").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_final_cell_squeeze_only(i0: &[f32], out: &mut [f32]) {{").unwrap();
    writeln!(code, "    let n = out.len(); assert!(i0.len() >= n);").unwrap();
    writeln!(code, "    for k in 0..n {{ out[k] = squeeze_f32(i0[k]) + 0.0f32; }}").unwrap();
    writeln!(code, "}}").unwrap();

    let expr_no_beard = emit_cell_expr(&final_graph, final_graph.root, &interp_map, false);
    let expr_with_beard = emit_cell_expr(&final_graph, final_graph.root, &interp_map, true);
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_final_cell_no_beardifier(i0: &[f32], i1: &[f32], i2: &[f32], i3: &[f32], i4: &[f32], out: &mut [f32]) {{").unwrap();
    writeln!(code, "    let n = out.len(); assert!(i0.len() >= n && i1.len() >= n && i2.len() >= n && i3.len() >= n && i4.len() >= n);").unwrap();
    writeln!(code, "    for k in 0..n {{ out[k] = {expr_no_beard}; }}").unwrap();
    writeln!(code, "}}").unwrap();
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "pub fn fill_overworld_final_cell_with_beardifier<F: FnMut(i32, i32, i32) -> f32>(i0: &[f32], i1: &[f32], i2: &[f32], i3: &[f32], i4: &[f32], sx: i32, sy: i32, sz: i32, w: i32, h: i32, mut beardifier: F, out: &mut [f32]) {{").unwrap();
    writeln!(code, "    let n = (w * w * h) as usize; assert!(out.len() >= n && i0.len() >= n && i1.len() >= n && i2.len() >= n && i3.len() >= n && i4.len() >= n);").unwrap();
    writeln!(code, "    let mut k = 0usize; for by in (0..h).rev() {{ for bx in 0..w {{ for bz in 0..w {{ out[k] = {expr_with_beard}; k += 1; }} }} }}").unwrap();
    writeln!(code, "}}").unwrap();

    let cgp = SliceCodegen::analyze(&prelim_graph, prelim_graph.root);
    cgp.emit_struct("PrelimSurfaceEval", prelim_graph.root, false, "OverworldNoises", &mut code);
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "pub fn eval_overworld_preliminary_surface_level<N: OverworldNoises>(noises: &N, x: i32, z: i32) -> f32 {{ PrelimSurfaceEval::new(noises, x, z).eval_root(0) }}").unwrap();

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join("overworld_aot.rs"), code).unwrap();

    // ---- Vanilla 26.3 Nether ----
    let nether_settings: Value = serde_json::from_str(
        &fs::read_to_string(assets_root.join("noise_settings/nether.json")).unwrap(),
    ).unwrap();
    let (mut nether_noise_table, mut nether_noise_ids) = (Vec::new(), HashMap::new());
    let nether_final_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut nether_noise_table, &mut nether_noise_ids);
        let root = c.compile_value(&nether_settings["noise_router"]["final_density"]);
        c.finish(root)
    };
    assert!(nether_noise_table.is_empty(), "vanilla nether final_density uses no NoiseStack noises");
    let mut nether_interps: Vec<(u32, u32)> = Vec::new();
    for (i, n) in nether_final_graph.nodes.iter().enumerate() {
        if let Node::Interpolated { input, cell_size_xz, cell_size_y } = *n {
            assert_eq!((cell_size_xz, cell_size_y), (4, 8));
            nether_interps.push((i as u32, input));
        }
    }
    assert_eq!(nether_interps.len(), 1);
    let nether_interp_map: HashMap<u32, usize> = nether_interps.iter().enumerate().map(|(k, &(idx, _))| (idx, k)).collect();

    let mut nether_code = String::with_capacity(8 * 1024);
    writeln!(nether_code, "// @generated by crates/worldgen-vanilla-aot/build.rs").unwrap();
    let ncg0 = SliceCodegen::analyze(&nether_final_graph, nether_interps[0].1);
    ncg0.emit_struct("FinalNetherInterp0", nether_interps[0].1, true, "NetherNoises", &mut nether_code);

    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "#[inline(always)] pub fn fill_nether_final_slice<N: NetherNoises>(noises: &N, x: i32, z: i32, y_start: i32, y_step: i32, out0: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let mut eval0 = FinalNetherInterp0::new(noises, x, z);").unwrap();
    writeln!(nether_code, "    if out0.len() <= 64 {{").unwrap();
    writeln!(nether_code, "        let ny = out0.len();").unwrap();
    writeln!(nether_code, "        let mut ys = [0i32; 64];").unwrap();
    writeln!(nether_code, "        for i in 0..ny {{ ys[i] = y_start + i as i32 * y_step; }}").unwrap();
    writeln!(nether_code, "        eval0.prefill_blended_batch(&ys[..ny]);").unwrap();
    writeln!(nether_code, "        for i in 0..ny {{").unwrap();
    if !ncg0.yvar_slot.is_empty() { writeln!(nether_code, "            eval0.reset_y();").unwrap(); }
    writeln!(nether_code, "            eval0.set_blended_batch_pos(i);").unwrap();
    writeln!(nether_code, "            out0[i] = eval0.eval_root(ys[i]);").unwrap();
    writeln!(nether_code, "        }}").unwrap();
    writeln!(nether_code, "    }} else {{").unwrap();
    writeln!(nether_code, "        for (i, dst) in out0.iter_mut().enumerate() {{").unwrap();
    if !ncg0.yvar_slot.is_empty() { writeln!(nether_code, "            eval0.reset_y();").unwrap(); }
    writeln!(nether_code, "            *dst = eval0.eval_root(y_start + i as i32 * y_step);").unwrap();
    writeln!(nether_code, "        }}").unwrap();
    writeln!(nether_code, "    }}").unwrap();
    writeln!(nether_code, "}}").unwrap();

    let n_expr_no_beard = emit_cell_expr(&nether_final_graph, nether_final_graph.root, &nether_interp_map, false);
    let n_expr_with_beard = emit_cell_expr(&nether_final_graph, nether_final_graph.root, &nether_interp_map, true);
    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "#[inline(always)] pub fn fill_nether_final_cell_no_beardifier(i0: &[f32], out: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let n = out.len(); assert!(i0.len() >= n);").unwrap();
    writeln!(nether_code, "    for k in 0..n {{ out[k] = {n_expr_no_beard}; }}").unwrap();
    writeln!(nether_code, "}}").unwrap();
    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "pub fn fill_nether_final_cell_with_beardifier<F: FnMut(i32, i32, i32) -> f32>(i0: &[f32], sx: i32, sy: i32, sz: i32, w: i32, h: i32, mut beardifier: F, out: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let n = (w * w * h) as usize; assert!(out.len() >= n && i0.len() >= n);").unwrap();
    writeln!(nether_code, "    let mut k = 0usize; for by in (0..h).rev() {{ for bx in 0..w {{ for bz in 0..w {{ out[k] = {n_expr_with_beard}; k += 1; }} }} }}").unwrap();
    writeln!(nether_code, "}}").unwrap();

    fs::write(out_dir.join("nether_aot.rs"), nether_code).unwrap();
}
