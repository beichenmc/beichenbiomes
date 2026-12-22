//! Vanilla `net.minecraft.world.level.levelgen.synth.*` (26.1.2).

use mc_random::{PositionalRandomFactory, RandomSource, WorldgenRandom};

use crate::mth;

/// `SimplexNoise.GRADIENT` (`SimplexNoise`).
pub const GRADIENT: [[i32; 3]; 16] = [
    [1, 1, 0],
    [-1, 1, 0],
    [1, -1, 0],
    [-1, -1, 0],
    [1, 0, 1],
    [-1, 0, 1],
    [1, 0, -1],
    [-1, 0, -1],
    [0, 1, 1],
    [0, -1, 1],
    [0, 1, -1],
    [0, -1, -1],
    [1, 1, 0],
    [0, -1, 1],
    [-1, 1, 0],
    [0, -1, -1],
];

#[inline]
pub fn grad_dot(g: [i32; 3], x: f64, y: f64, z: f64) -> f64 {
    // `SimplexNoise.dot` (`SimplexNoise`).
    g[0] as f64 * x + g[1] as f64 * y + g[2] as f64 * z
}

// ---------------------------------------------------------------------------
// ImprovedNoise
// ---------------------------------------------------------------------------

/// `ImprovedNoise` (`ImprovedNoise`).
#[derive(Clone, Debug)]
pub struct ImprovedNoise {
    p: [u8; 256],
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
}

impl ImprovedNoise {
    /// `ImprovedNoise(RandomSource)` (`ImprovedNoise`).
    pub fn new(random: &mut RandomSource) -> Self {
        let xo = random.next_double() * 256.0;
        let yo = random.next_double() * 256.0;
        let zo = random.next_double() * 256.0;
        let mut p = [0u8; 256];
        for i in 0..256 {
            p[i] = i as u8;
        }
        for i in 0..256 {
            let offset = random.next_int_bound(256 - i as i32) as usize;
            p.swap(i, i + offset);
        }
        Self { p, xo, yo, zo }
    }

    #[inline]
    fn p(&self, x: i32) -> i32 {
        self.p[(x as u32 as usize) & 0xFF] as i32
    }

    /// `ImprovedNoise.noise(x,y,z)` (`ImprovedNoise`).
    pub fn noise(&self, x: f64, y: f64, z: f64) -> f64 {
        self.noise_scaled(x, y, z, 0.0, 0.0)
    }

    /// `ImprovedNoise.noise` with y-scale (`ImprovedNoise`).
    pub fn noise_scaled(&self, x: f64, y: f64, z: f64, y_scale: f64, y_fudge: f64) -> f64 {
        let x = x + self.xo;
        let y = y + self.yo;
        let z = z + self.zo;
        let xf = mth::floor(x);
        let yf = mth::floor(y);
        let zf = mth::floor(z);
        let xr = x - xf as f64;
        let yr = y - yf as f64;
        let zr = z - zf as f64;
        let yr_fudge = if y_scale != 0.0 {
            let fudge_limit = if y_fudge >= 0.0 && y_fudge < yr {
                y_fudge
            } else {
                yr
            };
            mth::floor(fudge_limit / y_scale + 1.0000000116860974E-7) as f64 * y_scale
        } else {
            0.0
        };
        self.sample_and_lerp(xf, yf, zf, xr, yr - yr_fudge, zr, yr)
    }

