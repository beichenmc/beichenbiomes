//! Per-column base heights: the `NoiseBasedChunkGenerator.getBaseHeight` /
//! `getBaseColumn` path (`NoiseBasedChunkGenerator`),
//! which structures query through `ChunkGenerator.getFirstOccupiedHeight`.
//!
//! Vanilla 26.3 answers both through `iterateNoiseColumn`
//! (`NoiseBasedChunkGenerator`): a fresh `NoiseChunk` over the
//! exact `1 x height x 1` volume at `(x, z)`, with no beardifier (the query
//! runs before and independently of the chunk's own structures). The port
//! builds one per query, so a result never depends on earlier queries.

use mc_data::block::BlockState;
use serde_json::Value;

use crate::aquifer::{FluidPicker, SampleVolume};
use crate::biome_source::BiomeSource;
use crate::chunk::NoiseGeneratorSettings;
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::structure::world::{ChunkGeneratorAccess, HeightAccessor, HeightmapType, NoiseColumn};

/// `NoiseBasedChunkGenerator` (`NoiseBasedChunkGenerator`): the biome
/// source plus the `NoiseGeneratorSettings` the column queries need.
pub struct NoiseChunkGenerator {
    pub biome_source: BiomeSource,
    pub settings: NoiseGeneratorSettings,
}

impl NoiseChunkGenerator {
    /// The overworld/nether/end generator for a noise-settings preset.
    pub fn from_preset(preset: &str) -> Self {
        let settings_id = crate::biome_source::noise_settings_for_preset(preset);
        let settings_json = crate::random_state::noise_settings_json(settings_id)
            .unwrap_or_else(|| panic!("no embedded noise settings for {settings_id}"));
        let settings = NoiseGeneratorSettings::from_json(
            &serde_json::from_str::<Value>(settings_json).expect("embedded noise settings JSON"),
        );
        Self {
            biome_source: BiomeSource::from_preset(preset),
            settings,
        }
    }

    /// The generator for a biome-source preset under the runtime data (W11):
    /// the overlay's dimension document for the biome source and its
    /// `generator.settings` for the noise settings. Vanilla delegates to
    /// [`Self::from_preset`].
    pub fn from_data(data: &crate::worldgen_data::WorldgenData, preset: &str) -> Self {
        match data {
            crate::worldgen_data::WorldgenData::Vanilla => Self::from_preset(preset),
            crate::worldgen_data::WorldgenData::Overlaid(_) => {
                let settings_id = data.settings_for_preset(preset);
                let settings_json = data
                    .noise_settings_json(&settings_id)
                    .unwrap_or_else(|| panic!("no noise settings for {settings_id}"));
                let settings = NoiseGeneratorSettings::from_json_with_data(
                    &serde_json::from_str::<Value>(&settings_json).expect("noise settings JSON"),
                    data,
                );
                Self {
                    biome_source: BiomeSource::from_data(data, preset),
                    settings,
                }
            }
        }
    }

    /// The one-column `NoiseChunk` vanilla builds for `iterateNoiseColumn`
    /// (`NoiseBasedChunkGenerator`): the exact `1 x height x 1`
    /// volume at `(x, z)`, no beardifier.
    fn column_noise(&self, rs: &RandomState, x: i32, z: i32, min_y: i32, height: i32) -> NoiseChunk {
        let picker = FluidPicker::new(self.settings.sea_level, self.settings.default_fluid);
        NoiseChunk::new_with_origin(
            rs,
            SampleVolume::column(x, z, min_y, height),
            1,
            self.settings.cell_width,
            self.settings.cell_height,
            self.settings.aquifers,
            picker,
            self.settings.default_block,
            None,
        )
    }
}

impl ChunkGeneratorAccess for NoiseChunkGenerator {
    fn sea_level(&self) -> i32 {
        self.settings.sea_level
    }

    fn min_y(&self) -> i32 {
        self.settings.min_y
    }

    fn gen_depth(&self) -> i32 {
        self.settings.height
    }

    /// `NoiseBasedChunkGenerator.getBaseColumn`
    /// (`NoiseBasedChunkGenerator`): the same
    /// `iterateNoiseColumn` walk `getBaseHeight` uses, with no tester.
    fn get_base_column(
        &self,
        x: i32,
        z: i32,
        height_accessor: &HeightAccessor,
        rs: &mut RandomState,
    ) -> NoiseColumn {
        let (min_y, height) = height_accessor.clamp_to_accessor(self.settings.min_y, self.settings.height);
        if height <= 0 {
            return NoiseColumn { min_y, column: Vec::new() };
        }
        let mut noise = self.column_noise(rs, x, z, min_y, height);
        let never = |_: BlockState| false;
        let (_, column) = noise.base_column(x, z, min_y, height, &never, true);
        NoiseColumn { min_y, column }
    }

    fn biome_source(&self) -> &BiomeSource {
        &self.biome_source
    }

    /// `NoiseBasedChunkGenerator.getBaseHeight` (`NoiseBasedChunkGenerator`).
    fn get_base_height(
        &self,
        x: i32,
        z: i32,
        ty: HeightmapType,
        height_accessor: &HeightAccessor,
        rs: &mut RandomState,
    ) -> i32 {
        // `type.isOpaque()` (`Heightmap`) is the tester vanilla
        // passes to `iterateNoiseColumn` (`NoiseBasedChunkGenerator`).
        let tester = |state: BlockState| -> bool { ty.is_opaque(state) };
        // 26.3 `NoiseBasedChunkGenerator.getBaseHeight`
        // (`NoiseBasedChunkGenerator`) walks
        // `iterateNoiseColumn`, which samples `finalDensity` directly through a
        // `1 x height x 1` volume — it does NOT use the cell-interpolation
        // machinery. The two paths disagree at cell boundaries, and the
        // structure code (mineshaft mesa heights, `onTopOfChunkCenter`) reads
        // this one.
        let (min_y, height) = height_accessor.clamp_to_accessor(self.settings.min_y, self.settings.height);
        if height <= 0 {
            return height_accessor.min_y();
        }
        // In tall columns (e.g. Overworld -64..320), the topmost occupied block almost always lies well above y = 40.
        // Try a cell-aligned upper window first and accept hits strictly above `band_min + 16` (preserving full
        // `AquiferGrid` below-cell padding), falling back to the full column otherwise.
        let ch = self.settings.cell_height.max(1);
        let max_y = min_y + height;
        if min_y < 40 && max_y > 128 && ch == 8 {
            let band_min = 40;
            let band_height = max_y - band_min;
            let mut noise = self.column_noise(rs, x, z, band_min, band_height);
            if let Some(hit) = noise.first_occupied_height(x, z, band_min, band_height, &tester) {
                if hit >= band_min + 16 {
                    return hit;
                }
            }
        }
        // A fresh one-column `NoiseChunk` per query (`NoiseBasedChunkGenerator`).
        // Its aquifer window is this column (`SampleVolume::column`), so the
        // answer does not depend on which columns were queried before it.
        let mut noise = self.column_noise(rs, x, z, min_y, height);
        noise
            .first_occupied_height(x, z, min_y, height, &tester)
            .unwrap_or(height_accessor.min_y())
    }
}
