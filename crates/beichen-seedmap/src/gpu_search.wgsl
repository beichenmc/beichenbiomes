// BeichenMC / BeichenBiomes — General-Purpose Exact Vanilla 26.4 Vulkan Compute Seed Screener
// 1 workgroup (64 threads) = 1 seed:
// - Parallel 46-octave SLM initialization (11.96 KB packed, odd stride 65 -> near-zero bank conflicts)
// - Full 57-biome exact Vanilla 26.4 OverworldBiomeBuilder classifier (BiomeId 0..=56)
// - Supports arbitrary compiled SeedFilter conditions: Center Allow/Deny, Scatter Perimeter,
//   Required Structures (Linear/Triangular Java LCG), Biome/Category Coverage %, Diversity, and Salt!

struct DispatchParams {
    start_seed_lo: u32,
    start_seed_hi: u32,
    salt_xor_lo: u32,
    salt_xor_hi: u32,
    num_seeds: u32,
    grid_x: u32,
    mode: u32,      // 0 = parity dump (25 pts/seed), 1 = filter search
    max_out: u32,
}

struct ChannelDesc {
    md5_lo: vec2<u32>,
    md5_hi: vec2<u32>,
}

struct OctaveDesc {
    oct_md5_lo: vec2<u32>,
    oct_md5_hi: vec2<u32>,
    channel_half: u32,
    pad0: u32,
    freq: f32,
    amp: f32,
}

struct CenterRule {
    allow_mask: vec2<u32>,
    deny_mask: vec2<u32>,
    radius: i32,
    has_allow: u32,
    has_deny: u32,
    pad0: u32,
}

struct StructRule {
    valid_mask: vec2<u32>,
    spacing: i32,
    separation: i32,
    salt: i32,
    spread_type: u32, // 0 = linear, 1 = triangular
    min_cx: i32,
    max_cx: i32,
    gx_min: i32,
    gx_count: u32,
    gz_min: i32,
    gz_count: u32,
    min_count: u32,
    max_count: u32,    // 0xFFFFFFFF = no upper cap; 0 = strict exclusion (e.g. no_ancients)
    min_per_quad: u32, // minimum valid instances in EACH quadrant (NW, NE, SW, SE)
    flags: u32,        // bit 0: AncientCity, bit 1: TrialChambers
}

struct CovRule {
    mask: vec2<u32>,
    min_count: u32,
    max_count: u32, // 0xFFFFFFFF = no upper cap
}

struct FilterSpec {
    channels: array<ChannelDesc, 6>,
    octaves: array<OctaveDesc, 46>,

    num_center_rules: u32,
    has_arena_00: u32,
    has_scatter: u32,
    num_struct_rules: u32,
    has_grid: u32,
    arena_radius: i32,
    arena_max_water: u32,
    arena_min_mountain: u32,
    arena_ban_mask: vec2<u32>,
    arena_water_mask: vec2<u32>,
    arena_mountain_mask: vec2<u32>,

    scatter_radius: i32,
    scatter_inner_radius: i32, // 0 = single ring (ScatterPerimeter), >0 = dual inner border band
    scatter_step: i32,
    scatter_steps: u32,        // samples per edge (1 ring = 4*steps, 2 rings = 8*steps)
    scatter_max_bad: u32,
    scatter_min_lush: u32,
    scatter_max_run: u32,
    scatter_edge_continuous: u32, // 1 = evaluate each edge contiguously (BorderInnerBand), 0 = legacy interleaved
    scatter_bad_mask: vec2<u32>,
    scatter_lush_mask: vec2<u32>,

    grid_radius: i32,
    grid_step: i32,
    grid_side: u32,
    min_distinct_land: u32,
    num_cov_rules: u32,
    pad_g0: u32,
    water_mask: vec2<u32>,

    center_rules: array<CenterRule, 4>,
    struct_rules: array<StructRule, 6>,
    cov_rules: array<CovRule, 8>,
}

struct ParitySample {
    t: f32,
    h: f32,
    c: f32,
    e: f32,
    w: f32,
    biome: u32,
    pad0: u32,
    pad1: u32,
}

struct OutHeader {
    out_count: atomic<u32>,
}

@group(0) @binding(0) var<uniform> params: DispatchParams;
@group(0) @binding(1) var<storage, read> spec: FilterSpec;
@group(0) @binding(2) var<storage, read_write> out_hdr: OutHeader;
@group(0) @binding(3) var<storage, read_write> out_seeds: array<u32>;
@group(0) @binding(4) var<storage, read_write> parity_out: array<ParitySample>;

// ---------------------------------------------------------------------------
// Workgroup Shared Local Memory (~14.8 KB total -> high occupancy)
// ---------------------------------------------------------------------------

const PERM_STRIDE: u32 = 65u;
var<workgroup> wg_perm: array<u32, 2990>; // 46 * 65
var<workgroup> wg_off_i: array<vec3<i32>, 46>;
var<workgroup> wg_off_f: array<vec3<f32>, 46>;
var<workgroup> wg_ay0: array<f32, 46>;
var<workgroup> wg_root: vec4<u32>;
var<workgroup> wg_chan: array<vec4<u32>, 12>;
var<workgroup> wg_scratch: array<u32, 64>;
var<workgroup> wg_scratch2: array<u32, 64>;
var<workgroup> wg_alive: u32;
var<workgroup> wg_run_state: vec4<u32>; // (bad, cur_run, worst_run, lush)
var<workgroup> wg_quad_counts: array<u32, 5>; // (total, nw, ne, sw, se)
var<workgroup> wg_cov_counts: array<u32, 8>;
var<workgroup> wg_seen_land: vec2<u32>;

// ---------------------------------------------------------------------------
// 64-bit unsigned arithmetic via vec2<u32> (x = lo, y = hi)
// ---------------------------------------------------------------------------

fn u64_add(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let lo = a.x + b.x;
    let carry = select(0u, 1u, lo < a.x);
    return vec2<u32>(lo, a.y + b.y + carry);
}

fn u64_xor(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    return vec2<u32>(a.x ^ b.x, a.y ^ b.y);
}

fn mul32_wide(a: u32, b: u32) -> vec2<u32> {
    let a0 = a & 0xFFFFu;
    let a1 = a >> 16u;
    let b0 = b & 0xFFFFu;
    let b1 = b >> 16u;
    let p00 = a0 * b0;
    let p01 = a0 * b1;
    let p10 = a1 * b0;
    let p11 = a1 * b1;
    let mid0 = (p00 >> 16u) + (p01 & 0xFFFFu) + (p10 & 0xFFFFu);
    let lo = (p00 & 0xFFFFu) | (mid0 << 16u);
    let hi = p11 + (p01 >> 16u) + (p10 >> 16u) + (mid0 >> 16u);
    return vec2<u32>(lo, hi);
}

fn u64_mul(a: vec2<u32>, b: vec2<u32>) -> vec2<u32> {
    let p = mul32_wide(a.x, b.x);
    return vec2<u32>(p.x, p.y + a.x * b.y + a.y * b.x);
}

