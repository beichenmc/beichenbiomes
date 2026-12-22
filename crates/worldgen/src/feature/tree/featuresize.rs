//! `feature/featuresize/**` ports (`FeatureSize`, `FeatureSizeType`,
//! `TwoLayersFeatureSize`, `ThreeLayersFeatureSize`).

use serde_json::Value;

/// `FeatureSizeType` (`FeatureSizeType`).
#[derive(Clone, Debug)]
pub enum FeatureSize {
    /// `TwoLayersFeatureSize` (`TwoLayersFeatureSize`).
    TwoLayers {
        limit: i32,
        lower_size: i32,
        upper_size: i32,
        min_clipped_height: Option<i32>,
    },
    /// `ThreeLayersFeatureSize` (`ThreeLayersFeatureSize`).
    ThreeLayers {
        limit: i32,
        upper_limit: i32,
        lower_size: i32,
        middle_size: i32,
        upper_size: i32,
        min_clipped_height: Option<i32>,
    },
}

impl FeatureSize {
    /// `FeatureSize.CODEC` dispatch (`FeatureSize`).
    pub fn parse(v: &Value) -> FeatureSize {
        let min_clipped_height = v["min_clipped_height"].as_i64().map(|h| h as i32);
        match v["type"].as_str().unwrap() {
            "minecraft:two_layers_feature_size" => FeatureSize::TwoLayers {
                limit: v["limit"].as_i64().unwrap_or(1) as i32,
                lower_size: v["lower_size"].as_i64().unwrap_or(0) as i32,
                upper_size: v["upper_size"].as_i64().unwrap_or(1) as i32,
                min_clipped_height,
            },
            "minecraft:three_layers_feature_size" => FeatureSize::ThreeLayers {
                limit: v["limit"].as_i64().unwrap_or(1) as i32,
                upper_limit: v["upper_limit"].as_i64().unwrap_or(1) as i32,
                lower_size: v["lower_size"].as_i64().unwrap_or(0) as i32,
                middle_size: v["middle_size"].as_i64().unwrap_or(1) as i32,
                upper_size: v["upper_size"].as_i64().unwrap_or(1) as i32,
                min_clipped_height,
            },
            other => panic!("unimplemented feature_size {other}"),
        }
    }

    /// `FeatureSize.getSizeAtHeight` (`TwoLayersFeatureSize`,
    /// `ThreeLayersFeatureSize`).
    pub fn get_size_at_height(&self, tree_height: i32, yo: i32) -> i32 {
        match self {
            FeatureSize::TwoLayers {
                limit,
                lower_size,
                upper_size,
                ..
            } => {
                if yo < *limit {
                    *lower_size
                } else {
                    *upper_size
                }
            }
            FeatureSize::ThreeLayers {
                limit,
                upper_limit,
                lower_size,
                middle_size,
                upper_size,
                ..
            } => {
                if yo < *limit {
                    *lower_size
                } else if yo >= tree_height - *upper_limit {
                    *upper_size
                } else {
                    *middle_size
                }
            }
        }
    }

    /// `FeatureSize.minClippedHeight` (`FeatureSize`).
    pub fn min_clipped_height(&self) -> Option<i32> {
        match self {
            FeatureSize::TwoLayers {
                min_clipped_height, ..
            }
            | FeatureSize::ThreeLayers {
                min_clipped_height, ..
            } => *min_clipped_height,
        }
    }
}
