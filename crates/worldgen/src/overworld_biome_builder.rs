//! `OverworldBiomeBuilder` (`OverworldBiomeBuilder`).
//!
//! Debug square-terrain path (`SharedConstants.debugGenerateSquareTerrainWithoutNoise`)
//! is not ported — that flag is off in production 26.1.2.

use crate::climate::{Parameter, ParameterList, ParameterPoint};

fn biome(name: &'static str) -> u16 {
    mc_data::synced::biome_id(name).unwrap_or_else(|| panic!("unknown biome {name}"))
}

/// `OverworldBiomeBuilder` (`OverworldBiomeBuilder`).
pub struct OverworldBiomeBuilder {
    full_range: Parameter,
    temperatures: [Parameter; 5],
    humidities: [Parameter; 5],
    erosions: [Parameter; 7],
    frozen_range: Parameter,
    unfrozen_range: Parameter,
    mushroom_fields_continentalness: Parameter,
    deep_ocean_continentalness: Parameter,
    ocean_continentalness: Parameter,
    coast_continentalness: Parameter,
    inland_continentalness: Parameter,
    near_inland_continentalness: Parameter,
    mid_inland_continentalness: Parameter,
    far_inland_continentalness: Parameter,
    oceans: [[&'static str; 5]; 2],
    middle_biomes: [[&'static str; 5]; 5],
    middle_biomes_variant: [[Option<&'static str>; 5]; 5],
    plateau_biomes: [[&'static str; 5]; 5],
    plateau_biomes_variant: [[Option<&'static str>; 5]; 5],
    shattered_biomes: [[Option<&'static str>; 5]; 5],
}

impl Default for OverworldBiomeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl OverworldBiomeBuilder {
    pub fn new() -> Self {
        let temperatures = [
            Parameter::span(-1.0, -0.45),
            Parameter::span(-0.45, -0.15),
            Parameter::span(-0.15, 0.2),
            Parameter::span(0.2, 0.55),
            Parameter::span(0.55, 1.0),
        ];
        let humidities = [
            Parameter::span(-1.0, -0.35),
            Parameter::span(-0.35, -0.1),
            Parameter::span(-0.1, 0.1),
            Parameter::span(0.1, 0.3),
            Parameter::span(0.3, 1.0),
        ];
        let erosions = [
            Parameter::span(-1.0, -0.78),
            Parameter::span(-0.78, -0.375),
            Parameter::span(-0.375, -0.2225),
            Parameter::span(-0.2225, 0.05),
            Parameter::span(0.05, 0.45),
            Parameter::span(0.45, 0.55),
            Parameter::span(0.55, 1.0),
        ];
        Self {
            full_range: Parameter::span(-1.0, 1.0),
            temperatures,
            humidities,
            erosions,
            frozen_range: temperatures[0],
            unfrozen_range: Parameter::span_params(temperatures[1], temperatures[4]),
            mushroom_fields_continentalness: Parameter::span(-1.2, -1.05),
            deep_ocean_continentalness: Parameter::span(-1.05, -0.455),
            ocean_continentalness: Parameter::span(-0.455, -0.19),
            coast_continentalness: Parameter::span(-0.19, -0.11),
            inland_continentalness: Parameter::span(-0.11, 0.55),
            near_inland_continentalness: Parameter::span(-0.11, 0.03),
            mid_inland_continentalness: Parameter::span(0.03, 0.3),
            far_inland_continentalness: Parameter::span(0.3, 1.0),
            oceans: [
                [
                    "minecraft:deep_frozen_ocean",
                    "minecraft:deep_cold_ocean",
                    "minecraft:deep_ocean",
                    "minecraft:deep_lukewarm_ocean",
                    "minecraft:warm_ocean",
                ],
                [
                    "minecraft:frozen_ocean",
                    "minecraft:cold_ocean",
                    "minecraft:ocean",
                    "minecraft:lukewarm_ocean",
                    "minecraft:warm_ocean",
                ],
            ],
            middle_biomes: [
                [
                    "minecraft:snowy_plains",
                    "minecraft:snowy_plains",
                    "minecraft:snowy_plains",
                    "minecraft:snowy_taiga",
                    "minecraft:taiga",
                ],
                [
                    "minecraft:plains",
                    "minecraft:plains",
                    "minecraft:forest",
                    "minecraft:taiga",
                    "minecraft:old_growth_spruce_taiga",
                ],
                [
                    "minecraft:flower_forest",
                    "minecraft:plains",
                    "minecraft:forest",
                    "minecraft:birch_forest",
                    "minecraft:dark_forest",
                ],
                [
                    "minecraft:savanna",
                    "minecraft:savanna",
                    "minecraft:forest",
                    "minecraft:jungle",
                    "minecraft:jungle",
                ],
                [
                    "minecraft:desert",
                    "minecraft:desert",
                    "minecraft:desert",
                    "minecraft:desert",
                    "minecraft:desert",
                ],
            ],
            middle_biomes_variant: [
                [
                    Some("minecraft:ice_spikes"),
                    None,
                    Some("minecraft:snowy_taiga"),
                    None,
                    None,
                ],
                // 26.3 replaced this slot's `null` with `dappled_forest`
                // (OverworldBiomeBuilder), which is the 92 climate
                // points `docs/26.3-upgrade-diff.md` §5 counts as
                // `plains -> dappled_forest`.
                [
                    Some("minecraft:dappled_forest"),
                    None,
                    None,
                    None,
                    Some("minecraft:old_growth_pine_taiga"),
                ],
                [
                    Some("minecraft:sunflower_plains"),
                    None,
                    None,
                    Some("minecraft:old_growth_birch_forest"),
                    None,
                ],
                [
                    None,
                    None,
                    Some("minecraft:plains"),
                    Some("minecraft:sparse_jungle"),
                    Some("minecraft:bamboo_jungle"),
                ],
                [None, None, None, None, None],
            ],
            plateau_biomes: [
                [
                    "minecraft:snowy_plains",
                    "minecraft:snowy_plains",
                    "minecraft:snowy_plains",
                    "minecraft:snowy_taiga",
                    "minecraft:snowy_taiga",
                ],
                [
                    "minecraft:meadow",
                    "minecraft:meadow",
                    "minecraft:forest",
                    "minecraft:taiga",
                    "minecraft:old_growth_spruce_taiga",
                ],
                [
                    "minecraft:meadow",
                    "minecraft:meadow",
                    "minecraft:meadow",
                    "minecraft:meadow",
                    "minecraft:pale_garden",
                ],
                [
                    "minecraft:savanna_plateau",
                    "minecraft:savanna_plateau",
                    "minecraft:forest",
                    "minecraft:forest",
                    "minecraft:jungle",
                ],
                [
                    "minecraft:badlands",
                    "minecraft:badlands",
                    "minecraft:badlands",
                    "minecraft:wooded_badlands",
                    "minecraft:wooded_badlands",
                ],
            ],
            plateau_biomes_variant: [
                [Some("minecraft:ice_spikes"), None, None, None, None],
                [
                    Some("minecraft:cherry_grove"),
                    None,
                    Some("minecraft:meadow"),
                    Some("minecraft:meadow"),
                    Some("minecraft:old_growth_pine_taiga"),
                ],
                [
                    Some("minecraft:cherry_grove"),
                    Some("minecraft:cherry_grove"),
                    Some("minecraft:forest"),
                    Some("minecraft:birch_forest"),
                    None,
                ],
                [None, None, None, None, None],
                [
                    Some("minecraft:eroded_badlands"),
                    Some("minecraft:eroded_badlands"),
                    None,
                    None,
                    None,
                ],
            ],
            shattered_biomes: [
                [
                    Some("minecraft:windswept_gravelly_hills"),
                    Some("minecraft:windswept_gravelly_hills"),
                    Some("minecraft:windswept_hills"),
                    Some("minecraft:windswept_forest"),
                    Some("minecraft:windswept_forest"),
                ],
                [
                    Some("minecraft:windswept_gravelly_hills"),
                    Some("minecraft:windswept_gravelly_hills"),
                    Some("minecraft:windswept_hills"),
                    Some("minecraft:windswept_forest"),
                    Some("minecraft:windswept_forest"),
                ],
                [
                    Some("minecraft:windswept_hills"),
                    Some("minecraft:windswept_hills"),
                    Some("minecraft:windswept_hills"),
                    Some("minecraft:windswept_forest"),
                    Some("minecraft:windswept_forest"),
                ],
                [None, None, None, None, None],
                [None, None, None, None, None],
            ],
        }
    }

    /// `OverworldBiomeBuilder.addBiomes` (`OverworldBiomeBuilder`).
    pub fn add_biomes(&self, out: &mut Vec<(ParameterPoint, u16)>) {
        self.add_off_coast_biomes(out);
        self.add_inland_biomes(out);
        self.add_underground_biomes(out);
    }

    pub fn parameter_list(&self) -> ParameterList<u16> {
        let mut values = Vec::new();
        self.add_biomes(&mut values);
        ParameterList::new(values)
    }

    fn add_off_coast_biomes(&self, out: &mut Vec<(ParameterPoint, u16)>) {
        self.add_surface_biome(
            out,
            self.full_range,
            self.full_range,
            self.mushroom_fields_continentalness,
            self.full_range,
            self.full_range,
            0.0,
            "minecraft:mushroom_fields",
        );
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            self.add_surface_biome(
                out,
                temperature,
                self.full_range,
                self.deep_ocean_continentalness,
                self.full_range,
                self.full_range,
                0.0,
                self.oceans[0][temperature_index],
            );
            self.add_surface_biome(
                out,
                temperature,
                self.full_range,
                self.ocean_continentalness,
                self.full_range,
                self.full_range,
                0.0,
                self.oceans[1][temperature_index],
            );
        }
    }

    fn add_inland_biomes(&self, out: &mut Vec<(ParameterPoint, u16)>) {
        self.add_mid_slice(out, Parameter::span(-1.0, -0.93333334));
        self.add_high_slice(out, Parameter::span(-0.93333334, -0.7666667));
        self.add_peaks(out, Parameter::span(-0.7666667, -0.56666666));
        self.add_high_slice(out, Parameter::span(-0.56666666, -0.4));
        self.add_mid_slice(out, Parameter::span(-0.4, -0.26666668));
        self.add_low_slice(out, Parameter::span(-0.26666668, -0.05));
        self.add_valleys(out, Parameter::span(-0.05, 0.05));
        self.add_low_slice(out, Parameter::span(0.05, 0.26666668));
        self.add_mid_slice(out, Parameter::span(0.26666668, 0.4));
        self.add_high_slice(out, Parameter::span(0.4, 0.56666666));
        self.add_peaks(out, Parameter::span(0.56666666, 0.7666667));
        self.add_high_slice(out, Parameter::span(0.7666667, 0.93333334));
        self.add_mid_slice(out, Parameter::span(0.93333334, 1.0));
    }

    fn add_peaks(&self, out: &mut Vec<(ParameterPoint, u16)>, weirdness: Parameter) {
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            for humidity_index in 0..self.humidities.len() {
                let humidity = self.humidities[humidity_index];
                let middle_biome = self.pick_middle_biome(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot =
                    self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot_or_slope_if_cold = self
                    .pick_middle_biome_or_badlands_if_hot_or_slope_if_cold(
                        temperature_index,
                        humidity_index,
                        weirdness,
                    );
                let plateau_biome = self.pick_plateau_biome(temperature_index, humidity_index, weirdness);
                let shattered_biome = self.pick_shattered_biome(temperature_index, humidity_index, weirdness);
                let shattered_biome_or_windswept_savanna = self.maybe_pick_windswept_savanna_biome(
                    temperature_index,
                    humidity_index,
                    weirdness,
                    shattered_biome,
                );
                let peak_biome = self.pick_peak_biome(temperature_index, humidity_index, weirdness);
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                    self.erosions[0],
                    weirdness,
                    0.0,
                    peak_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    self.erosions[1],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot_or_slope_if_cold,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[1],
                    weirdness,
                    0.0,
                    peak_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    Parameter::span_params(self.erosions[2], self.erosions[3]),
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[2],
                    weirdness,
                    0.0,
                    plateau_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.mid_inland_continentalness,
                    self.erosions[3],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.far_inland_continentalness,
                    self.erosions[3],
                    weirdness,
                    0.0,
                    plateau_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                    self.erosions[4],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_biome_or_windswept_savanna,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                    self.erosions[6],
                    weirdness,
                    0.0,
                    middle_biome,
                );
            }
        }
    }

    fn add_high_slice(&self, out: &mut Vec<(ParameterPoint, u16)>, weirdness: Parameter) {
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            for humidity_index in 0..self.humidities.len() {
                let humidity = self.humidities[humidity_index];
                let middle_biome = self.pick_middle_biome(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot =
                    self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot_or_slope_if_cold = self
                    .pick_middle_biome_or_badlands_if_hot_or_slope_if_cold(
                        temperature_index,
                        humidity_index,
                        weirdness,
                    );
                let plateau_biome = self.pick_plateau_biome(temperature_index, humidity_index, weirdness);
                let shattered_biome = self.pick_shattered_biome(temperature_index, humidity_index, weirdness);
                let middle_biome_or_windswept_savanna = self.maybe_pick_windswept_savanna_biome(
                    temperature_index,
                    humidity_index,
                    weirdness,
                    middle_biome,
                );
                let slope_biome = self.pick_slope_biome(temperature_index, humidity_index, weirdness);
                let peak_biome = self.pick_peak_biome(temperature_index, humidity_index, weirdness);
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.coast_continentalness,
                    Parameter::span_params(self.erosions[0], self.erosions[1]),
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    self.erosions[0],
                    weirdness,
                    0.0,
                    slope_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[0],
                    weirdness,
                    0.0,
                    peak_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    self.erosions[1],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot_or_slope_if_cold,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[1],
                    weirdness,
                    0.0,
                    slope_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    Parameter::span_params(self.erosions[2], self.erosions[3]),
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[2],
                    weirdness,
                    0.0,
                    plateau_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.mid_inland_continentalness,
                    self.erosions[3],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.far_inland_continentalness,
                    self.erosions[3],
                    weirdness,
                    0.0,
                    plateau_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                    self.erosions[4],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    middle_biome_or_windswept_savanna,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                    self.erosions[6],
                    weirdness,
                    0.0,
                    middle_biome,
                );
            }
        }
    }

    fn add_mid_slice(&self, out: &mut Vec<(ParameterPoint, u16)>, weirdness: Parameter) {
        self.add_surface_biome(
            out,
            self.full_range,
            self.full_range,
            self.coast_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[2]),
            weirdness,
            0.0,
            "minecraft:stony_shore",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[1], self.temperatures[2]),
            self.full_range,
            Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:swamp",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[3], self.temperatures[4]),
            self.full_range,
            Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:mangrove_swamp",
        );
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            for humidity_index in 0..self.humidities.len() {
                let humidity = self.humidities[humidity_index];
                let middle_biome = self.pick_middle_biome(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot =
                    self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot_or_slope_if_cold = self
                    .pick_middle_biome_or_badlands_if_hot_or_slope_if_cold(
                        temperature_index,
                        humidity_index,
                        weirdness,
                    );
                let shattered_biome = self.pick_shattered_biome(temperature_index, humidity_index, weirdness);
                let plateau_biome = self.pick_plateau_biome(temperature_index, humidity_index, weirdness);
                let beach_biome = self.pick_beach_biome(temperature_index);
                let middle_biome_or_windswept_savanna = self.maybe_pick_windswept_savanna_biome(
                    temperature_index,
                    humidity_index,
                    weirdness,
                    middle_biome,
                );
                let shattered_coast_biome =
                    self.pick_shattered_coast_biome(temperature_index, humidity_index, weirdness);
                let slope_biome = self.pick_slope_biome(temperature_index, humidity_index, weirdness);
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[0],
                    weirdness,
                    0.0,
                    slope_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.near_inland_continentalness, self.mid_inland_continentalness),
                    self.erosions[1],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot_or_slope_if_cold,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.far_inland_continentalness,
                    self.erosions[1],
                    weirdness,
                    0.0,
                    if temperature_index == 0 {
                        slope_biome
                    } else {
                        plateau_biome
                    },
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    self.erosions[2],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.mid_inland_continentalness,
                    self.erosions[2],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.far_inland_continentalness,
                    self.erosions[2],
                    weirdness,
                    0.0,
                    plateau_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.coast_continentalness, self.near_inland_continentalness),
                    self.erosions[3],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[3],
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                if weirdness.max < 0 {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        self.coast_continentalness,
                        self.erosions[4],
                        weirdness,
                        0.0,
                        beach_biome,
                    );
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        Parameter::span_params(
                            self.near_inland_continentalness,
                            self.far_inland_continentalness,
                        ),
                        self.erosions[4],
                        weirdness,
                        0.0,
                        middle_biome,
                    );
                } else {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
                        self.erosions[4],
                        weirdness,
                        0.0,
                        middle_biome,
                    );
                }
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.coast_continentalness,
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_coast_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    self.erosions[5],
                    weirdness,
                    0.0,
                    middle_biome_or_windswept_savanna,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_biome,
                );
                if weirdness.max < 0 {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        self.coast_continentalness,
                        self.erosions[6],
                        weirdness,
                        0.0,
                        beach_biome,
                    );
                } else {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        self.coast_continentalness,
                        self.erosions[6],
                        weirdness,
                        0.0,
                        middle_biome,
                    );
                }
                if temperature_index == 0 {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        Parameter::span_params(
                            self.near_inland_continentalness,
                            self.far_inland_continentalness,
                        ),
                        self.erosions[6],
                        weirdness,
                        0.0,
                        middle_biome,
                    );
                }
            }
        }
    }

    fn add_low_slice(&self, out: &mut Vec<(ParameterPoint, u16)>, weirdness: Parameter) {
        self.add_surface_biome(
            out,
            self.full_range,
            self.full_range,
            self.coast_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[2]),
            weirdness,
            0.0,
            "minecraft:stony_shore",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[1], self.temperatures[2]),
            self.full_range,
            Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:swamp",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[3], self.temperatures[4]),
            self.full_range,
            Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:mangrove_swamp",
        );
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            for humidity_index in 0..self.humidities.len() {
                let humidity = self.humidities[humidity_index];
                let middle_biome = self.pick_middle_biome(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot =
                    self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness);
                let middle_biome_or_badlands_if_hot_or_slope_if_cold = self
                    .pick_middle_biome_or_badlands_if_hot_or_slope_if_cold(
                        temperature_index,
                        humidity_index,
                        weirdness,
                    );
                let beach_biome = self.pick_beach_biome(temperature_index);
                let middle_biome_or_windswept_savanna = self.maybe_pick_windswept_savanna_biome(
                    temperature_index,
                    humidity_index,
                    weirdness,
                    middle_biome,
                );
                let shattered_coast_biome =
                    self.pick_shattered_coast_biome(temperature_index, humidity_index, weirdness);
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    Parameter::span_params(self.erosions[0], self.erosions[1]),
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    Parameter::span_params(self.erosions[0], self.erosions[1]),
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot_or_slope_if_cold,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    Parameter::span_params(self.erosions[2], self.erosions[3]),
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    Parameter::span_params(self.erosions[2], self.erosions[3]),
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.coast_continentalness,
                    Parameter::span_params(self.erosions[3], self.erosions[4]),
                    weirdness,
                    0.0,
                    beach_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.near_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[4],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.coast_continentalness,
                    self.erosions[5],
                    weirdness,
                    0.0,
                    shattered_coast_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.near_inland_continentalness,
                    self.erosions[5],
                    weirdness,
                    0.0,
                    middle_biome_or_windswept_savanna,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    self.erosions[5],
                    weirdness,
                    0.0,
                    middle_biome,
                );
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    self.coast_continentalness,
                    self.erosions[6],
                    weirdness,
                    0.0,
                    beach_biome,
                );
                if temperature_index == 0 {
                    self.add_surface_biome(
                        out,
                        temperature,
                        humidity,
                        Parameter::span_params(
                            self.near_inland_continentalness,
                            self.far_inland_continentalness,
                        ),
                        self.erosions[6],
                        weirdness,
                        0.0,
                        middle_biome,
                    );
                }
            }
        }
    }

    fn add_valleys(&self, out: &mut Vec<(ParameterPoint, u16)>, weirdness: Parameter) {
        self.add_surface_biome(
            out,
            self.frozen_range,
            self.full_range,
            self.coast_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[1]),
            weirdness,
            0.0,
            if weirdness.max < 0 {
                "minecraft:stony_shore"
            } else {
                "minecraft:frozen_river"
            },
        );
        self.add_surface_biome(
            out,
            self.unfrozen_range,
            self.full_range,
            self.coast_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[1]),
            weirdness,
            0.0,
            if weirdness.max < 0 {
                "minecraft:stony_shore"
            } else {
                "minecraft:river"
            },
        );
        self.add_surface_biome(
            out,
            self.frozen_range,
            self.full_range,
            self.near_inland_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[1]),
            weirdness,
            0.0,
            "minecraft:frozen_river",
        );
        self.add_surface_biome(
            out,
            self.unfrozen_range,
            self.full_range,
            self.near_inland_continentalness,
            Parameter::span_params(self.erosions[0], self.erosions[1]),
            weirdness,
            0.0,
            "minecraft:river",
        );
        self.add_surface_biome(
            out,
            self.frozen_range,
            self.full_range,
            Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
            Parameter::span_params(self.erosions[2], self.erosions[5]),
            weirdness,
            0.0,
            "minecraft:frozen_river",
        );
        self.add_surface_biome(
            out,
            self.unfrozen_range,
            self.full_range,
            Parameter::span_params(self.coast_continentalness, self.far_inland_continentalness),
            Parameter::span_params(self.erosions[2], self.erosions[5]),
            weirdness,
            0.0,
            "minecraft:river",
        );
        self.add_surface_biome(
            out,
            self.frozen_range,
            self.full_range,
            self.coast_continentalness,
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:frozen_river",
        );
        self.add_surface_biome(
            out,
            self.unfrozen_range,
            self.full_range,
            self.coast_continentalness,
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:river",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[1], self.temperatures[2]),
            self.full_range,
            Parameter::span_params(self.inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:swamp",
        );
        self.add_surface_biome(
            out,
            Parameter::span_params(self.temperatures[3], self.temperatures[4]),
            self.full_range,
            Parameter::span_params(self.inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:mangrove_swamp",
        );
        self.add_surface_biome(
            out,
            self.frozen_range,
            self.full_range,
            Parameter::span_params(self.inland_continentalness, self.far_inland_continentalness),
            self.erosions[6],
            weirdness,
            0.0,
            "minecraft:frozen_river",
        );
        for temperature_index in 0..self.temperatures.len() {
            let temperature = self.temperatures[temperature_index];
            for humidity_index in 0..self.humidities.len() {
                let humidity = self.humidities[humidity_index];
                let middle_biome_or_badlands_if_hot =
                    self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness);
                self.add_surface_biome(
                    out,
                    temperature,
                    humidity,
                    Parameter::span_params(self.mid_inland_continentalness, self.far_inland_continentalness),
                    Parameter::span_params(self.erosions[0], self.erosions[1]),
                    weirdness,
                    0.0,
                    middle_biome_or_badlands_if_hot,
                );
            }
        }
    }

    /// `OverworldBiomeBuilder.addUndergroundBiomes` (`OverworldBiomeBuilder`;
    /// sulfur caves added in 26.2, ice caves and non-lush humidity clamp added in 26.4).
    fn add_underground_biomes(&self, out: &mut Vec<(ParameterPoint, u16)>) {
        let non_lush_humidity = Parameter::span(-1.0, 0.7);
        self.add_underground_biome(
            out,
            self.full_range,
            non_lush_humidity,
            Parameter::span(0.8, 1.0),
            self.full_range,
            self.full_range,
            0.0,
            "minecraft:dripstone_caves",
        );
        self.add_underground_biome(
            out,
            self.full_range,
            Parameter::span(0.7, 1.0),
            self.full_range,
            self.full_range,
            self.full_range,
            0.0,
            "minecraft:lush_caves",
        );
        self.add_underground_biome(
            out,
            self.full_range,
            non_lush_humidity,
            Parameter::span_params(self.coast_continentalness, self.inland_continentalness),
            Parameter::span_params(self.erosions[5], self.erosions[6]),
            Parameter::span(-1.1, -0.85),
            0.0,
            "minecraft:sulfur_caves",
        );
        self.add_bottom_biome(
            out,
            self.full_range,
            self.full_range,
            self.full_range,
            Parameter::span_params(self.erosions[0], self.erosions[1]),
            self.full_range,
            0.0,
            "minecraft:deep_dark",
        );
        self.add_underground_biome(
            out,
            Parameter::span(-1.0, -0.8),
            non_lush_humidity,
            Parameter::span_params(self.deep_ocean_continentalness, self.ocean_continentalness),
            self.full_range,
            Parameter::span(0.5, 1.1),
            0.0,
            "minecraft:ice_caves",
        );
    }

    fn pick_middle_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if weirdness.max < 0 {
            return self.middle_biomes[temperature_index][humidity_index];
        }
        self.middle_biomes_variant[temperature_index][humidity_index]
            .unwrap_or(self.middle_biomes[temperature_index][humidity_index])
    }

    fn pick_middle_biome_or_badlands_if_hot(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if temperature_index == 4 {
            self.pick_badlands_biome(humidity_index, weirdness)
        } else {
            self.pick_middle_biome(temperature_index, humidity_index, weirdness)
        }
    }

    fn pick_middle_biome_or_badlands_if_hot_or_slope_if_cold(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if temperature_index == 0 {
            self.pick_slope_biome(temperature_index, humidity_index, weirdness)
        } else {
            self.pick_middle_biome_or_badlands_if_hot(temperature_index, humidity_index, weirdness)
        }
    }

    fn maybe_pick_windswept_savanna_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
        underlying_biome: &'static str,
    ) -> &'static str {
        if temperature_index > 1 && humidity_index < 4 && weirdness.max >= 0 {
            "minecraft:windswept_savanna"
        } else {
            underlying_biome
        }
    }

    fn pick_shattered_coast_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        let beach_or_middle = if weirdness.max >= 0 {
            self.pick_middle_biome(temperature_index, humidity_index, weirdness)
        } else {
            self.pick_beach_biome(temperature_index)
        };
        self.maybe_pick_windswept_savanna_biome(
            temperature_index,
            humidity_index,
            weirdness,
            beach_or_middle,
        )
    }

    fn pick_beach_biome(&self, temperature_index: usize) -> &'static str {
        if temperature_index == 0 {
            "minecraft:snowy_beach"
        } else if temperature_index == 4 {
            "minecraft:desert"
        } else {
            "minecraft:beach"
        }
    }

    fn pick_badlands_biome(&self, humidity_index: usize, weirdness: Parameter) -> &'static str {
        if humidity_index < 2 {
            if weirdness.max < 0 {
                "minecraft:badlands"
            } else {
                "minecraft:eroded_badlands"
            }
        } else if humidity_index < 3 {
            "minecraft:badlands"
        } else {
            "minecraft:wooded_badlands"
        }
    }

    fn pick_plateau_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if weirdness.max >= 0 {
            if let Some(variant) = self.plateau_biomes_variant[temperature_index][humidity_index] {
                return variant;
            }
        }
        self.plateau_biomes[temperature_index][humidity_index]
    }

    fn pick_peak_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if temperature_index <= 2 {
            if weirdness.max < 0 {
                "minecraft:jagged_peaks"
            } else {
                "minecraft:frozen_peaks"
            }
        } else if temperature_index == 3 {
            "minecraft:stony_peaks"
        } else {
            self.pick_badlands_biome(humidity_index, weirdness)
        }
    }

    fn pick_slope_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        if temperature_index >= 3 {
            self.pick_plateau_biome(temperature_index, humidity_index, weirdness)
        } else if humidity_index <= 1 {
            "minecraft:snowy_slopes"
        } else {
            "minecraft:grove"
        }
    }

    fn pick_shattered_biome(
        &self,
        temperature_index: usize,
        humidity_index: usize,
        weirdness: Parameter,
    ) -> &'static str {
        self.shattered_biomes[temperature_index][humidity_index]
            .unwrap_or_else(|| self.pick_middle_biome(temperature_index, humidity_index, weirdness))
    }

    fn add_surface_biome(
        &self,
        out: &mut Vec<(ParameterPoint, u16)>,
        temperature: Parameter,
        humidity: Parameter,
        continentalness: Parameter,
        erosion: Parameter,
        weirdness: Parameter,
        offset: f32,
        second: &'static str,
    ) {
        let id = biome(second);
        out.push((
            ParameterPoint::parameters(
                temperature,
                humidity,
                continentalness,
                erosion,
                Parameter::point(0.0),
                weirdness,
                offset,
            ),
            id,
        ));
        out.push((
            ParameterPoint::parameters(
                temperature,
                humidity,
                continentalness,
                erosion,
                Parameter::point(1.0),
                weirdness,
                offset,
            ),
            id,
        ));
    }

    fn add_underground_biome(
        &self,
        out: &mut Vec<(ParameterPoint, u16)>,
        temperature: Parameter,
        humidity: Parameter,
        continentalness: Parameter,
        erosion: Parameter,
        weirdness: Parameter,
        offset: f32,
        name: &'static str,
    ) {
        out.push((
            ParameterPoint::parameters(
                temperature,
                humidity,
                continentalness,
                erosion,
                Parameter::span(0.2, 0.9),
                weirdness,
                offset,
            ),
            biome(name),
        ));
    }

    fn add_bottom_biome(
        &self,
        out: &mut Vec<(ParameterPoint, u16)>,
        temperature: Parameter,
        humidity: Parameter,
        continentalness: Parameter,
        erosion: Parameter,
        weirdness: Parameter,
        offset: f32,
        name: &'static str,
    ) {
        out.push((
            ParameterPoint::parameters(
                temperature,
                humidity,
                continentalness,
                erosion,
                Parameter::point(1.1),
                weirdness,
                offset,
            ),
            biome(name),
        ));
    }
}