fn u64_shr(a: vec2<u32>, k: u32) -> vec2<u32> {
    return vec2<u32>((a.x >> k) | (a.y << (32u - k)), a.y >> k);
}

fn u64_shl21(a: vec2<u32>) -> vec2<u32> {
    return vec2<u32>(a.x << 21u, (a.y << 21u) | (a.x >> 11u));
}

fn u64_rotl17(a: vec2<u32>) -> vec2<u32> {
    return vec2<u32>((a.x << 17u) | (a.y >> 15u), (a.y << 17u) | (a.x >> 15u));
}

fn u64_rotl28(a: vec2<u32>) -> vec2<u32> {
    return vec2<u32>((a.x << 28u) | (a.y >> 4u), (a.y << 28u) | (a.x >> 4u));
}

fn u64_rotl49(a: vec2<u32>) -> vec2<u32> {
    return vec2<u32>((a.y << 17u) | (a.x >> 15u), (a.x << 17u) | (a.y >> 15u));
}

fn i32_to_u64(v: i32) -> vec2<u32> {
    return vec2<u32>(bitcast<u32>(v), select(0u, 0xFFFFFFFFu, v < 0));
}

fn mix_stafford13(z_in: vec2<u32>) -> vec2<u32> {
    let c1 = vec2<u32>(0x1ce4e5b9u, 0xbf58476du);
    let c2 = vec2<u32>(0x133111ebu, 0x94d049bbu);
    var z = u64_mul(u64_xor(z_in, u64_shr(z_in, 30u)), c1);
    z = u64_mul(u64_xor(z, u64_shr(z, 27u)), c2);
    return u64_xor(z, u64_shr(z, 31u));
}

struct Xoro {
    lo: vec2<u32>,
    hi: vec2<u32>,
}

fn xoro_from_lo_hi(lo_in: vec2<u32>, hi_in: vec2<u32>) -> Xoro {
    var lo = lo_in;
    var hi = hi_in;
    if ((lo.x | lo.y | hi.x | hi.y) == 0u) {
        lo = vec2<u32>(0x7f4a7c15u, 0x9e3779b9u);
        hi = vec2<u32>(0xf3bcc909u, 0x6a09e667u);
    }
    return Xoro(lo, hi);
}

fn xoro_from_seed(seed: vec2<u32>) -> Xoro {
    let silver = vec2<u32>(0xf3bcc909u, 0x6a09e667u);
    let golden = vec2<u32>(0x7f4a7c15u, 0x9e3779b9u);
    let l = u64_xor(seed, silver);
    let h = u64_add(l, golden);
    return xoro_from_lo_hi(mix_stafford13(l), mix_stafford13(h));
}

fn xoro_next_long(x: ptr<function, Xoro>) -> vec2<u32> {
    let s0 = (*x).lo;
    var s1 = (*x).hi;
    let res = u64_add(u64_rotl17(u64_add(s0, s1)), s0);
    s1 = u64_xor(s1, s0);
    (*x).lo = u64_xor(u64_xor(u64_rotl49(s0), s1), u64_shl21(s1));
    (*x).hi = u64_rotl28(s1);
    return res;
}

fn xoro_next_int_bound_256(x: ptr<function, Xoro>, bound: u32) -> u32 {
    var r = xoro_next_long(x).x;
    var lo16 = (r & 0xFFFFu) * bound;
    var hi16 = (r >> 16u) * bound + (lo16 >> 16u);
    var frac = (hi16 << 16u) | (lo16 & 0xFFFFu);
    if (frac < bound) {
        let rem = (0u - bound) % bound;
        while (frac < rem) {
            r = xoro_next_long(x).x;
            lo16 = (r & 0xFFFFu) * bound;
            hi16 = (r >> 16u) * bound + (lo16 >> 16u);
            frac = (hi16 << 16u) | (lo16 & 0xFFFFu);
        }
    }
    return hi16 >> 16u;
}

// ---------------------------------------------------------------------------
// 48-bit Java LCG (RandomSpreadStructurePlacement: Linear & Triangular)
// ---------------------------------------------------------------------------

fn java_set_seed(s: vec2<u32>) -> vec2<u32> {
    let lcg_mult = vec2<u32>(0xdeece66du, 0x00000005u);
    let x = u64_xor(s, lcg_mult);
    return vec2<u32>(x.x, x.y & 0xFFFFu);
}

fn java_next31(seed_ptr: ptr<function, vec2<u32>>) -> u32 {
    let lcg_mult = vec2<u32>(0xdeece66du, 0x00000005u);
    let lcg_add = vec2<u32>(11u, 0u);
    let n = u64_add(u64_mul(*seed_ptr, lcg_mult), lcg_add);
    *seed_ptr = vec2<u32>(n.x, n.y & 0xFFFFu);
    return (((*seed_ptr).y & 0xFFFFu) << 15u) | ((*seed_ptr).x >> 17u);
}

fn java_next_int_bound(seed_ptr: ptr<function, vec2<u32>>, bound: u32) -> u32 {
    if ((bound & (bound - 1u)) == 0u) {
        let bits = java_next31(seed_ptr);
        let p = mul32_wide(bound, bits);
        return (p.y << 1u) | (p.x >> 31u);
    }
    var out = 0u;
    loop {
        let bits = java_next31(seed_ptr);
        let val = bits % bound;
        let check = i32(bits - val + (bound - 1u));
        if (check >= 0) {
            out = val;
            break;
        }
    }
    return out;
}

fn struct_potential_chunk(eff_seed: vec2<u32>, gx: i32, gz: i32, spacing: i32, separation: i32, salt: i32, spread_type: u32) -> vec2<i32> {
    let k_rx = vec2<u32>(0x9939f508u, 0x0000004fu); // 341873128712
    let k_rz = vec2<u32>(0xf1565bd5u, 0x0000001eu); // 132897987541
    var s = u64_mul(i32_to_u64(gx), k_rx);
    s = u64_add(s, u64_mul(i32_to_u64(gz), k_rz));
    s = u64_add(s, eff_seed);
    s = u64_add(s, i32_to_u64(salt));
    var rng = java_set_seed(s);
    let lim = u32(max(spacing - separation, 1));
    var ox: i32;
    var oz: i32;
    if (spread_type == 1u) {
        ox = i32((java_next_int_bound(&rng, lim) + java_next_int_bound(&rng, lim)) >> 1u);
        oz = i32((java_next_int_bound(&rng, lim) + java_next_int_bound(&rng, lim)) >> 1u);
    } else {
        ox = i32(java_next_int_bound(&rng, lim));
        oz = i32(java_next_int_bound(&rng, lim));
    }
    return vec2<i32>(gx * spacing + ox, gz * spacing + oz);
}

// ---------------------------------------------------------------------------
// SLM Permutation Table & Exact Vanilla 26.4 Perlin Sampling
// ---------------------------------------------------------------------------

fn perm_get(base: u32, idx: u32) -> u32 {
    let i = idx & 255u;
    let w = wg_perm[base + (i >> 2u)];
    return (w >> ((i & 3u) << 3u)) & 0xFFu;
}