    fn sample_and_lerp(
        &self,
        x: i32,
        y: i32,
        z: i32,
        xr: f64,
        yr: f64,
        zr: f64,
        yr_original: f64,
    ) -> f64 {
        let x0 = self.p(x);
        let x1 = self.p(x + 1);
        let xy00 = self.p(x0 + y);
        let xy01 = self.p(x0 + y + 1);
        let xy10 = self.p(x1 + y);
        let xy11 = self.p(x1 + y + 1);
        let d000 = grad_dot(GRADIENT[(self.p(xy00 + z) & 15) as usize], xr, yr, zr);
        let d100 = grad_dot(GRADIENT[(self.p(xy10 + z) & 15) as usize], xr - 1.0, yr, zr);
        let d010 = grad_dot(GRADIENT[(self.p(xy01 + z) & 15) as usize], xr, yr - 1.0, zr);
        let d110 = grad_dot(
            GRADIENT[(self.p(xy11 + z) & 15) as usize],
            xr - 1.0,
            yr - 1.0,
            zr,
        );
        let d001 = grad_dot(GRADIENT[(self.p(xy00 + z + 1) & 15) as usize], xr, yr, zr - 1.0);
        let d101 = grad_dot(
            GRADIENT[(self.p(xy10 + z + 1) & 15) as usize],
            xr - 1.0,
            yr,
            zr - 1.0,
        );
        let d011 = grad_dot(
            GRADIENT[(self.p(xy01 + z + 1) & 15) as usize],
            xr,
            yr - 1.0,
            zr - 1.0,
        );
        let d111 = grad_dot(
            GRADIENT[(self.p(xy11 + z + 1) & 15) as usize],
            xr - 1.0,
            yr - 1.0,
            zr - 1.0,
        );
        let x_alpha = mth::smoothstep(xr);
        let y_alpha = mth::smoothstep(yr_original);
        let z_alpha = mth::smoothstep(zr);
        mth::lerp3(
            x_alpha, y_alpha, z_alpha, d000, d100, d010, d110, d001, d101, d011, d111,
        )
    }
}

// ---------------------------------------------------------------------------
// PerlinNoise
// ---------------------------------------------------------------------------

/// `NormalNoise.NoiseParameters` / `PerlinNoise` amplitudes (`NormalNoise`).
#[derive(Clone, Debug)]
pub struct NoiseParameters {
    pub first_octave: i32,
    pub amplitudes: Vec<f64>,
}

impl NoiseParameters {
    /// The 26.2 document (`{firstOctave, amplitudes}`), or the equivalent view
    /// of a 26.3 document (`{base_octave, octave_count, amplitude_modifiers}`).
    /// The 26.2 list is `octave_count` entries, each the octave's amplitude
    /// modifier (1.0 when the document carries none).
    pub fn from_json(v: &serde_json::Value) -> Self {
        if let (Some(first_octave), Some(amplitudes)) =
            (v["firstOctave"].as_i64(), v["amplitudes"].as_array())
        {
            return Self {
                first_octave: first_octave as i32,
                amplitudes: amplitudes.iter().map(|a| a.as_f64().unwrap()).collect(),
            };
        }
        let base_octave = v["base_octave"]
            .as_i64()
            .unwrap_or_else(|| panic!("noise without base_octave: {v}")) as i32;
        let octave_count = v["octave_count"].as_i64().unwrap_or(1) as i32;
        let modifiers: Vec<f64> = v
            .get("amplitude_modifiers")
            .and_then(|m| m.as_array())
            .map(|a| a.iter().map(|x| x.as_f64().unwrap()).collect())
            .unwrap_or_default();
        let amplitudes = (0..octave_count.max(1) as usize)
            .map(|i| *modifiers.get(i).unwrap_or(&1.0))
            .collect();
        Self {
            first_octave: base_octave,
            amplitudes,
        }
    }

    /// The 26.3 document (`NormalNoise.Parameters.CODEC`,
    /// `NormalNoise`) — `worldgen/noise` at 26.3.
    pub fn from_json263(v: &serde_json::Value) -> crate::synth263::NoiseParameters {
        crate::synth263::NoiseParameters::from_json(v)
    }
}

/// `PerlinNoise` (`PerlinNoise`).
#[derive(Clone, Debug)]
pub struct PerlinNoise {
    noise_levels: Vec<Option<ImprovedNoise>>,
    #[allow(dead_code)]
    first_octave: i32,
    amplitudes: Vec<f64>,
    lowest_freq_value_factor: f64,
    lowest_freq_input_factor: f64,
    max_value: f64,
}

impl PerlinNoise {
    fn skip_octave(random: &mut RandomSource) {
        random.consume_count(262);
    }

    /// `PerlinNoise.create` new-init path (`PerlinNoise`, ctor `useNewInitialization=true`).
    pub fn create(random: &mut RandomSource, first_octave: i32, amplitudes: &[f64]) -> Self {
        Self::new(random, first_octave, amplitudes, true)
    }