/// `MultiNoiseBiomeSourceParameterList.Preset.NETHER` (`MultiNoiseBiomeSourceParameterList`).
pub fn nether_parameter_list() -> ParameterList<u16> {
    ParameterList::new(vec![
        (
            ParameterPoint::parameters_f(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            biome("minecraft:nether_wastes"),
        ),
        (
            ParameterPoint::parameters_f(0.0, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0),
            biome("minecraft:soul_sand_valley"),
        ),
        (
            ParameterPoint::parameters_f(0.4, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            biome("minecraft:crimson_forest"),
        ),
        (
            ParameterPoint::parameters_f(0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.375),
            biome("minecraft:warped_forest"),
        ),
        (
            ParameterPoint::parameters_f(-0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.175),
            biome("minecraft:basalt_deltas"),
        ),
    ])
}

/// `Preset.generateOverworldBiomes` (`MultiNoiseBiomeSourceParameterList`).
pub fn overworld_parameter_list() -> ParameterList<u16> {
    OverworldBiomeBuilder::new().parameter_list()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `addUndergroundBiomes` (`OverworldBiomeBuilder`, 26.4): dripstone, lush,
    /// sulfur caves, deep dark bottom biome, then ice caves, with non-lush
    /// cave biomes clamped to humidity `[-1.0, 0.7]`.
    #[test]
    fn underground_biomes_match_26_4_order_and_parameters() {
        let mut out = Vec::new();
        OverworldBiomeBuilder::new().add_underground_biomes(&mut out);
        let ids: Vec<u16> = out.iter().map(|(_, id)| *id).collect();
        assert_eq!(
            ids,
            vec![
                biome("minecraft:dripstone_caves"),
                biome("minecraft:lush_caves"),
                biome("minecraft:sulfur_caves"),
                biome("minecraft:deep_dark"),
                biome("minecraft:ice_caves"),
            ]
        );
        // Non-lush cave biomes (dripstone, sulfur, ice) all clamp humidity to [-1.0, 0.7].
        for &idx in &[0usize, 2, 4] {
            assert_eq!(out[idx].0.humidity, Parameter::span(-1.0, 0.7));
        }
        // Ice caves: T=[-1.0,-0.8], H=[-1.0,0.7], C=[-1.05,-0.19], E=[-1.0,1.0], D=[0.2,0.9], W=[0.5,1.1].
        let ice = &out[4].0;
        assert_eq!(ice.temperature, Parameter::span(-1.0, -0.8));
        assert_eq!(ice.continentalness, Parameter::span(-1.05, -0.19));
        assert_eq!(ice.erosion, Parameter::span(-1.0, 1.0));
        assert_eq!(ice.depth, Parameter::span(0.2, 0.9));
        assert_eq!(ice.weirdness, Parameter::span(0.5, 1.1));
        assert_eq!(ice.offset, 0);
    }
}
