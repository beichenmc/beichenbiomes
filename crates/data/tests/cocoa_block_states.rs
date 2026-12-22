//! `minecraft:cocoa` block-state ids and properties against the vanilla 26.3
//! server report (`.vanilla/generated/reports/blocks.json`). A block-state id is
//! the protocol's global palette index: the client maps every placed
//! `cocoa[age,facing]` (jungle `CocoaDecorator`, `CocoaBlock`) back through
//! the same id, so each `(age, facing)` pair must carry the vanilla id and the
//! vanilla property set.

use std::collections::BTreeMap;

use mc_data::block::{state_from_name_and_props, Block, BlockState};
use serde_json::Value;

/// The `minecraft:cocoa` entry of the vanilla report.
struct VanillaCocoa {
    /// Declared values per property, e.g. `age → ["0", "1", "2"]`.
    declared: BTreeMap<String, Vec<String>>,
    /// `(id, properties)` for every state, in report order.
    states: Vec<(u16, BTreeMap<String, String>)>,
    /// The id of the `default: true` state.
    default_id: u16,
}

fn vanilla_cocoa() -> VanillaCocoa {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = [
        root.join(".vanilla/generated/reports/blocks.json"),
        root.join(format!(".vanilla-cache/{}/generated/reports/blocks.json", mc_data::GAME_VERSION)),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .expect("vanilla blocks report missing (run `cargo run -p beichen-vanilla-extract -- extract --accept-eula`)");
    let text = std::fs::read_to_string(&path).expect("read blocks.json");
    let report: Value = serde_json::from_str(&text).expect("blocks.json parses");
    let cocoa = &report["minecraft:cocoa"];

    let declared = cocoa["properties"]
        .as_object()
        .expect("cocoa properties")
        .iter()
        .map(|(name, values)| {
            let values: Vec<String> = values
                .as_array()
                .expect("property values")
                .iter()
                .map(|v| v.as_str().expect("value string").to_string())
                .collect();
            (name.clone(), values)
        })
        .collect();

    let mut states = Vec::new();
    let mut default_id = None;
    for state in cocoa["states"].as_array().expect("cocoa states") {
        let id = state["id"].as_u64().expect("state id") as u16;
        let props = state["properties"]
            .as_object()
            .expect("state properties")
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().expect("value string").to_string()))
            .collect();
        if state["default"].as_bool() == Some(true) {
            default_id = Some(id);
        }
        states.push((id, props));
    }
    VanillaCocoa { declared, states, default_id: default_id.expect("default cocoa state") }
}

/// Every `cocoa[age,facing]` combination has the vanilla id, the vanilla
/// properties, and resolves by its property values to that same id.
#[test]
fn cocoa_states_carry_the_vanilla_ids_and_properties() {
    let vanilla = vanilla_cocoa();
    let block = Block::from_name("minecraft:cocoa").expect("cocoa block");

    // The report lists every combination of the declared values: age 0..=2 × four facings.
    let combinations: usize = vanilla.declared.values().map(Vec::len).product();
    assert_eq!(vanilla.states.len(), combinations, "report lists every combination");
    assert_eq!(block.states().count(), vanilla.states.len(), "palette state count");

    let mut ours: Vec<u16> = block.states().collect();
    let mut theirs: Vec<u16> = vanilla.states.iter().map(|(id, _)| *id).collect();
    ours.sort_unstable();
    theirs.sort_unstable();
    assert_eq!(ours, theirs, "cocoa occupies the vanilla id range");

    for (id, props) in &vanilla.states {
        let state = BlockState::from_id(*id).expect("id in palette");
        assert_eq!(state.block(), block, "id {id} belongs to cocoa");

        let have: BTreeMap<String, String> = state
            .properties()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        assert_eq!(&have, props, "properties of cocoa state {id}");

        let pairs: Vec<(&str, &str)> = props.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(
            state_from_name_and_props("minecraft:cocoa", &pairs),
            Some(state),
            "lookup by {props:?} yields id {id}"
        );
    }

    assert_eq!(
        block.default_state(),
        BlockState::from_id(vanilla.default_id).expect("default id in palette"),
        "default state"
    );
}