    /// `createLegacyForBlendedNoise` / `createLegacyForLegacyNetherBiome`.
    pub fn create_legacy(random: &mut RandomSource, first_octave: i32, amplitudes: &[f64]) -> Self {
        Self::new(random, first_octave, amplitudes, false)
    }

    /// `createLegacyForBlendedNoise` from octave set `-15..=0` (`BlendedNoise`).
    pub fn create_legacy_for_blended_noise(random: &mut RandomSource, octaves: i32, last: i32) -> Self {
        let mut set: Vec<i32> = (octaves..=last).collect();
        set.sort_unstable();
        let (first, amps) = make_amplitudes(&set);
        Self::new(random, first, &amps, false)
    }

    fn new(
        random: &mut RandomSource,
        first_octave: i32,
        amplitudes: &[f64],
        use_new: bool,
    ) -> Self {
        let octaves = amplitudes.len();
        let zero_octave_index = -first_octave;
        let mut noise_levels: Vec<Option<ImprovedNoise>> = (0..octaves).map(|_| None).collect();
        if use_new {
            let positional: PositionalRandomFactory = random.fork_positional();
            for i in 0..octaves {
                if amplitudes[i] != 0.0 {
                    let octave = first_octave + i as i32;
                    let name = format!("octave_{octave}");
                    let mut src = positional.from_hash_of(&name);
                    noise_levels[i] = Some(ImprovedNoise::new(&mut src));
                }
            }
        } else {
            let zero_octave = ImprovedNoise::new(random);
            if zero_octave_index >= 0 && (zero_octave_index as usize) < octaves {
                let amp = amplitudes[zero_octave_index as usize];
                if amp != 0.0 {
                    noise_levels[zero_octave_index as usize] = Some(zero_octave);
                }
            }
            let mut i = zero_octave_index - 1;
            while i >= 0 {
                if (i as usize) < octaves {
                    let amplitude = amplitudes[i as usize];
                    if amplitude != 0.0 {
                        noise_levels[i as usize] = Some(ImprovedNoise::new(random));
                    } else {
                        Self::skip_octave(random);
                    }
                } else {
                    Self::skip_octave(random);
                }
                i -= 1;
            }
            if zero_octave_index < octaves as i32 - 1 {
                panic!("Positive octaves are temporarily disabled");
            }
        }
        let lowest_freq_input_factor = mth::pow(2.0, (-zero_octave_index) as f64);
        let lowest_freq_value_factor =
            mth::pow(2.0, (octaves as i32 - 1) as f64) / (mth::pow(2.0, octaves as f64) - 1.0);
        let mut this = Self {
            noise_levels,
            first_octave,
            amplitudes: amplitudes.to_vec(),
            lowest_freq_value_factor,
            lowest_freq_input_factor,
            max_value: 0.0,
        };
        this.max_value = this.edge_value(2.0);
        this
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }

    pub fn max_broken_value(&self, y_scale: f64) -> f64 {
        self.edge_value(y_scale + 2.0)
    }

    fn edge_value(&self, noise_value: f64) -> f64 {
        let mut value = 0.0;
        let mut value_factor = self.lowest_freq_value_factor;
        for i in 0..self.noise_levels.len() {
            if self.noise_levels[i].is_some() {
                value += self.amplitudes[i] * noise_value * value_factor;
            }
            value_factor /= 2.0;
        }
        value
    }

    /// `getOctaveNoise` (`PerlinNoise`).
    pub fn get_octave_noise(&self, i: usize) -> Option<&ImprovedNoise> {
        let idx = self.noise_levels.len() - 1 - i;
        self.noise_levels.get(idx).and_then(|n| n.as_ref())
    }

    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        self.get_value_scaled(x, y, z, 0.0, 0.0)
    }

    /// `PerlinNoise.getValue` (`PerlinNoise`).
    pub fn get_value_scaled(&self, x: f64, y: f64, z: f64, y_scale: f64, y_fudge: f64) -> f64 {
        let mut value = 0.0;
        let mut factor = self.lowest_freq_input_factor;
        let mut value_factor = self.lowest_freq_value_factor;
        for i in 0..self.noise_levels.len() {
            if let Some(noise) = &self.noise_levels[i] {
                let noise_val = noise.noise_scaled(
                    mth::wrap(x * factor),
                    mth::wrap(y * factor),
                    mth::wrap(z * factor),
                    y_scale * factor,
                    y_fudge * factor,
                );
                value += self.amplitudes[i] * noise_val * value_factor;
            }
            factor *= 2.0;
            value_factor /= 2.0;
        }
        value
    }
}

