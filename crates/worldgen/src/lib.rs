//! `mc-worldgen` — vanilla 26.1.2 worldgen core (W1 RNG/noise, W2 density, W3 NoiseChunk, W4 biomes, W5 surface).
//!
//! Ports:
//! - `synth*`
//! - `DensityFunctions`
//! - `RandomState`
//! - `NoiseChunk`
//! - `Aquifer`
//! - `NoiseBasedChunkGenerator`
//!   (`doCreateBiomes`, `doFill`, `buildSurface`)
//! - `Mth` (the worldgen subset)
//! - `CubicSpline`
//! - `Climate`
//! - `MultiNoiseBiomeSource`
//! - `OverworldBiomeBuilder`
//! - `TheEndBiomeSource`
//! - `BiomeManager`
//! - `Biome` (climate: `coldEnoughToSnow`,
//!   `shouldMeltFrozenOceanIcebergSlightly`)
//! - `SurfaceSystem`
//! - `SurfaceRules`
//! - `{ChunkAccess,LevelChunkSection,ProtoChunk,Strategy}`
//!   (biome palettes and surface block/heightmap writes)

/// Returns `true` on x86_64 CPUs with non-throttling AVX-512 (Zen 4/5: Ryzen 7000/9000,
/// EPYC Genoa/Turin; Intel Ice Lake / Sapphire Rapids+). Requiring `avx512vnni` alongside
/// `avx512f/vl/bw/dq` automatically excludes older Intel Skylake-X/Cascade Lake chips that
/// downclock heavily on 512-bit execution, routing them to AVX2 instead.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_fast_avx512() -> bool {
    #[cfg(all(
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "avx512bw",
        target_feature = "avx512dq",
        target_feature = "avx512vnni",
        target_feature = "avx512vbmi2",
    ))]
    {
        true
    }
    #[cfg(not(all(
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "avx512bw",
        target_feature = "avx512dq",
        target_feature = "avx512vnni",
        target_feature = "avx512vbmi2",
    )))]
    {
        std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512vl")
            && std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512dq")
            && std::arch::is_x86_feature_detected!("avx512vnni")
            && std::arch::is_x86_feature_detected!("avx512vbmi2")
    }
}

/// World generation profile:
///
/// - [`WorldgenProfile::Vanilla`] (default, flagship): 100% bit-exact Minecraft 26.4
///   worldgen parity across noise, biomes, aquifers, surface rules, carvers, structures,
///   and 10-stage features.
/// - [`WorldgenProfile::Turbo`] (opt-in experimental): shares the exact same splines,
///   5D biome hypercube, aquifers, surface rules, Jigsaw structures, spatial indexes,
///   and canonical lighting/finalization, substituting branchless SIMD hash-gradient leaf
///   noise, ravines-only carvers (preserving 1.18+ noise caves), iron-only noodle veins,
///   and fast capsule rock-blob placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum WorldgenProfile {
    #[default]
    Vanilla,
    Turbo,
}

impl WorldgenProfile {
    #[inline(always)]
    pub const fn is_turbo(self) -> bool {
        matches!(self, Self::Turbo)
    }

    /// Canonical short name for CLI flags, manifests, and UI badges.
    #[inline(always)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Turbo => "turbo",
        }
    }

    /// Canonical generator identifier for manifests and logs.
    #[inline(always)]
    pub const fn generator_id(self) -> &'static str {
        match self {
            Self::Vanilla => "minecraft:normal",
            Self::Turbo => "beichen:turbo_experimental",
        }
    }

    /// Parse a user-facing profile string (`vanilla` / `turbo`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let lower = raw.trim().to_ascii_lowercase();
        let stripped = lower
            .strip_prefix("minecraft:")
            .or_else(|| lower.strip_prefix("beichen:"))
            .or_else(|| lower.strip_prefix("beichenmc:"))
            .unwrap_or(&lower);
        match stripped {
            "" | "vanilla" | "normal" | "default" | "exact" | "vanilla-26.4" => Ok(Self::Vanilla),
            "turbo" | "vanilla_turbo" | "vanilla-turbo" | "turbo_experimental" | "experimental" => {
                Ok(Self::Turbo)
            }
            other => Err(format!(
                "unknown worldgen profile '{other}' (expected 'vanilla' or 'turbo')"
            )),
        }
    }
}

