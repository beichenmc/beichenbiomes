//! `world/level/biome/FeatureSorter` port: the per-step feature order the
//! decoration loop walks.
//!
//! Identity: vanilla keys everything on `PlacedFeature` object identity
//! (`Object2IntOpenHashMap` over the registry objects, `Holder` equality is
//! identity), which the port keeps by keying on the placed-feature registry
//! index. The comparator orders by `(step, featureIndex)`
//! (`FeatureSorter`), which is exactly the tuple key.

use rustc_hash::FxHashMap;
use std::collections::{BTreeMap, BTreeSet};

/// `FeatureSorter.buildFeaturesPerStep` (`FeatureSorter`).
///
/// `features_of` yields a biome's `BiomeGenerationSettings.features()` —
/// one list of placed-feature registry indices per `GenerationStep.Decoration`
/// step. `try_reducing_error` mirrors the vanilla flag (`true` from
/// `ChunkGenerator`'s memoized supplier, `ChunkGenerator`); the
/// reduced source list only shapes the panic message since a cycle always
/// throws in vanilla.
pub fn build_features_per_step(
    feature_sources: &[u16],
    features_of: impl Fn(u16) -> Vec<Vec<u32>>,
    try_reducing_error: bool,
) -> Vec<Vec<u32>> {
    match try_build(feature_sources, &features_of) {
        Ok(steps) => steps,
        Err(cycle) => {
            if try_reducing_error {
                let reduced = reduce_sources(feature_sources, &features_of, &cycle);
                panic!("Feature order cycle found, involved sources: {reduced:?}");
            }
            panic!("Feature order cycle found");
        }
    }
}

/// One `FeatureSorter.FeatureData` (`FeatureSorter`) — the placed
/// feature index is the identity, so `(step, featureIndex)` is the whole key.
type FeatureData = (i32, u32);

fn try_build(
    feature_sources: &[u16],
    features_of: &impl Fn(u16) -> Vec<Vec<u32>>,
) -> Result<Vec<Vec<u32>>, Vec<u16>> {
    // `featureIndex.computeIfAbsent(feature, f -> nextFeatureIndex.getAndIncrement())`
    // — first-encounter order assigns the indices (`FeatureSorter`).
    // The sorter's own index is local to this run; `placed_of_local` maps it
    // back to the placed-feature registry index the callers key on (vanilla's
    // `FeatureData` carries the `PlacedFeature` object itself).
    let mut feature_index: FxHashMap<u32, u32> = FxHashMap::default();
    let mut placed_of_local: Vec<u32> = Vec::new();
    let mut next_feature_index = 0u32;
    // `Map<FeatureData, Set<FeatureData>> edges = new TreeMap<>(featureDataComparator)`
    // (`FeatureSorter`).
    let mut edges: BTreeMap<FeatureData, BTreeSet<FeatureData>> = BTreeMap::new();
    let mut max_step = 0usize;
    let mut sources_in_edges: Vec<u16> = Vec::new();

    for &source in feature_sources {
        let features_for_step = features_of(source);
        max_step = max_step.max(features_for_step.len());
        let mut feature_list: Vec<FeatureData> = Vec::new();
        for (step, set) in features_for_step.iter().enumerate() {
            for &feature in set {
                let index = *feature_index.entry(feature).or_insert_with(|| {
                    let index = next_feature_index;
                    next_feature_index += 1;
                    placed_of_local.push(feature);
                    index
                });
                feature_list.push((step as i32, index));
            }
        }
        if !feature_list.is_empty() {
            sources_in_edges.push(source);
        }
        for i in 0..feature_list.len() {
            let entry = edges.entry(feature_list[i]).or_default();
            if i + 1 < feature_list.len() {
                entry.insert(feature_list[i + 1]);
            }
        }
    }

    let mut discovered: BTreeSet<FeatureData> = BTreeSet::new();
    let mut currently_visiting: BTreeSet<FeatureData> = BTreeSet::new();
    let mut sorted_features: Vec<FeatureData> = Vec::new();

    for &feature in edges.keys() {
        if !currently_visiting.is_empty() {
            return Err(sources_in_edges);
        }
        if !discovered.contains(&feature)
            && depth_first_search(
                &edges,
                &mut discovered,
                &mut currently_visiting,
                &mut sorted_features,
                feature,
            )
        {
            return Err(sources_in_edges);
        }
    }

    sorted_features.reverse();
    let mut features: Vec<Vec<u32>> = Vec::with_capacity(max_step);
    for step in 0..max_step as i32 {
        features.push(
            sorted_features
                .iter()
                .filter(|(feature_step, _)| *feature_step == step)
                .map(|(_, local)| placed_of_local[*local as usize])
                .collect(),
        );
    }
    Ok(features)
}

/// `Graph.depthFirstSearch` (`Graph`) — post-order visit, children
/// in `TreeSet` (ascending key) order; returns `true` when a cycle closes.
fn depth_first_search(
    edges: &BTreeMap<FeatureData, BTreeSet<FeatureData>>,
    discovered: &mut BTreeSet<FeatureData>,
    currently_visiting: &mut BTreeSet<FeatureData>,
    sorted: &mut Vec<FeatureData>,
    root: FeatureData,
) -> bool {
    let mut stack: Vec<(FeatureData, bool)> = vec![(root, false)];
    while let Some((node, expanded)) = stack.pop() {
        if expanded {
            discovered.insert(node);
            currently_visiting.remove(&node);
            sorted.push(node);
            continue;
        }
        if currently_visiting.contains(&node) {
            return true;
        }
        if discovered.contains(&node) {
            continue;
        }
        currently_visiting.insert(node);
        stack.push((node, true));
        if let Some(children) = edges.get(&node) {
            // Push in reverse so the first child (ascending key) expands first.
            for child in children.iter().rev() {
                stack.push((*child, false));
            }
        }
    }
    false
}

/// The `tryReducingError` branch (`FeatureSorter`): peel sources
/// until the remaining ones still cycle; that set lands in the message.
fn reduce_sources(
    feature_sources: &[u16],
    features_of: &impl Fn(u16) -> Vec<Vec<u32>>,
    involved: &[u16],
) -> Vec<u16> {
    let _ = involved;
    let mut reduced: Vec<u16> = feature_sources.to_vec();
    let mut last_size;
    loop {
        last_size = reduced.len();
        let mut i = 0;
        while i < reduced.len() {
            let removed = reduced.remove(i);
            if try_build(&reduced, features_of).is_ok() {
                reduced.insert(i, removed);
                i += 1;
            }
        }
        if last_size == reduced.len() {
            break;
        }
    }
    reduced
}