fn make_amplitudes(octave_set: &[i32]) -> (i32, Vec<f64>) {
    let first = *octave_set.iter().min().unwrap();
    let last = *octave_set.iter().max().unwrap();
    let low_freq = -first;
    let high_freq = last;
    let octaves = low_freq + high_freq + 1;
    let mut amplitudes = vec![0.0; octaves as usize];
    for &octave in octave_set {
        amplitudes[(octave + low_freq) as usize] = 1.0;
    }
    (-low_freq, amplitudes)
}

// ---------------------------------------------------------------------------
// NormalNoise
// ---------------------------------------------------------------------------

/// `NormalNoise` (`NormalNoise`).
#[derive(Clone, Debug)]
pub struct NormalNoise {
    value_factor: f64,
    first: PerlinNoise,
    second: PerlinNoise,
    max_value: f64,
}

impl NormalNoise {
    /// `NormalNoise.create` (`NormalNoise`).
    pub fn create(random: &mut RandomSource, params: &NoiseParameters) -> Self {
        Self::new(random, params, true)
    }

    /// `createLegacyNetherBiome` (`NormalNoise`).
    pub fn create_legacy_nether_biome(random: &mut RandomSource, params: &NoiseParameters) -> Self {
        Self::new(random, params, false)
    }

    fn new(random: &mut RandomSource, params: &NoiseParameters, use_new: bool) -> Self {
        let first_octave = params.first_octave;
        let amplitudes = &params.amplitudes;
        let first = if use_new {
            PerlinNoise::create(random, first_octave, amplitudes)
        } else {
            PerlinNoise::create_legacy(random, first_octave, amplitudes)
        };
        let second = if use_new {
            PerlinNoise::create(random, first_octave, amplitudes)
        } else {
            PerlinNoise::create_legacy(random, first_octave, amplitudes)
        };
        let mut min_octave = i32::MAX;
        let mut max_octave = i32::MIN;
        for (i, &amp) in amplitudes.iter().enumerate() {
            if amp != 0.0 {
                min_octave = min_octave.min(i as i32);
                max_octave = max_octave.max(i as i32);
            }
        }
        // Java `int` arithmetic wraps (`NormalNoise`): with no
        // non-zero amplitude the span is `MIN_VALUE - MAX_VALUE == 1`.
        let value_factor = 0.16666666666666666 / expected_deviation(max_octave.wrapping_sub(min_octave));
        let max_value = (first.max_value() + second.max_value()) * value_factor;
        Self {
            value_factor,
            first,
            second,
            max_value,
        }
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }

    /// `NormalNoise.getValue` (`NormalNoise`).
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f64 {
        const INPUT_FACTOR: f64 = 1.0181268882175227;
        (self.first.get_value(x, y, z)
            + self.second.get_value(x * INPUT_FACTOR, y * INPUT_FACTOR, z * INPUT_FACTOR))
            * self.value_factor
    }
}

fn expected_deviation(octave_span: i32) -> f64 {
    0.1 * (1.0 + 1.0 / (octave_span as f64 + 1.0))
}

// ---------------------------------------------------------------------------
// SimplexNoise / PerlinSimplexNoise
// ---------------------------------------------------------------------------

/// `SimplexNoise` (`SimplexNoise`).
#[derive(Clone, Debug)]
pub struct SimplexNoise {
    p: [i32; 256],
    pub xo: f64,
    pub yo: f64,
    pub zo: f64,
}