fn perm_set(base: u32, idx: u32, val: u32) {
    let i = idx & 255u;
    let wi = base + (i >> 2u);
    let shift = (i & 3u) << 3u;
    let mask = ~(0xFFu << shift);
    wg_perm[wi] = (wg_perm[wi] & mask) | ((val & 0xFFu) << shift);
}

fn smoothstep_mc(t: f32) -> f32 {
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

fn grad_dot(h_in: u32, x: f32, y: f32, z: f32) -> f32 {
    let h = h_in & 15u;
    let u = select(y, x, h < 8u);
    let v = select(select(z, x, (h & 13u) == 12u), y, h < 4u);
    let a = select(u, -u, (h & 1u) != 0u);
    let b = select(v, -v, (h & 2u) != 0u);
    return a + b;
}

fn perlin_eval_core(base: u32, fx: i32, fy: i32, fz: i32, rx: f32, ry: f32, rz: f32, ax: f32, ay: f32, az: f32) -> f32 {
    let x0 = perm_get(base, u32(fx));
    let x1 = perm_get(base, u32(fx + 1));
    let ufy = u32(fy);
    let xy00 = perm_get(base, x0 + ufy);
    let xy01 = perm_get(base, x0 + ufy + 1u);
    let xy10 = perm_get(base, x1 + ufy);
    let xy11 = perm_get(base, x1 + ufy + 1u);
    let ufz = u32(fz);

    let rx1 = rx - 1.0;
    let ry1 = ry - 1.0;
    let rz1 = rz - 1.0;

    let d000 = grad_dot(perm_get(base, xy00 + ufz), rx, ry, rz);
    let d100 = grad_dot(perm_get(base, xy10 + ufz), rx1, ry, rz);
    let d010 = grad_dot(perm_get(base, xy01 + ufz), rx, ry1, rz);
    let d110 = grad_dot(perm_get(base, xy11 + ufz), rx1, ry1, rz);
    let d001 = grad_dot(perm_get(base, xy00 + ufz + 1u), rx, ry, rz1);
    let d101 = grad_dot(perm_get(base, xy10 + ufz + 1u), rx1, ry, rz1);
    let d011 = grad_dot(perm_get(base, xy01 + ufz + 1u), rx, ry1, rz1);
    let d111 = grad_dot(perm_get(base, xy11 + ufz + 1u), rx1, ry1, rz1);

    let lx00 = mix(d000, d100, ax);
    let lx10 = mix(d010, d110, ax);
    let lx01 = mix(d001, d101, ax);
    let lx11 = mix(d011, d111, ax);
    let ly0 = mix(lx00, lx10, ay);
    let ly1 = mix(lx01, lx11, ay);
    return mix(ly0, ly1, az);
}

fn sample_oct_y0(oct: u32, x: f32, z: f32) -> f32 {
    let freq = spec.octaves[oct].freq;
    let amp = spec.octaves[oct].amp;
    let off_i = wg_off_i[oct];
    let off_f = wg_off_f[oct];

    let xf = x * freq;
    let xi = i32(floor(xf));
    let xfrac = (xf - f32(xi)) + off_f.x;
    let xcarry = select(0, 1, xfrac >= 1.0);
    let fx = xi + off_i.x + xcarry;
    let rx = xfrac - f32(xcarry);

    let zf = z * freq;
    let zi = i32(floor(zf));
    let zfrac = (zf - f32(zi)) + off_f.z;
    let zcarry = select(0, 1, zfrac >= 1.0);
    let fz = zi + off_i.z + zcarry;
    let rz = zfrac - f32(zcarry);

    let fy = off_i.y;
    let ry = off_f.y;
    let ay = wg_ay0[oct];

    let base = oct * PERM_STRIDE;
    return amp * perlin_eval_core(base, fx, fy, fz, rx, ry, rz, smoothstep_mc(rx), ay, smoothstep_mc(rz));
}

fn sample_oct_z0(oct: u32, x: f32, y: f32) -> f32 {
    let freq = spec.octaves[oct].freq;
    let amp = spec.octaves[oct].amp;
    let off_i = wg_off_i[oct];
    let off_f = wg_off_f[oct];

    let xf = x * freq;
    let xi = i32(floor(xf));
    let xfrac = (xf - f32(xi)) + off_f.x;
    let xcarry = select(0, 1, xfrac >= 1.0);
    let fx = xi + off_i.x + xcarry;
    let rx = xfrac - f32(xcarry);

    let yf = y * freq;
    let yi = i32(floor(yf));
    let yfrac = (yf - f32(yi)) + off_f.y;
    let ycarry = select(0, 1, yfrac >= 1.0);
    let fy = yi + off_i.y + ycarry;
    let ry = yfrac - f32(ycarry);

    let fz = off_i.z;
    let rz = off_f.z;
    let az = smoothstep_mc(rz);

    let base = oct * PERM_STRIDE;
    return amp * perlin_eval_core(base, fx, fy, fz, rx, ry, rz, smoothstep_mc(rx), smoothstep_mc(ry), az);
}

// ---------------------------------------------------------------------------
// Exact 52-Surface-Biome Vanilla 26.4 OverworldBiomeBuilder -> BiomeId (0..=51)
// Matches `crates/beichen-seedmap/src/biome.rs` BiomeId discriminants 1:1!
// ---------------------------------------------------------------------------

fn bit_in_mask(mask: vec2<u32>, biome: u32) -> bool {
    if (biome < 32u) {
        return (mask.x & (1u << biome)) != 0u;
    }
    return (mask.y & (1u << (biome - 32u))) != 0u;
}

fn pick_middle(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (w_pos) {
        if (ti == 0u && hi == 0u) { return 16u; } // IceSpikes
        if (ti == 0u && hi == 2u) { return 17u; } // SnowyTaiga
        if (ti == 1u && hi == 0u) { return 51u; } // DappledForest (26.3+)
        if (ti == 1u && hi == 4u) { return 23u; } // OldGrowthPineTaiga
        if (ti == 2u && hi == 0u) { return 30u; } // SunflowerPlains
        if (ti == 2u && hi == 3u) { return 36u; } // OldGrowthBirchForest
        if (ti == 3u && hi == 2u) { return 29u; } // Plains
        if (ti == 3u && hi == 3u) { return 48u; } // SparseJungle
        if (ti == 3u && hi == 4u) { return 49u; } // BambooJungle
    }
    switch ti {
        case 0u: {
            if (hi <= 2u) { return 15u; } // SnowyPlains
            if (hi == 3u) { return 17u; } // SnowyTaiga
            return 22u;                   // Taiga
        }
        case 1u: {
            if (hi <= 1u) { return 29u; } // Plains
            if (hi == 2u) { return 33u; } // Forest
            if (hi == 3u) { return 22u; } // Taiga
            return 24u;                   // OldGrowthSpruceTaiga
        }
        case 2u: {
            if (hi == 0u) { return 34u; } // FlowerForest
            if (hi == 1u) { return 29u; } // Plains
            if (hi == 2u) { return 33u; } // Forest
            if (hi == 3u) { return 35u; } // BirchForest
            return 37u;                   // DarkForest
        }
        case 3u: {
            if (hi <= 1u) { return 40u; } // Savanna
            if (hi == 2u) { return 33u; } // Forest
            return 47u;                   // Jungle
        }
        default: { return 43u; }          // Desert
    }
}

fn pick_badlands(hi: u32, w_pos: bool) -> u32 {
    if (hi < 2u) {
        return select(44u, 46u, w_pos); // Badlands / ErodedBadlands
    }
    if (hi == 2u) { return 44u; }       // Badlands
    return 45u;                         // WoodedBadlands
}

fn pick_plateau(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (w_pos) {
        if (ti == 0u && hi == 0u) { return 16u; } // IceSpikes
        if (ti == 1u && hi == 0u) { return 32u; } // CherryGrove
        if (ti == 1u && (hi == 2u || hi == 3u)) { return 31u; } // Meadow
        if (ti == 1u && hi == 4u) { return 23u; } // OldGrowthPineTaiga
        if (ti == 2u && hi <= 1u) { return 32u; } // CherryGrove
        if (ti == 2u && hi == 2u) { return 33u; } // Forest
        if (ti == 2u && hi == 3u) { return 35u; } // BirchForest
        if (ti == 4u && hi <= 1u) { return 46u; } // ErodedBadlands
    }
    switch ti {
        case 0u: {
            if (hi <= 2u) { return 15u; } // SnowyPlains
            return 17u;                   // SnowyTaiga
        }
        case 1u: {
            if (hi <= 1u) { return 31u; } // Meadow
            if (hi == 2u) { return 33u; } // Forest
            if (hi == 3u) { return 22u; } // Taiga
            return 24u;                   // OldGrowthSpruceTaiga
        }
        case 2u: {
            if (hi <= 3u) { return 31u; } // Meadow
            return 38u;                   // PaleGarden
        }
        case 3u: {
            if (hi <= 1u) { return 41u; } // SavannaPlateau
            if (hi <= 3u) { return 33u; } // Forest
            return 47u;                   // Jungle
        }
        default: {
            if (hi <= 2u) { return 44u; } // Badlands
            return 45u;                   // WoodedBadlands
        }
    }
}

fn pick_middle_or_badlands(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (ti == 4u) { return pick_badlands(hi, w_pos); }
    return pick_middle(ti, hi, w_pos);
}

fn pick_slope(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (ti >= 3u) { return pick_plateau(ti, hi, w_pos); }
    if (hi <= 1u) { return 19u; } // SnowySlopes
    return 18u;                   // Grove
}

fn pick_middle_or_badlands_or_slope(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (ti == 0u) { return pick_slope(ti, hi, w_pos); }
    return pick_middle_or_badlands(ti, hi, w_pos);
}

fn pick_beach(ti: u32) -> u32 {
    if (ti == 0u) { return 10u; } // SnowyBeach
    if (ti == 4u) { return 43u; } // Desert
    return 9u;                    // Beach
}

fn pick_peak(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (ti <= 2u) { return select(21u, 20u, w_pos); } // JaggedPeaks / FrozenPeaks
    if (ti == 3u) { return 28u; }                     // StonyPeaks
    return pick_badlands(hi, w_pos);
}

fn pick_shattered(ti: u32, hi: u32, w_pos: bool) -> u32 {
    if (ti <= 1u) {
        if (hi <= 1u) { return 26u; } // WindsweptGravellyHills
        if (hi == 2u) { return 25u; } // WindsweptHills
        return 27u;                   // WindsweptForest
    }
    if (ti == 2u) {
        if (hi <= 2u) { return 25u; } // WindsweptHills
        return 27u;                   // WindsweptForest
    }
    return pick_middle(ti, hi, w_pos);
}

fn maybe_windswept_savanna(ti: u32, hi: u32, w_pos: bool, under: u32) -> u32 {
    if (ti > 1u && hi < 4u && w_pos) { return 42u; } // WindsweptSavanna
    return under;
}

fn classify_surface_biome(t: f32, h: f32, c: f32, e: f32, w: f32) -> u32 {
    // Match `Climate::quantize_coord(v) = (v * 10000.0) as i64` truncation semantics.
    let qt = i32(t * 10000.0);
    let qh = i32(h * 10000.0);
    let qc = i32(c * 10000.0);
    let qe = i32(e * 10000.0);
    let qw = i32(w * 10000.0);

    let ti = select(select(select(select(4u, 3u, qt < 5500), 2u, qt < 2000), 1u, qt < -1500), 0u, qt < -4500);
    let hi = select(select(select(select(4u, 3u, qh < 3000), 2u, qh < 1000), 1u, qh < -1000), 0u, qh < -3500);

    if (qc < -10500) { return 12u; } // MushroomFields
    if (qc < -4550) {
        // Deep oceans
        switch ti {
            case 0u: { return 0u; } // DeepFrozenOcean
            case 1u: { return 2u; } // DeepColdOcean
            case 2u: { return 4u; } // DeepOcean
            case 3u: { return 6u; } // DeepLukewarmOcean
            default: { return 8u; } // WarmOcean
        }
    }
    if (qc < -1900) {
        // Shallow oceans
        switch ti {
            case 0u: { return 1u; } // FrozenOcean
            case 1u: { return 3u; } // ColdOcean
            case 2u: { return 5u; } // Ocean
            case 3u: { return 7u; } // LukewarmOcean
            default: { return 8u; } // WarmOcean
        }
    }

    let ci = select(select(select(3u, 2u, qc < 3000), 1u, qc < 300), 0u, qc < -1100);
    let ei = select(select(select(select(select(select(6u, 5u, qe < 5500), 4u, qe < 4500), 3u, qe < 500), 2u, qe < -2225), 1u, qe < -3750), 0u, qe < -7800);

    let aw = abs(qw);
    var slice = 4u;
    if (aw <= 500) { slice = 0u; }
    else if (aw < 2666) { slice = 1u; }
    else if (aw < 4000 || aw >= 9333) { slice = 2u; }
    else if (aw < 5666 || aw >= 7666) { slice = 3u; }

    let w_pos = select(qw >= 0, true, slice == 0u);

    switch slice {
        case 0u: {
            if (ci >= 2u && ei <= 1u) { return pick_middle_or_badlands(ti, hi, w_pos); }
            if (ei <= 5u || ci == 0u || ti == 0u) { return select(13u, 14u, ti == 0u); } // River / FrozenRiver
            if (ti <= 2u) { return 39u; } // Swamp
            return 50u;                   // MangroveSwamp
        }
        case 1u: {
            if (ci == 0u && ei <= 2u) { return 11u; } // StonyShore
            if (ci >= 1u && ei == 6u) {
                if (ti == 0u) { return pick_middle(ti, hi, w_pos); }
                if (ti <= 2u) { return 39u; } // Swamp
                return 50u;                   // MangroveSwamp
            }
            if (ei <= 1u) {
                if (ci == 1u) { return pick_middle_or_badlands(ti, hi, w_pos); }
                return pick_middle_or_badlands_or_slope(ti, hi, w_pos);
            }
            if (ei <= 3u) {
                if (ci == 0u) { return pick_beach(ti); }
                if (ci == 1u) { return pick_middle(ti, hi, w_pos); }
                return pick_middle_or_badlands(ti, hi, w_pos);
            }
            if (ei == 4u) {
                if (ci == 0u) { return pick_beach(ti); }
                return pick_middle(ti, hi, w_pos);
            }
            if (ei == 5u) {
                if (ci == 0u) {
                    let bm = select(pick_beach(ti), pick_middle(ti, hi, w_pos), w_pos);
                    return maybe_windswept_savanna(ti, hi, w_pos, bm);
                }
                if (ci == 1u) { return maybe_windswept_savanna(ti, hi, w_pos, pick_middle(ti, hi, w_pos)); }
                return pick_middle(ti, hi, w_pos);
            }
            return pick_beach(ti);
        }
        case 2u: {
            if (ci == 0u && ei <= 2u) { return 11u; } // StonyShore
            if (ci >= 1u && ei == 6u) {
                if (ti == 0u) { return pick_middle(ti, hi, w_pos); }
                if (ti <= 2u) { return 39u; }
                return 50u;
            }
            if (ei == 0u) { return pick_slope(ti, hi, w_pos); }
            if (ei == 1u) {
                if (ci <= 2u) { return pick_middle_or_badlands_or_slope(ti, hi, w_pos); }
                if (ti == 0u) { return pick_slope(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 2u) {
                if (ci == 1u) { return pick_middle(ti, hi, w_pos); }
                if (ci == 2u) { return pick_middle_or_badlands(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 3u) {
                if (ci <= 1u) { return pick_middle(ti, hi, w_pos); }
                return pick_middle_or_badlands(ti, hi, w_pos);
            }
            if (ei == 4u) {
                if (ci == 0u && !w_pos) { return pick_beach(ti); }
                return pick_middle(ti, hi, w_pos);
            }
            if (ei == 5u) {
                if (ci == 0u) {
                    let bm = select(pick_beach(ti), pick_middle(ti, hi, w_pos), w_pos);
                    return maybe_windswept_savanna(ti, hi, w_pos, bm);
                }
                if (ci == 1u) { return maybe_windswept_savanna(ti, hi, w_pos, pick_middle(ti, hi, w_pos)); }
                return pick_shattered(ti, hi, w_pos);
            }
            if (!w_pos) { return pick_beach(ti); }
            return pick_middle(ti, hi, w_pos);
        }
        case 3u: {
            if (ci == 0u && ei <= 1u) { return pick_middle(ti, hi, w_pos); }
            if (ei == 0u) {
                if (ci == 1u) { return pick_slope(ti, hi, w_pos); }
                return pick_peak(ti, hi, w_pos);
            }
            if (ei == 1u) {
                if (ci == 1u) { return pick_middle_or_badlands_or_slope(ti, hi, w_pos); }
                return pick_slope(ti, hi, w_pos);
            }
            if (ei == 2u) {
                if (ci <= 1u) { return pick_middle(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 3u) {
                if (ci <= 1u) { return pick_middle(ti, hi, w_pos); }
                if (ci == 2u) { return pick_middle_or_badlands(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 4u || ei == 6u) { return pick_middle(ti, hi, w_pos); }
            if (ci <= 1u) { return maybe_windswept_savanna(ti, hi, w_pos, pick_middle(ti, hi, w_pos)); }
            return pick_shattered(ti, hi, w_pos);
        }
        default: {
            if (ei == 0u) { return pick_peak(ti, hi, w_pos); }
            if (ei == 1u) {
                if (ci <= 1u) { return pick_middle_or_badlands_or_slope(ti, hi, w_pos); }
                return pick_peak(ti, hi, w_pos);
            }
            if (ei == 2u) {
                if (ci <= 1u) { return pick_middle(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 3u) {
                if (ci <= 1u) { return pick_middle(ti, hi, w_pos); }
                if (ci == 2u) { return pick_middle_or_badlands(ti, hi, w_pos); }
                return pick_plateau(ti, hi, w_pos);
            }
            if (ei == 4u || ei == 6u) { return pick_middle(ti, hi, w_pos); }
            let sh = pick_shattered(ti, hi, w_pos);
            if (ci <= 1u) { return maybe_windswept_savanna(ti, hi, w_pos, sh); }
            return sh;
        }
    }
}

struct ClimateRes {
    t: f32, h: f32, c: f32, e: f32, w: f32, biome: u32,
}

fn sample_surface_quart(qx_i: i32, qz_i: i32) -> ClimateRes {
    let qx = f32(qx_i);
    let qz = f32(qz_i);
    var sx = 0.0;
    var sz = 0.0;
    for (var o = 0u; o < 6u; o++) {
        sx += sample_oct_y0(o, qx, qz);
        sz += sample_oct_z0(o, qz, qx);
    }
    let px = qx + sx * 4.0;
    let pz = qz + sz * 4.0;

    var c = 0.0;
    for (var o = 6u; o < 24u; o++) { c += sample_oct_y0(o, px, pz); }
    var e = 0.0;
    for (var o = 24u; o < 32u; o++) { e += sample_oct_y0(o, px, pz); }
    var w = 0.0;
    for (var o = 32u; o < 38u; o++) { w += sample_oct_y0(o, px, pz); }
    var t = 0.0;
    for (var o = 38u; o < 42u; o++) { t += sample_oct_y0(o, px, pz); }
    var h = 0.0;
    for (var o = 42u; o < 46u; o++) { h += sample_oct_y0(o, px, pz); }

    let b = classify_surface_biome(t, h, c, e, w);
    return ClimateRes(t, h, c, e, w, b);
}

// Fast surface sample that skips erosion/ridge/vegetation when c < -0.19 (ocean/mushroom)
fn sample_surface_fast_q(qx_i: i32, qz_i: i32) -> u32 {
    let qx = f32(qx_i);
    let qz = f32(qz_i);
    var sx = 0.0;
    var sz = 0.0;
    for (var o = 0u; o < 6u; o++) {
        sx += sample_oct_y0(o, qx, qz);
        sz += sample_oct_z0(o, qz, qx);
    }
    let px = qx + sx * 4.0;
    let pz = qz + sz * 4.0;

    var c = 0.0;
    for (var o = 6u; o < 24u; o++) { c += sample_oct_y0(o, px, pz); }
    if (c < -1.05) { return 12u; } // MushroomFields
    if (c < -0.19) {
        var t = 0.0;
        for (var o = 38u; o < 42u; o++) { t += sample_oct_y0(o, px, pz); }
        let ti = select(select(select(select(4u, 3u, t < 0.55), 2u, t < 0.2), 1u, t < -0.15), 0u, t < -0.45);
        if (c < -0.455) {
            switch ti {
                case 0u: { return 0u; }
                case 1u: { return 2u; }
                case 2u: { return 4u; }
                case 3u: { return 6u; }
                default: { return 8u; }
            }
        }
        switch ti {
            case 0u: { return 1u; }
            case 1u: { return 3u; }
            case 2u: { return 5u; }
            case 3u: { return 7u; }
            default: { return 8u; }
        }
    }

    var e = 0.0;
    for (var o = 24u; o < 32u; o++) { e += sample_oct_y0(o, px, pz); }
    var w = 0.0;
    for (var o = 32u; o < 38u; o++) { w += sample_oct_y0(o, px, pz); }
    var t = 0.0;
    for (var o = 38u; o < 42u; o++) { t += sample_oct_y0(o, px, pz); }
    var h = 0.0;
    for (var o = 42u; o < 46u; o++) { h += sample_oct_y0(o, px, pz); }

    return classify_surface_biome(t, h, c, e, w);
}

fn sample_erosion_and_cont_q(qx_i: i32, qz_i: i32) -> vec2<f32> {
    let qx = f32(qx_i);
    let qz = f32(qz_i);
    var sx = 0.0;
    var sz = 0.0;
    for (var o = 0u; o < 6u; o++) {
        sx += sample_oct_y0(o, qx, qz);
        sz += sample_oct_z0(o, qz, qx);
    }
    let px = qx + sx * 4.0;
    let pz = qz + sz * 4.0;
    var e = 0.0;
    for (var o = 24u; o < 32u; o++) { e += sample_oct_y0(o, px, pz); }
    var c = 0.0;
    for (var o = 6u; o < 24u; o++) { c += sample_oct_y0(o, px, pz); }
    return vec2<f32>(e, c);
}

fn sample_erosion_q(qx_i: i32, qz_i: i32) -> f32 {
    let qx = f32(qx_i);
    let qz = f32(qz_i);
    var sx = 0.0;
    var sz = 0.0;
    for (var o = 0u; o < 6u; o++) {
        sx += sample_oct_y0(o, qx, qz);
        sz += sample_oct_z0(o, qz, qx);
    }
    let px = qx + sx * 4.0;
    let pz = qz + sz * 4.0;
    var e = 0.0;
    for (var o = 24u; o < 32u; o++) { e += sample_oct_y0(o, px, pz); }
    return e;
}

// ---------------------------------------------------------------------------
// Main Compute Entry Point: 1 Workgroup (64 threads) = 1 Candidate Seed
// ---------------------------------------------------------------------------

@compute @workgroup_size(64, 1, 1)
fn main(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let tid = lid.x;
    let seed_idx = wg_id.y * params.grid_x + wg_id.x;
    if (seed_idx >= params.num_seeds) {
        return;
    }

    let raw_seed = u64_add(vec2<u32>(params.start_seed_lo, params.start_seed_hi), vec2<u32>(seed_idx, 0u));
    let eff_seed = u64_xor(raw_seed, vec2<u32>(params.salt_xor_lo, params.salt_xor_hi));

    // Step 0: Root positional seed
    if (tid == 0u) {
        var root = xoro_from_seed(eff_seed);
        let xlo = xoro_next_long(&root);
        let xhi = xoro_next_long(&root);
        wg_root = vec4<u32>(xlo.x, xlo.y, xhi.x, xhi.y);
        wg_alive = 1u;
    }
    workgroupBarrier();

    // Derive all 6 climate channels' first & second halves in parallel
    if (tid < 6u) {
        let xlo = vec2<u32>(wg_root.x, wg_root.y);
        let xhi = vec2<u32>(wg_root.z, wg_root.w);
        let cd = spec.channels[tid];
        var cr = xoro_from_lo_hi(u64_xor(xlo, cd.md5_lo), u64_xor(xhi, cd.md5_hi));
        let f_lo = xoro_next_long(&cr);
        let f_hi = xoro_next_long(&cr);
        let s_lo = xoro_next_long(&cr);
        let s_hi = xoro_next_long(&cr);
        wg_chan[tid * 2u] = vec4<u32>(f_lo.x, f_lo.y, f_hi.x, f_hi.y);
        wg_chan[tid * 2u + 1u] = vec4<u32>(s_lo.x, s_lo.y, s_hi.x, s_hi.y);
    }
    workgroupBarrier();

    // Step 1: Parallel 46-octave Perlin SLM init (threads 0..45)
    if (tid < 46u) {
        let od = spec.octaves[tid];
        let ch = wg_chan[od.channel_half];
        var rng = xoro_from_lo_hi(
            u64_xor(vec2<u32>(ch.x, ch.y), od.oct_md5_lo),
            u64_xor(vec2<u32>(ch.z, ch.w), od.oct_md5_hi),
        );
        let rx_raw = xoro_next_long(&rng);
        let ry_raw = xoro_next_long(&rng);
        let rz_raw = xoro_next_long(&rng);
        let scale24 = 1.0 / 16777216.0;
        let ox_i = i32(rx_raw.y >> 24u);
        let oy_i = i32(ry_raw.y >> 24u);
        let oz_i = i32(rz_raw.y >> 24u);
        let ox_f = f32(rx_raw.y & 0x00FFFFFFu) * scale24;
        let oy_f = f32(ry_raw.y & 0x00FFFFFFu) * scale24;
        let oz_f = f32(rz_raw.y & 0x00FFFFFFu) * scale24;
        wg_off_i[tid] = vec3<i32>(ox_i, oy_i, oz_i);
        wg_off_f[tid] = vec3<f32>(ox_f, oy_f, oz_f);
        wg_ay0[tid] = smoothstep_mc(oy_f);

        let base = tid * PERM_STRIDE;
        for (var w = 0u; w < 64u; w++) {
            let b0 = w * 4u;
            wg_perm[base + w] = b0 | ((b0 + 1u) << 8u) | ((b0 + 2u) << 16u) | ((b0 + 3u) << 24u);
        }
        for (var i = 0u; i < 256u; i++) {
            let off = xoro_next_int_bound_256(&rng, 256u - i);
            let j = i + off;
            let vi = perm_get(base, i);
            let vj = perm_get(base, j);
            perm_set(base, i, vj);
            perm_set(base, j, vi);
        }
    }
    workgroupBarrier();

    // Mode 0: Parity verification dump (25 points @ ±64 step 32)
    if (params.mode == 0u) {
        if (tid < 25u) {
            let ix = i32(tid % 5u) - 2;
            let iz = i32(tid / 5u) - 2;
            let res = sample_surface_quart((ix * 32) >> 2, (iz * 32) >> 2);
            parity_out[seed_idx * 25u + tid] = ParitySample(
                res.t, res.h, res.c, res.e, res.w, res.biome, 0u, 0u
            );
        }
        return;
    }

    // Step 2a: Optional 0,0 Meetup Arena 7x7 Grid (49 points in ONE parallel shot!)
    if (spec.has_arena_00 != 0u) {
        var flags = 0u;
        if (tid < 49u) {
            let ix = i32(tid % 7u) - 3;
            let iz = i32(tid / 7u) - 3;
            let bx = (ix * spec.arena_radius) / 3;
            let bz = (iz * spec.arena_radius) / 3;
            let b = sample_surface_fast_q(bx >> 2, bz >> 2);
            if (bit_in_mask(spec.arena_ban_mask, b)) { flags |= 1u; }
            if (bit_in_mask(spec.arena_water_mask, b)) { flags |= 2u; }
            if (bit_in_mask(spec.arena_mountain_mask, b)) { flags |= 4u; }
        }
        wg_scratch[tid] = flags;
        workgroupBarrier();
        if (tid == 0u) {
            var banned = 0u;
            var water = 0u;
            var mtn = 0u;
            for (var k = 0u; k < 49u; k++) {
                let f = wg_scratch[k];
                if ((f & 1u) != 0u) { banned += 1u; }
                if ((f & 2u) != 0u) { water += 1u; }
                if ((f & 4u) != 0u) { mtn += 1u; }
            }
            if (banned > 0u || water > spec.arena_max_water || mtn < spec.arena_min_mountain) {
                wg_alive = 0u;
            }
        }
        if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
    }

    // Step 2b: Center Allow / Deny Rules (up to 4 rules, parallel across 5 probe points per rule)
    let n_cr = spec.num_center_rules;
    if (n_cr > 0u) {
        var fail = 0u;
        let r_idx = tid / 5u;
        let p_idx = tid % 5u;
        if (r_idx < n_cr) {
            let cr = spec.center_rules[r_idx];
            let n_pts = select(5u, 1u, cr.radius <= 16);
            if (p_idx < n_pts) {
                let q = cr.radius >> 2;
                var qx = 0;
                var qz = 0;
                if (p_idx == 1u) { qx = q; }
                else if (p_idx == 2u) { qx = -q; }
                else if (p_idx == 3u) { qz = q; }
                else if (p_idx == 4u) { qz = -q; }
                let b = sample_surface_fast_q(qx, qz);
                if (cr.has_allow != 0u && !bit_in_mask(cr.allow_mask, b)) {
                    fail = 1u;
                }
                if (cr.has_deny != 0u && bit_in_mask(cr.deny_mask, b)) {
                    fail = 1u;
                }
            }
        }
        wg_scratch[tid] = fail;
        workgroupBarrier();
        if (tid == 0u) {
            var any_fail = 0u;
            let lim = n_cr * 5u;
            for (var k = 0u; k < lim; k++) { any_fail |= wg_scratch[k]; }
            if (any_fail != 0u) { wg_alive = 0u; }
            wg_run_state = vec4<u32>(0u, 0u, 0u, 0u);
        }
        if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
    } else {
        if (tid == 0u) { wg_run_state = vec4<u32>(0u, 0u, 0u, 0u); }
        workgroupBarrier();
    }

    // Step 3: Optional Dense Scatter Perimeter OR Dual-Ring Inner Border Band (64-pt parallel batches)
    if (spec.has_scatter != 0u) {
        let rings = select(1u, 2u, spec.scatter_inner_radius > 0);
        let pts_per_edge = spec.scatter_steps;
        let total_pts = pts_per_edge * 4u * rings;
        let n_batches = (total_pts + 63u) >> 6u;
        let outer_edge = select(spec.scatter_radius - 2, spec.scatter_radius, spec.scatter_edge_continuous != 0u);
        let inner_edge = spec.scatter_inner_radius;
        let step = spec.scatter_step;
        let max_run = spec.scatter_max_run;
        let max_bad = spec.scatter_max_bad;
        let min_lush = spec.scatter_min_lush;
        let bad_mask = spec.scatter_bad_mask;
        let lush_mask = spec.scatter_lush_mask;
        let continuous = spec.scatter_edge_continuous != 0u;

        for (var batch = 0u; batch < n_batches; batch++) {
            let idx = batch * 64u + tid;
            var code = 0u; // bit 0: bad, bit 1: lush, bit 2: edge_reset
            if (idx < total_pts) {
                var bx = 0;
                var bz = 0;
                if (continuous) {
                    let ring_pts = pts_per_edge * 4u;
                    let ring_i = idx / ring_pts;
                    let rem_ring = idx % ring_pts;
                    let edge_i = rem_ring / pts_per_edge;
                    let t_step = i32(rem_ring % pts_per_edge);
                    let edge = select(outer_edge, inner_edge, ring_i == 1u);
                    // Scale t evenly across [-edge .. +edge] so both rings cover the full side
                    let denom = max(1, i32(pts_per_edge) - 1);
                    let t = -edge + (t_step * (2 * edge)) / denom;
                    if (edge_i == 0u) { bx = t; bz = -edge; }
                    else if (edge_i == 1u) { bx = t; bz = edge; }
                    else if (edge_i == 2u) { bx = -edge; bz = t; }
                    else { bx = edge; bz = t; }
                    if (t_step == 0) { code |= 4u; }
                } else {
                    let t_step = i32(idx >> 2u);
                    let edge_i = idx & 3u;
                    let t = -outer_edge + t_step * step;
                    bx = t;
                    bz = -outer_edge;
                    if (edge_i == 1u) { bx = t; bz = outer_edge; }
                    else if (edge_i == 2u) { bx = -outer_edge; bz = t; }
                    else if (edge_i == 3u) { bx = outer_edge; bz = t; }
                }
                let b = sample_surface_fast_q(bx >> 2, bz >> 2);
                if (bit_in_mask(bad_mask, b)) { code |= 1u; }
                if (min_lush > 0u && bit_in_mask(lush_mask, b)) { code |= 2u; }
            }
            wg_scratch[tid] = code;
            workgroupBarrier();
            if (tid == 0u) {
                let lim = min(64u, total_pts - batch * 64u);
                var bad = wg_run_state.x;
                var cur = wg_run_state.y;
                var worst = wg_run_state.z;
                var lush = wg_run_state.w;
                for (var k = 0u; k < lim; k++) {
                    let c = wg_scratch[k];
                    if ((c & 4u) != 0u) { cur = 0u; }
                    if ((c & 1u) != 0u) {
                        bad += 1u;
                        cur += 1u;
                        worst = max(worst, cur);
                    } else {
                        cur = 0u;
                    }
                    if ((c & 2u) != 0u) {
                        lush += 1u;
                    }
                }
                wg_run_state = vec4<u32>(bad, cur, worst, lush);
                let done_pts = min(total_pts, (batch + 1u) * 64u);
                let rem_pts = total_pts - done_pts;
                if (worst > max_run || bad > max_bad || (min_lush > 0u && lush + rem_pts < min_lush)) {
                    wg_alive = 0u;
                }
            }
            if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
        }
    }

    // Step 4: Optional Required / Quadrant-Balanced / Upper-Bounded Structure Rules (up to 6 rules)
    let n_sr = spec.num_struct_rules;
    for (var si = 0u; si < n_sr; si++) {
        let sr = spec.struct_rules[si];
        let total_cells = sr.gx_count * sr.gz_count;
        let n_batches = (total_cells + 63u) >> 6u;
        if (tid < 5u) { wg_quad_counts[tid] = 0u; }
        workgroupBarrier();

        for (var batch = 0u; batch < n_batches; batch++) {
            let idx = batch * 64u + tid;
            var hit_code = 0u; // 0 = miss, 1 = NW, 2 = NE, 3 = SW, 4 = SE
            if (idx < total_cells) {
                let gx = sr.gx_min + i32(idx % sr.gx_count);
                let gz = sr.gz_min + i32(idx / sr.gx_count);
                let cpos = struct_potential_chunk(eff_seed, gx, gz, sr.spacing, sr.separation, sr.salt, sr.spread_type);
                if (cpos.x >= sr.min_cx && cpos.x <= sr.max_cx && cpos.y >= sr.min_cx && cpos.y <= sr.max_cx) {
                    let qx = cpos.x * 4 + 2;
                    let qz = cpos.y * 4 + 2;
                    var ok = false;
                    if ((sr.flags & 1u) != 0u) {
                        // Ancient City: Deep Dark (erosion < -0.375; require non-deep-ocean when upper-bounded)
                        if (sr.max_count < 0xFFFFFFFFu) {
                            let ec = sample_erosion_and_cont_q(qx, qz);
                            ok = (ec.x < -0.375) && (ec.y >= -0.35);
                        } else {
                            ok = sample_erosion_q(qx, qz) < -0.375;
                        }
                    } else if ((sr.flags & 2u) != 0u) {
                        // Trial Chambers: anywhere except Deep Dark
                        ok = sample_erosion_q(qx, qz) >= -0.375;
                    } else {
                        let b = sample_surface_fast_q(qx, qz);
                        ok = bit_in_mask(sr.valid_mask, b);
                    }
                    if (ok) {
                        // 1 = NW (x<0,z<0), 2 = NE (x>=0,z<0), 3 = SW (x<0,z>=0), 4 = SE (x>=0,z>=0)
                        let qx_pos = select(0u, 1u, cpos.x >= 0);
                        let qz_pos = select(0u, 2u, cpos.y >= 0);
                        hit_code = 1u + qx_pos + qz_pos;
                    }
                }
            }
            wg_scratch[tid] = hit_code;
            workgroupBarrier();
            if (tid == 0u) {
                var tot = wg_quad_counts[0u];
                var q1 = wg_quad_counts[1u];
                var q2 = wg_quad_counts[2u];
                var q3 = wg_quad_counts[3u];
                var q4 = wg_quad_counts[4u];
                for (var k = 0u; k < 64u; k++) {
                    let hc = wg_scratch[k];
                    if (hc != 0u) {
                        tot += 1u;
                        if (hc == 1u) { q1 += 1u; }
                        else if (hc == 2u) { q2 += 1u; }
                        else if (hc == 3u) { q3 += 1u; }
                        else { q4 += 1u; }
                    }
                }
                wg_quad_counts[0u] = tot;
                wg_quad_counts[1u] = q1;
                wg_quad_counts[2u] = q2;
                wg_quad_counts[3u] = q3;
                wg_quad_counts[4u] = q4;
                // Immediate early-exit if upper cap exceeded (e.g. strict no_ancients max_count == 0!)
                if (tot > sr.max_count) {
                    wg_alive = 0u;
                }
            }
            if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
        }
        if (tid == 0u) {
            let tot = wg_quad_counts[0u];
            if (tot < sr.min_count || tot > sr.max_count) {
                wg_alive = 0u;
            } else if (sr.min_per_quad > 0u) {
                if (wg_quad_counts[1u] < sr.min_per_quad
                    || wg_quad_counts[2u] < sr.min_per_quad
                    || wg_quad_counts[3u] < sr.min_per_quad
                    || wg_quad_counts[4u] < sr.min_per_quad) {
                    wg_alive = 0u;
                }
            }
        }
        if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
    }

    // Step 5: Optional Biome Coverage % & Land Diversity Grid Gate (parallel 64-pt batches)
    if (spec.has_grid != 0u) {
        if (tid < 8u) { wg_cov_counts[tid] = 0u; }
        if (tid == 0u) { wg_seen_land = vec2<u32>(0u, 0u); }
        workgroupBarrier();

        let side = spec.grid_side;
        let total = side * side;
        let n_batches = (total + 63u) >> 6u;
        let n_cov = spec.num_cov_rules;
        let g_rad = spec.grid_radius;
        let g_step = spec.grid_step;
        let w_mask = spec.water_mask;

        for (var batch = 0u; batch < n_batches; batch++) {
            let idx = batch * 64u + tid;
            var cov_bits = 0u;
            var biome_out = 255u;
            if (idx < total) {
                let ix = i32(idx % side);
                let iz = i32(idx / side);
                let bx = -g_rad + ix * g_step;
                let bz = -g_rad + iz * g_step;
                let b = sample_surface_fast_q(bx >> 2, bz >> 2);
                biome_out = b;
                for (var r = 0u; r < n_cov; r++) {
                    if (bit_in_mask(spec.cov_rules[r].mask, b)) {
                        cov_bits |= (1u << r);
                    }
                }
            }
            wg_scratch[tid] = cov_bits;
            wg_scratch2[tid] = biome_out;
            workgroupBarrier();
            if (tid == 0u) {
                let lim = min(64u, total - batch * 64u);
                var seen = wg_seen_land;
                for (var k = 0u; k < lim; k++) {
                    let cb = wg_scratch[k];
                    for (var r = 0u; r < n_cov; r++) {
                        if ((cb & (1u << r)) != 0u) {
                            wg_cov_counts[r] += 1u;
                        }
                    }
                    let b = wg_scratch2[k];
                    if (b < 52u && !bit_in_mask(w_mask, b)) {
                        if (b < 32u) { seen.x |= (1u << b); }
                        else { seen.y |= (1u << (b - 32u)); }
                    }
                }
                wg_seen_land = seen;
                // Early exit as soon as any max_count cap is exceeded OR any min_count is unreachable!
                let done_pts = min(total, (batch + 1u) * 64u);
                let rem_pts = total - done_pts;
                for (var r = 0u; r < n_cov; r++) {
                    let c = wg_cov_counts[r];
                    if (c > spec.cov_rules[r].max_count || c + rem_pts < spec.cov_rules[r].min_count) {
                        wg_alive = 0u;
                    }
                }
            }
            if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
        }

        if (tid == 0u) {
            for (var r = 0u; r < n_cov; r++) {
                let c = wg_cov_counts[r];
                if (c < spec.cov_rules[r].min_count || c > spec.cov_rules[r].max_count) {
                    wg_alive = 0u;
                }
            }
            if (spec.min_distinct_land > 0u) {
                let distinct = countOneBits(wg_seen_land.x) + countOneBits(wg_seen_land.y);
                if (distinct < spec.min_distinct_land) {
                    wg_alive = 0u;
                }
            }
        }
        if (workgroupUniformLoad(&wg_alive) == 0u) { return; }
    }

    // Candidate survived Stage-1 GPU screening — emit for exact mc-worldgen CPU Stage-2 verification!
    if (tid == 0u) {
        let slot = atomicAdd(&out_hdr.out_count, 1u);
        if (slot < params.max_out) {
            out_seeds[slot] = seed_idx;
        }
    }
}
