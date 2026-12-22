//! `SlotSources.DIRECT_CODEC` for the two slot sources that take a component or a range
//! (`ContentsSlotSource`, `RangeSlotSource`). Both must parse the
//! vanilla JSON shapes; a `contents` component outside `ContainerComponentManipulators` is
//! rejected with vanilla's `"No items in component"` (`ContainerComponentManipulators`).

use mc_loot::{parse_slot_source, ContainerKind, SlotSource};
use serde_json::json;

#[test]
fn contents_accepts_each_manipulated_component_bare_or_namespaced() {
    for (name, kind) in [
        ("minecraft:container", ContainerKind::Container),
        ("bundle_contents", ContainerKind::BundleContents),
        ("minecraft:charged_projectiles", ContainerKind::ChargedProjectiles),
    ] {
        let v = json!({
            "type": "minecraft:contents",
            "component": name,
            "slot_source": {"type": "minecraft:slot_range", "slots": "container.*"},
        });
        match parse_slot_source(&v) {
            Ok(SlotSource::Contents { component, .. }) => assert_eq!(component, kind, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn contents_rejects_a_component_that_is_not_manipulated() {
    let v = json!({
        "type": "contents",
        "component": "minecraft:chest",
        "slot_source": {"type": "slot_range", "slots": "container.*"},
    });
    assert!(parse_slot_source(&v).is_err());
}

#[test]
fn contents_nests_over_any_slot_source() {
    let v = json!({
        "type": "contents",
        "component": "minecraft:bundle_contents",
        "slot_source": {
            "type": "contents",
            "component": "minecraft:container",
            "slot_source": {"type": "slot_range", "slots": "container.*"},
        },
    });
    assert!(matches!(parse_slot_source(&v), Ok(SlotSource::Contents { .. })));
}

#[test]
fn slot_range_source_defaults_to_the_container_argument() {
    let v = json!({"type": "slot_range", "slots": "container.*"});
    match parse_slot_source(&v) {
        Ok(SlotSource::Range { source, slots }) => {
            assert_eq!(source, "container");
            assert_eq!(slots, "container.*");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn slot_range_accepts_each_vanilla_source_name() {
    // `LootContextArg.createArgCodec` over `EntityTarget` and `BlockEntityTarget` (`LootContext`).
    for name in ["this", "attacker", "direct_attacker", "attacking_player", "target_entity", "interacting_entity", "block_entity", "container"] {
        let v = json!({"type": "slot_range", "source": name, "slots": "container.*"});
        assert!(matches!(parse_slot_source(&v), Ok(SlotSource::Range { .. })), "{name}");
    }
}

#[test]
fn slot_range_rejects_a_source_name_vanilla_does_not_know() {
    // The codec keys are bare names; a namespaced or invented one fails to parse.
    for name in ["minecraft:this", "killer"] {
        let v = json!({"type": "slot_range", "source": name, "slots": "container.*"});
        assert!(parse_slot_source(&v).is_err(), "{name} is not a vanilla slot_range source");
    }
}