impl SimplexNoise {
    pub fn new(random: &mut RandomSource) -> Self {
        Self::from_parts(
            random.next_double(),
            random.next_double(),
            random.next_double(),
            |bound| random.next_int_bound(bound),
        )
    }

    pub fn from_worldgen(random: &mut WorldgenRandom) -> Self {
        Self::from_parts(
            random.next_double(),
            random.next_double(),
            random.next_double(),
            |bound| random.next_int_bound(bound),
        )
    }

    fn from_parts(
        d0: f64,
        d1: f64,
        d2: f64,
        mut next_int_bound: impl FnMut(i32) -> i32,
    ) -> Self {
        let xo = d0 * 256.0;
        let yo = d1 * 256.0;
        let zo = d2 * 256.0;
        let mut p = [0i32; 256];
        for i in 0..256 {
            p[i] = i as i32;
        }
        for ix in 0..256 {
            let offset = next_int_bound(256 - ix as i32) as usize;
            p.swap(ix, offset + ix);
        }
        Self { p, xo, yo, zo }
    }

    #[inline]
    fn p(&self, x: i32) -> i32 {
        self.p[(x as u32 as usize) & 0xFF]
    }

    fn corner(index: usize, x: f64, y: f64, z: f64, base: f64) -> f64 {
        let mut t0 = base - x * x - y * y - z * z;
        if t0 < 0.0 {
            0.0
        } else {
            t0 *= t0;
            t0 * t0 * grad_dot(GRADIENT[index], x, y, z)
        }
    }

    /// 2D `getValue` (`SimplexNoise`).
    pub fn get_value_2d(&self, xin: f64, yin: f64) -> f64 {
        let sqrt3 = mth::sqrt(3.0);
        let f2 = 0.5 * (sqrt3 - 1.0);
        let g2 = (3.0 - sqrt3) / 6.0;
        let s = (xin + yin) * f2;
        let i = mth::floor(xin + s);
        let j = mth::floor(yin + s);
        let t = (i + j) as f64 * g2;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let x1 = x0 - i1 as f64 + g2;
        let y1 = y0 - j1 as f64 + g2;
        let x2 = x0 - 1.0 + 2.0 * g2;
        let y2 = y0 - 1.0 + 2.0 * g2;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let gi0 = (self.p(ii + self.p(jj)) % 12) as usize;
        let gi1 = (self.p(ii + i1 + self.p(jj + j1)) % 12) as usize;
        let gi2 = (self.p(ii + 1 + self.p(jj + 1)) % 12) as usize;
        let n0 = Self::corner(gi0, x0, y0, 0.0, 0.5);
        let n1 = Self::corner(gi1, x1, y1, 0.0, 0.5);
        let n2 = Self::corner(gi2, x2, y2, 0.0, 0.5);
        70.0 * (n0 + n1 + n2)
    }

    /// 3D `getValue` (`SimplexNoise`).
    pub fn get_value_3d(&self, xin: f64, yin: f64, zin: f64) -> f64 {
        let s = (xin + yin + zin) * 0.3333333333333333;
        let i = mth::floor(xin + s);
        let j = mth::floor(yin + s);
        let k = mth::floor(zin + s);
        let t = (i + j + k) as f64 * 0.16666666666666666;
        let x0 = xin - (i as f64 - t);
        let y0 = yin - (j as f64 - t);
        let z0 = zin - (k as f64 - t);
        let (i1, j1, k1, i2, j2, k2) = if x0 >= y0 {
            if y0 >= z0 {
                (1, 0, 0, 1, 1, 0)
            } else if x0 >= z0 {
                (1, 0, 0, 1, 0, 1)
            } else {
                (0, 0, 1, 1, 0, 1)
            }
        } else if y0 < z0 {
            (0, 0, 1, 0, 1, 1)
        } else if x0 < z0 {
            (0, 1, 0, 0, 1, 1)
        } else {
            (0, 1, 0, 1, 1, 0)
        };
        let x1 = x0 - i1 as f64 + 0.16666666666666666;
        let y1 = y0 - j1 as f64 + 0.16666666666666666;
        let z1 = z0 - k1 as f64 + 0.16666666666666666;
        let x2 = x0 - i2 as f64 + 0.3333333333333333;
        let y2 = y0 - j2 as f64 + 0.3333333333333333;
        let z2 = z0 - k2 as f64 + 0.3333333333333333;
        let x3 = x0 - 1.0 + 0.5;
        let y3 = y0 - 1.0 + 0.5;
        let z3 = z0 - 1.0 + 0.5;
        let ii = i & 0xFF;
        let jj = j & 0xFF;
        let kk = k & 0xFF;
        let gi0 = (self.p(ii + self.p(jj + self.p(kk))) % 12) as usize;
        let gi1 = (self.p(ii + i1 + self.p(jj + j1 + self.p(kk + k1))) % 12) as usize;
        let gi2 = (self.p(ii + i2 + self.p(jj + j2 + self.p(kk + k2))) % 12) as usize;
        let gi3 = (self.p(ii + 1 + self.p(jj + 1 + self.p(kk + 1))) % 12) as usize;
        let n0 = Self::corner(gi0, x0, y0, z0, 0.6);
        let n1 = Self::corner(gi1, x1, y1, z1, 0.6);
        let n2 = Self::corner(gi2, x2, y2, z2, 0.6);
        let n3 = Self::corner(gi3, x3, y3, z3, 0.6);
        32.0 * (n0 + n1 + n2 + n3)
    }
}