/// Complete worldgen configuration pairing an explicit [`WorldgenProfile`] with an
/// orthogonal optional 64-bit private `seed_salt`.
///
/// Private seed isolation (`seed_salt != 0`) works identically with **both**
/// [`WorldgenProfile::Vanilla`] (exact Minecraft 26.4 terrain on an isolated derived seed)
/// and [`WorldgenProfile::Turbo`] (experimental profile).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct WorldgenConfig {
    pub profile: WorldgenProfile,
    /// Optional private 64-bit salt mixed with the public world seed (`0` = unsalted).
    pub seed_salt: u64,
}

/// Where a resolved private `seed_salt` came from (without exposing the secret value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SaltSource {
    /// Unsalted (`seed_salt == 0`).
    None,
    /// Loaded from `BEICHEN_WORLDGEN_SALT` environment variable.
    Env,
    /// Supplied explicitly via CLI (`--salt`) or caller/UI input.
    Explicit,
}

impl WorldgenConfig {
    pub const fn vanilla() -> Self {
        Self {
            profile: WorldgenProfile::Vanilla,
            seed_salt: 0,
        }
    }

    pub const fn new(profile: WorldgenProfile, seed_salt: u64) -> Self {
        Self { profile, seed_salt }
    }

    #[inline(always)]
    pub const fn is_turbo(self) -> bool {
        self.profile.is_turbo()
    }

    #[inline(always)]
    pub const fn is_salted(self) -> bool {
        self.seed_salt != 0
    }

    /// Derive the effective internal worldgen seed from the public `seed` and
    /// optional private `seed_salt`.
    ///
    /// When `seed_salt == 0`, returns `seed` unchanged (exact vanilla seed parity).
    /// When `seed_salt != 0`, mixes `seed` with `SplitMix64(seed_salt ^ domain)` so
    /// the generated world uses an isolated private seed independent of `profile`.
    #[inline(always)]
    pub const fn effective_seed(self, seed: i64) -> i64 {
        if self.seed_salt == 0 {
            return seed;
        }
        let mut z = self.seed_salt ^ 0x4243_5341_4c54_3236;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (seed as u64 ^ z) as i64
    }

    /// Parse a salt string into a 64-bit salt:
    /// - empty / `"0"` -> `0` (unsalted)
    /// - `"0x..."` / `"0X..."` -> hex `u64`
    /// - decimal `u64` -> parsed directly
    /// - arbitrary passphrase -> deterministic FNV-1a + SplitMix64 64-bit hash
    pub fn parse_salt(raw: &str) -> u64 {
        let s = raw.trim();
        if s.is_empty() || s == "0" {
            return 0;
        }
        if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            if let Ok(v) = u64::from_str_radix(hex, 16) {
                return v;
            }
        }
        if let Ok(v) = s.parse::<u64>() {
            return v;
        }
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^ (h >> 31)
    }

    /// Non-secret one-way cryptographic fingerprint of `seed_salt` (`"0"` when unsalted,
    /// otherwise 32 lowercase hex chars of SHA-256 with a domain separator).
    ///
    /// Safe to persist in world metadata (`beichen_worldgen.json`) to detect incompatible
    /// reopens without ever storing or leaking the raw salt secret.
    pub fn salt_fingerprint(self) -> String {
        if self.seed_salt == 0 {
            return "0".to_string();
        }
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"beichen:worldgen-salt-fingerprint:v1\0");
        h.update(self.seed_salt.to_le_bytes());
        let digest = h.finalize();
        let mut out = String::with_capacity(32);
        for b in &digest[..16] {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    /// Resolve a CLI/caller-supplied salt with standard precedence:
    /// explicit argument (including `--salt 0` to override an env salt) wins over
    /// `BEICHEN_WORLDGEN_SALT`; when omitted (`None`), falls back to `BEICHEN_WORLDGEN_SALT`.
    pub fn resolve_salt_with_source(explicit: Option<&str>) -> (u64, SaltSource) {
        if let Some(raw) = explicit {
            let parsed = Self::parse_salt(raw);
            return (
                parsed,
                if parsed == 0 { SaltSource::None } else { SaltSource::Explicit },
            );
        }
        if let Ok(env_val) = std::env::var("BEICHEN_WORLDGEN_SALT") {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                let parsed = Self::parse_salt(trimmed);
                return (
                    parsed,
                    if parsed == 0 { SaltSource::None } else { SaltSource::Env },
                );
            }
        }
        (0, SaltSource::None)
    }

    /// Convenience wrapper over [`Self::resolve_salt_with_source`] returning only the 64-bit salt.
    /// Explicit CLI arguments always override `BEICHEN_WORLDGEN_SALT`.
    pub fn resolve_salt(explicit: Option<&str>) -> u64 {
        Self::resolve_salt_with_source(explicit).0
    }

    /// Resolve server salt from environment + `server.properties`:
    /// `BEICHEN_WORLDGEN_SALT` overrides the config-file `worldgen-salt` property
    /// so container/panel deployments can inject private salts without editing files on disk.
    pub fn resolve_server_salt(prop_salt: Option<&str>) -> u64 {
        if let Ok(env_val) = std::env::var("BEICHEN_WORLDGEN_SALT") {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                return Self::parse_salt(trimmed);
            }
        }
        prop_salt.map(Self::parse_salt).unwrap_or(0)
    }
}