/// `PerlinSimplexNoise` (`PerlinSimplexNoise`).
#[derive(Clone, Debug)]
pub struct PerlinSimplexNoise {
    noise_levels: Vec<Option<SimplexNoise>>,
    highest_freq_value_factor: f64,
    highest_freq_input_factor: f64,
}

impl PerlinSimplexNoise {
    pub fn new(random: &mut RandomSource, octave_set: &[i32]) -> Self {
        let first = *octave_set.iter().min().unwrap();
        let last = *octave_set.iter().max().unwrap();
        let low_freq = -first;
        let high_freq = last;
        let octaves = (low_freq + high_freq + 1) as usize;
        let zero_octave = SimplexNoise::new(random);
        let zero_octave_index = high_freq;
        let mut noise_levels: Vec<Option<SimplexNoise>> = (0..octaves).map(|_| None).collect();
        let contains = |v: i32| octave_set.contains(&v);
        if zero_octave_index >= 0
            && (zero_octave_index as usize) < octaves
            && contains(0)
        {
            noise_levels[zero_octave_index as usize] = Some(zero_octave.clone());
        }
        for i in (zero_octave_index + 1)..octaves as i32 {
            if i >= 0 && contains(zero_octave_index - i) {
                noise_levels[i as usize] = Some(SimplexNoise::new(random));
            } else {
                random.consume_count(262);
            }
        }
        if high_freq > 0 {
            // `PerlinSimplexNoise` — high-frequency octaves reseed
            // from the zero octave's 3D value.
            let positive_seed =
                (zero_octave.get_value_3d(zero_octave.xo, zero_octave.yo, zero_octave.zo)
                    * 9.223372036854776E18) as i64;
            let mut high = WorldgenRandom::new(RandomSource::create(positive_seed));
            let mut i = zero_octave_index - 1;
            while i >= 0 {
                if (i as usize) < octaves && contains(zero_octave_index - i) {
                    noise_levels[i as usize] = Some(SimplexNoise::from_worldgen(&mut high));
                } else {
                    high.consume_count(262);
                }
                i -= 1;
            }
        }
        let highest_freq_input_factor = mth::pow(2.0, high_freq as f64);
        let highest_freq_value_factor = 1.0 / (mth::pow(2.0, octaves as f64) - 1.0);
        Self {
            noise_levels,
            highest_freq_value_factor,
            highest_freq_input_factor,
        }
    }

    pub fn get_value(&self, x: f64, y: f64, use_noise_start: bool) -> f64 {
        let mut value = 0.0;
        let mut factor = self.highest_freq_input_factor;
        let mut value_factor = self.highest_freq_value_factor;
        for noise in &self.noise_levels {
            if let Some(n) = noise {
                let xx = x * factor + if use_noise_start { n.xo } else { 0.0 };
                let yy = y * factor + if use_noise_start { n.yo } else { 0.0 };
                value += n.get_value_2d(xx, yy) * value_factor;
            }
            factor /= 2.0;
            value_factor *= 2.0;
        }
        value
    }
}