#[cfg(test)]
mod worldgen_config_tests {
    use super::*;

    #[test]
    fn explicit_salt_takes_precedence_over_env_and_fingerprint_is_one_way() {
        let s1 = WorldgenConfig::parse_salt("alpha-secret");
        let s2 = WorldgenConfig::parse_salt("beta-secret");
        assert_ne!(s1, 0);
        assert_ne!(s1, s2);
        // Explicit "--salt 0" clears to unsalted regardless of env.
        assert_eq!(WorldgenConfig::resolve_salt_with_source(Some("0")), (0, SaltSource::None));
        assert_eq!(
            WorldgenConfig::resolve_salt_with_source(Some("alpha-secret")),
            (s1, SaltSource::Explicit)
        );
        // Fingerprints: "0" when unsalted, 32-char hex when salted, never equals raw salt hex.
        assert_eq!(WorldgenConfig::vanilla().salt_fingerprint(), "0");
        let fp1 = WorldgenConfig::new(WorldgenProfile::Vanilla, s1).salt_fingerprint();
        let fp2 = WorldgenConfig::new(WorldgenProfile::Vanilla, s2).salt_fingerprint();
        assert_eq!(fp1.len(), 32);
        assert_ne!(fp1, fp2);
        assert_ne!(fp1, format!("{s1:016x}"));
    }
}

pub mod aquifer;
pub mod blender;
pub mod old_chunks;
pub mod blending;
pub mod long_object_map;
pub mod carver;
pub mod biome_manager;
pub mod biome_source;
pub mod chunk;
pub mod climate;
pub mod density;
mod density_sampler;
pub mod feature;
pub mod chunkgen;
pub mod mob_spawns;
pub mod mth;
pub mod noise_chunk;
pub mod overworld_biome_builder;
pub mod random_state;
pub mod structure;
pub mod surface_rules;
pub mod surface_system;
pub mod synth;
/// The 26.3 noise stack (`synth/*` at 26.3).
pub mod synth263;
pub mod vanilla_assets;
pub mod worldgen_data;

pub use biome_manager::{obfuscate_seed, BiomeManager};
pub use biome_source::{
    biome_carver_ids, biome_climates, biome_id_for, biome_ids, biome_name,
    configured_carver_json, BiomeClimate, BiomeSource, MultiNoiseBiomeSource,
    TheEndBiomeSource,
};
pub use chunk::{fill_from_noise, generate_to_carvers, generate_to_surface, ProtoChunkSections};
pub use climate::{
    Parameter, ParameterList, ParameterPoint, Sampler, TargetPoint, quantize_coord, unquantize_coord,
};
pub use density::{DensityFunction, FunctionContext};
pub use mob_spawns::{
    biome_mob_spawns, mob_spawns_for_biome, total_weight, weighted_random, MobCategory,
    MobSpawnCost, MobSpawnSettings, SpawnerData, MOB_CATEGORY_COUNT,
};
pub use random_state::{
    RandomState, ROUTER_FIELDS, noise_ids, noise_settings_ids, ore_vein_fields, sample_points,
};
pub use synth::{
    BlendedNoise, ImprovedNoise, NormalNoise, NoiseParameters, PerlinNoise, PerlinSimplexNoise,
    SimplexNoise,
};
pub use vanilla_assets::{init, init_from_dir, is_initialized};
pub use worldgen_data::{WorldgenData, embedded_layer};