// ---------------------------------------------------------------------------
// BlendedNoise
// ---------------------------------------------------------------------------

/// `BlendedNoise` (`BlendedNoise`).
#[derive(Clone, Debug)]
pub struct BlendedNoise {
    min_limit: PerlinNoise,
    max_limit: PerlinNoise,
    main: PerlinNoise,
    xz_multiplier: f64,
    y_multiplier: f64,
    xz_factor: f64,
    y_factor: f64,
    smear_scale_multiplier: f64,
    max_value: f64,
    #[allow(dead_code)]
    xz_scale: f64,
    #[allow(dead_code)]
    y_scale: f64,
}

impl BlendedNoise {
    pub fn create_unseeded(
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear: f64,
    ) -> Self {
        Self::with_random(
            &mut RandomSource::xoroshiro(0),
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear,
        )
    }

    /// `BlendedNoise(RandomSource, ...)` (`BlendedNoise`).
    pub fn with_random(
        random: &mut RandomSource,
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    ) -> Self {
        let min_limit = PerlinNoise::create_legacy_for_blended_noise(random, -15, 0);
        let max_limit = PerlinNoise::create_legacy_for_blended_noise(random, -15, 0);
        let main = PerlinNoise::create_legacy_for_blended_noise(random, -7, 0);
        let xz_multiplier = 684.412 * xz_scale;
        let y_multiplier = 684.412 * y_scale;
        let max_value = min_limit.max_broken_value(y_multiplier);
        Self {
            min_limit,
            max_limit,
            main,
            xz_multiplier,
            y_multiplier,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
            max_value,
            xz_scale,
            y_scale,
        }
    }

    pub fn max_value(&self) -> f64 {
        self.max_value
    }

    /// `BlendedNoise.compute` (`BlendedNoise`).
    pub fn compute(&self, block_x: i32, block_y: i32, block_z: i32) -> f64 {
        let limit_x = block_x as f64 * self.xz_multiplier;
        let limit_y = block_y as f64 * self.y_multiplier;
        let limit_z = block_z as f64 * self.xz_multiplier;
        let main_x = limit_x / self.xz_factor;
        let main_y = limit_y / self.y_factor;
        let main_z = limit_z / self.xz_factor;
        let limit_smear = self.y_multiplier * self.smear_scale_multiplier;
        let main_smear = limit_smear / self.y_factor;
        let mut blend_min = 0.0;
        let mut blend_max = 0.0;
        let mut main_noise_value = 0.0;
        let mut pow = 1.0;
        for i in 0..8 {
            if let Some(noise) = self.main.get_octave_noise(i) {
                main_noise_value += noise.noise_scaled(
                    mth::wrap(main_x * pow),
                    mth::wrap(main_y * pow),
                    mth::wrap(main_z * pow),
                    main_smear * pow,
                    main_y * pow,
                ) / pow;
            }
            pow /= 2.0;
        }
        let factor = (main_noise_value / 10.0 + 1.0) / 2.0;
        let is_max = factor >= 1.0;
        let is_min = factor <= 0.0;
        pow = 1.0;
        for i in 0..16 {
            let wx = mth::wrap(limit_x * pow);
            let wy = mth::wrap(limit_y * pow);
            let wz = mth::wrap(limit_z * pow);
            let y_scale_pow = limit_smear * pow;
            if !is_max {
                if let Some(min_noise) = self.min_limit.get_octave_noise(i) {
                    blend_min += min_noise.noise_scaled(wx, wy, wz, y_scale_pow, limit_y * pow) / pow;
                }
            }
            if !is_min {
                if let Some(max_noise) = self.max_limit.get_octave_noise(i) {
                    blend_max += max_noise.noise_scaled(wx, wy, wz, y_scale_pow, limit_y * pow) / pow;
                }
            }
            pow /= 2.0;
        }
        mth::clamped_lerp(factor, blend_min / 512.0, blend_max / 512.0) / 128.0
    }
}
