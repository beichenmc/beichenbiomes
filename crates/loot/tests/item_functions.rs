//! Behavioural tests for the item-writing loot functions (`model/items.rs`, `eval/items.rs`), each
//! checked against its vanilla `world/level/storage/loot/functions/*Function` run.

use std::collections::HashMap;

use mc_data::item::Item;
use mc_loot::{
    apply_item_modifier, eval_table, parse_item_modifier, parse_table, ItemModifierLookup, LootContext,
    LootFunction,
};
use mc_nbt::Tag;
use mc_protocol::item::{component_id, DataComponent, DataComponentPatch, EquipmentSlotGroup, ItemStack};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

/// The item-modifier registry a `reference` function resolves against.
struct Modifiers(HashMap<String, LootFunction>);

impl ItemModifierLookup for Modifiers {
    fn item_modifier(&self, name: &str) -> Option<&LootFunction> {
        self.0.get(name)
    }
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).unwrap(), count, patch: DataComponentPatch::default() }
}

/// Parse `json` as one item modifier and apply it to `stack`.
fn run(json: Value, stack: ItemStack) -> ItemStack {
    run_with(json, stack, &Modifiers(HashMap::new()))
}

fn run_with(json: Value, stack: ItemStack, items: &Modifiers) -> ItemStack {
    let ctx = LootContext { item_modifiers: Some(items), ..Default::default() };
    run_in(json, stack, &ctx)
}

/// Apply `json` under `ctx`, which carries the registry and the block-entity or entity sources.
fn run_in(json: Value, stack: ItemStack, ctx: &LootContext<'_>) -> ItemStack {
    let f = parse_item_modifier(&json).unwrap_or_else(|e| panic!("parse {json}: {e:?}"));
    let mut rng = StdRng::seed_from_u64(7);
    apply_item_modifier(&f, stack, ctx, None, mc_rules::enchant::registry(), &mut rng)
}

/// The plain text of `stack`'s `custom_name`, if it has one.
fn custom_name(stack: &ItemStack) -> Option<String> {
    match stack.patch.get_named("custom_name") {
        Some(DataComponent::Component(text)) => Some(text.to_plain()),
        _ => None,
    }
}

#[test]
fn copy_name_takes_the_block_entity_or_the_entity_name_for_its_role() {
    let block = mc_protocol::Text::translatable(String::from("block.copy.name"));
    let entity = mc_protocol::Text::translatable(String::from("entity.copy.name"));
    let from_block = |name: &str| {
        (name == "minecraft:custom_name").then(|| DataComponent::Component(Box::new(block.clone())))
    };
    let from_entity = |role: mc_loot::EntityRole, name: &str| {
        (role == mc_loot::EntityRole::This && name == "minecraft:custom_name")
            .then(|| DataComponent::Component(Box::new(entity.clone())))
    };
    let ctx = LootContext {
        block_entity_components: Some(&from_block),
        entity_components: Some(&from_entity),
        ..Default::default()
    };
    let named = |source: &str| {
        run_in(json!({"function":"minecraft:copy_name","source":source}), stack("minecraft:stone", 1), &ctx)
    };
    assert_eq!(custom_name(&named("block_entity")), Some(block.to_plain()));
    assert_eq!(custom_name(&named("this")), Some(entity.to_plain()));
    // The caller supplies no killer name, so the killer source keeps the stack unnamed.
    assert_eq!(custom_name(&named("killer")), None);
    // `NameSource` has no direct killer.
    assert!(parse_item_modifier(&json!({"function":"minecraft:copy_name","source":"direct_killer"})).is_err());
}

#[test]
fn fill_player_head_leaves_other_items_and_unanswered_entities_alone() {
    let no_profile = |_role: mc_loot::EntityRole, _name: &str| -> Option<DataComponent> { None };
    let ctx = LootContext { entity_components: Some(&no_profile), ..Default::default() };
    let head = run_in(
        json!({"function":"minecraft:fill_player_head","entity":"this"}),
        stack("minecraft:player_head", 1),
        &ctx,
    );
    assert!(head.patch.get_named("profile").is_none());
    let stone = run_in(
        json!({"function":"minecraft:fill_player_head","entity":"this"}),
        stack("minecraft:stone", 1),
        &ctx,
    );
    assert!(stone.patch.get_named("profile").is_none());
    assert!(parse_item_modifier(&json!({"function":"minecraft:fill_player_head","entity":"nobody"})).is_err());
}

#[test]
fn set_item_keeps_the_count_and_components() {
    let out = run(json!({"function":"minecraft:set_item","item":"minecraft:diamond"}), stack("minecraft:stone", 3));
    assert_eq!(out.item, Item::from_name("minecraft:diamond").unwrap());
    assert_eq!(out.count, 3);
}

#[test]
fn set_custom_data_deep_merges_the_tag_and_empty_results_leave_no_component() {
    let s = run(json!({"function":"minecraft:set_custom_data","tag":"{a:1b,n:{x:1}}"}), stack("minecraft:stone", 1));
    let s = run(json!({"function":"minecraft:set_custom_data","tag":"{b:2s,n:{y:3}}"}), s);
    let Some(DataComponent::Nbt(Tag::Compound(c))) = s.patch.get_named("custom_data") else {
        panic!("no custom_data: {:?}", s.patch.get_named("custom_data"));
    };
    assert!(matches!(c.get("a"), Some(Tag::Byte(1))));
    assert!(matches!(c.get("b"), Some(Tag::Short(2))));
    let Some(Tag::Compound(n)) = c.get("n") else { panic!("n is not a compound") };
    assert!(matches!(n.get("x"), Some(Tag::Int(1))), "compound values merge, keeping x");
    assert!(matches!(n.get("y"), Some(Tag::Int(3))));

    // `CustomData` `update`: an empty merged tag removes the component.
    let empty = run(json!({"function":"minecraft:set_custom_data","tag":"{}"}), stack("minecraft:stone", 1));
    assert!(empty.patch.get_named("custom_data").is_none());
}

#[test]
fn set_custom_model_data_combines_each_list_by_its_operation() {
    let s = run(
        json!({"function":"minecraft:set_custom_model_data",
            "floats":{"values":[1.5],"mode":"replace_all"},
            "flags":{"values":[true],"mode":"append"},
            "strings":{"values":["a","b"],"mode":"insert","offset":0},
            "colors":{"values":["#ff0000"],"mode":"append"}}),
        stack("minecraft:stone", 1),
    );
    let s = run(
        json!({"function":"minecraft:set_custom_model_data",
            "floats":{"values":[2.0],"mode":"append"},
            "strings":{"values":["c"],"mode":"append"}}),
        s,
    );
    let Some(DataComponent::CustomModelData(c)) = s.patch.get_named("custom_model_data") else {
        panic!("no custom_model_data");
    };
    assert_eq!(c.floats, vec![1.5, 2.0]);
    assert_eq!(c.flags, vec![true]);
    assert_eq!(c.strings, vec!["a", "b", "c"]);
    assert_eq!(c.colors, vec![0xff0000]);
}

#[test]
fn toggle_tooltips_hides_and_shows_a_component_line() {
    let id = component_id("minecraft:enchantments").unwrap();
    let hidden = |s: &ItemStack| match s.patch.get_named("tooltip_display") {
        Some(DataComponent::TooltipDisplay { hidden_components, .. }) => hidden_components.contains(&id),
        _ => false,
    };
    let s = run(
        json!({"function":"minecraft:toggle_tooltips","toggles":{"minecraft:enchantments":false}}),
        stack("minecraft:stone", 1),
    );
    assert!(hidden(&s));
    let s = run(
        json!({"function":"minecraft:toggle_tooltips","toggles":{"minecraft:enchantments":true}}),
        s,
    );
    assert!(!hidden(&s));
}

#[test]
fn discard_empties_the_stack() {
    assert!(run(json!({"function":"minecraft:discard"}), stack("minecraft:stone", 3)).is_empty());
}

#[test]
fn set_book_cover_sets_title_author_and_generation_and_rejects_bad_generations() {
    let s = run(
        json!({"function":"minecraft:set_book_cover","title":{"raw":"T","filtered":"F"},"author":"A","generation":2}),
        stack("minecraft:written_book", 1),
    );
    let Some(DataComponent::WrittenBookContent(b)) = s.patch.get_named("written_book_content") else {
        panic!("no written_book_content");
    };
    assert_eq!(b.title.raw, "T");
    assert_eq!(b.title.filtered.as_deref(), Some("F"));
    assert_eq!(b.author, "A");
    assert_eq!(b.generation, 2);
    // `SetBookCoverFunction` codec: generation is an int range 0..=3.
    assert!(parse_item_modifier(&json!({"function":"minecraft:set_book_cover","generation":4})).is_err());
}

#[test]
fn writable_book_pages_follow_the_list_operations() {
    let s = run(
        json!({"function":"minecraft:sequence","functions":[
            {"function":"minecraft:set_writable_book_pages","pages":["a","b","c"],"mode":"replace_all"},
            {"function":"minecraft:set_writable_book_pages","pages":["x"],"mode":"insert","offset":1},
            {"function":"minecraft:set_writable_book_pages","pages":["y"],"mode":"replace_section","offset":0,"size":2},
            {"function":"minecraft:set_writable_book_pages","pages":["z"],"mode":"append"}
        ]}),
        stack("minecraft:writable_book", 1),
    );
    let Some(DataComponent::WritableBookContent(b)) = s.patch.get_named("writable_book_content") else {
        panic!("no writable_book_content");
    };
    let raw: Vec<&str> = b.pages.iter().map(|p| p.raw.as_str()).collect();
    // [a,b,c] -> insert x at 1 -> [a,x,b,c] -> replace 2 from 0 with y -> [y,b,c] -> append z.
    assert_eq!(raw, vec!["y", "b", "c", "z"]);
}

#[test]
fn writable_book_pages_refuse_to_grow_past_one_hundred() {
    let full: Vec<String> = (0..100).map(|i| format!("p{i}")).collect();
    let s = run(
        json!({"function":"minecraft:set_writable_book_pages","pages":full,"mode":"replace_all"}),
        stack("minecraft:writable_book", 1),
    );
    let s = run(
        json!({"function":"minecraft:set_writable_book_pages","pages":["extra"],"mode":"append"}),
        s,
    );
    let Some(DataComponent::WritableBookContent(b)) = s.patch.get_named("writable_book_content") else {
        panic!("no writable_book_content");
    };
    // `ListOperation`: an overflowing append keeps the original list.
    assert_eq!(b.pages.len(), 100);
}

#[test]
fn set_lore_replaces_a_section_of_the_lines() {
    let s = run(
        json!({"function":"minecraft:sequence","functions":[
            {"function":"minecraft:set_lore","lore":["x","y","z"],"mode":"replace_all"},
            {"function":"minecraft:set_lore","lore":["q"],"mode":"replace_section","offset":1,"size":1}
        ]}),
        stack("minecraft:stone", 1),
    );
    let Some(DataComponent::Lore(lines)) = s.patch.get_named("lore") else { panic!("no lore") };
    let plain: Vec<String> = lines.iter().map(|l| l.to_plain()).collect();
    assert_eq!(plain, vec!["x", "q", "z"]);
}

#[test]
fn set_attributes_adds_modifiers_and_replace_false_keeps_the_existing_ones() {
    let attr = json!({"id":"test:bonus","attribute":"minecraft:max_health","operation":"add_value","amount":2.0,"slot":"mainhand"});
    let s = run(json!({"function":"minecraft:set_attributes","modifiers":[attr.clone()]}), stack("minecraft:stone", 1));
    let s = run(
        json!({"function":"minecraft:set_attributes","replace":false,"modifiers":[attr]}),
        s,
    );
    let Some(DataComponent::AttributeModifiers(list)) = s.patch.get_named("attribute_modifiers") else {
        panic!("no attribute_modifiers");
    };
    assert_eq!(list.len(), 2, "replace:false appends to the existing modifiers");
    let first = &list[0];
    assert_eq!(first.attribute, mc_data::registry::protocol_id("minecraft:attribute", "minecraft:max_health").unwrap());
    assert_eq!(first.modifier_id.namespace, "test");
    assert_eq!(first.modifier_id.path, "bonus");
    assert_eq!(first.amount, 2.0);
    assert_eq!(first.operation, 0);
    assert_eq!(first.slot, EquipmentSlotGroup::MainHand);
}

#[test]
fn set_fireworks_and_firework_explosion_write_their_fields() {
    let s = run(
        json!({"function":"minecraft:set_fireworks","flight_duration":2,
            "explosions":{"values":[{"shape":"star","colors":[16711680],"has_trail":true}],"mode":"append"}}),
        stack("minecraft:firework_rocket", 1),
    );
    let Some(DataComponent::Fireworks(f)) = s.patch.get_named("fireworks") else { panic!("no fireworks") };
    assert_eq!(f.flight_duration, 2);
    assert_eq!(f.explosions.len(), 1);
    assert_eq!(f.explosions[0].shape, 2, "star is shape 2 (FireworkExplosion.Shape)");
    assert_eq!(f.explosions[0].colors, vec![16711680]);
    assert!(f.explosions[0].has_trail && !f.explosions[0].has_twinkle);

    let s = run(
        json!({"function":"minecraft:set_firework_explosion","shape":"burst","twinkle":true}),
        stack("minecraft:firework_star", 1),
    );
    let Some(DataComponent::FireworkExplosion(e)) = s.patch.get_named("firework_explosion") else {
        panic!("no firework_explosion");
    };
    assert_eq!(e.shape, 4, "burst is shape 4");
    assert!(e.has_twinkle && !e.has_trail && e.colors.is_empty());
}

#[test]
fn set_banner_pattern_appends_or_replaces_the_layers() {
    let pattern = i32::from(mc_data::synced::entry_id("minecraft:banner_pattern", "minecraft:stripe_top").unwrap());
    let layer = json!({"pattern":"minecraft:stripe_top","color":"red"});
    let s = run(
        json!({"function":"minecraft:set_banner_pattern","patterns":[layer.clone()],"append":false}),
        stack("minecraft:white_banner", 1),
    );
    let s = run(json!({"function":"minecraft:set_banner_pattern","patterns":[layer.clone()],"append":true}), s);
    let Some(DataComponent::BannerPatterns(layers)) = s.patch.get_named("banner_patterns") else {
        panic!("no banner_patterns");
    };
    // "red" is dye 14 (`DyeColor` enum order).
    assert_eq!(layers, &vec![(pattern, 14), (pattern, 14)]);
    // `append: true` is required by the codec.
    assert!(parse_item_modifier(&json!({"function":"minecraft:set_banner_pattern","patterns":[layer]})).is_err());
}

#[test]
fn set_random_dyes_mixes_colors_only_when_rolls_are_positive() {
    let s = run(
        json!({"function":"minecraft:set_random_dyes","number_of_dyes":3}),
        stack("minecraft:leather_helmet", 1),
    );
    assert!(matches!(s.patch.get_named("dyed_color"), Some(DataComponent::DyedColor(_))));
    let none = run(
        json!({"function":"minecraft:set_random_dyes","number_of_dyes":0}),
        stack("minecraft:leather_helmet", 1),
    );
    assert!(none.patch.get_named("dyed_color").is_none());
}

#[test]
fn set_random_potion_picks_from_the_options_and_keeps_other_fields() {
    let s = run(
        json!({"function":"minecraft:set_random_potion","options":["minecraft:swiftness"]}),
        stack("minecraft:potion", 1),
    );
    let Some(DataComponent::PotionContents(p)) = s.patch.get_named("potion_contents") else {
        panic!("no potion_contents");
    };
    assert_eq!(p.potion, mc_data::registry::protocol_id("minecraft:potion", "minecraft:swiftness"));
}

#[test]
fn filtered_applies_on_pass_or_on_fail_by_the_item_filter() {
    let f = json!({"function":"minecraft:filtered","item_filter":{"items":"minecraft:stone"},
        "on_pass":{"function":"minecraft:set_count","count":5},
        "on_fail":{"function":"minecraft:discard"}});
    assert_eq!(run(f.clone(), stack("minecraft:stone", 1)).count, 5);
    assert!(run(f, stack("minecraft:diamond", 1)).is_empty());
    // No `on_fail`: a non-matching stack passes through unchanged.
    let pass_only = json!({"function":"minecraft:filtered","item_filter":{"items":"minecraft:stone"},
        "on_pass":{"function":"minecraft:set_count","count":5}});
    assert_eq!(run(pass_only, stack("minecraft:diamond", 1)).count, 1);
}

#[test]
fn sequence_runs_its_functions_in_order() {
    let s = run(
        json!({"function":"minecraft:sequence","functions":[
            {"function":"minecraft:set_count","count":5},
            {"function":"minecraft:set_item","item":"minecraft:diamond"}]}),
        stack("minecraft:stone", 1),
    );
    assert_eq!(s.count, 5);
    assert_eq!(s.item, Item::from_name("minecraft:diamond").unwrap());
}

#[test]
fn reference_runs_the_named_item_modifier_and_guards_loops() {
    let mut map = HashMap::new();
    map.insert(
        "minecraft:five".to_owned(),
        parse_item_modifier(&json!({"function":"minecraft:set_count","count":5})).unwrap(),
    );
    // Refers to itself: the inner reference is a loop, so it keeps the stack; the outer set_count runs.
    map.insert(
        "minecraft:loop".to_owned(),
        parse_item_modifier(&json!({"function":"minecraft:sequence","functions":[
            {"function":"minecraft:reference","name":"minecraft:loop"},
            {"function":"minecraft:set_count","count":4}]}))
        .unwrap(),
    );
    let items = Modifiers(map);
    let reference = |name: &str| json!({"function":"minecraft:reference","name":name});
    assert_eq!(run_with(reference("minecraft:five"), stack("minecraft:stone", 1), &items).count, 5);
    assert_eq!(run_with(reference("minecraft:nope"), stack("minecraft:stone", 1), &items).count, 1);
    assert_eq!(run_with(reference("minecraft:loop"), stack("minecraft:stone", 1), &items).count, 4);
}

#[test]
fn set_loot_table_sets_the_persistent_container_loot_component() {
    let s = run(
        json!({"function":"minecraft:set_loot_table","name":"minecraft:chests/simple_dungeon","seed":42,"type":"minecraft:chest"}),
        stack("minecraft:chest", 1),
    );
    match s.patch.get_named("container_loot") {
        Some(DataComponent::ContainerLoot { loot_table, seed }) => {
            assert_eq!(loot_table.namespace, "minecraft");
            assert_eq!(loot_table.path, "chests/simple_dungeon");
            assert_eq!(*seed, 42);
        }
        other => panic!("no container_loot: {other:?}"),
    }
    // `SeededContainerLoot` is persistent-only: it never reaches the wire.
    let component = DataComponent::ContainerLoot { loot_table: mc_protocol::Identifier::new("minecraft", "x"), seed: 0 };
    assert!(!component.is_network_synced());
    // The seed defaults to 0; the container's block entity type must exist.
    let default_seed = run(
        json!({"function":"minecraft:set_loot_table","name":"minecraft:chests/x","type":"minecraft:chest"}),
        stack("minecraft:chest", 1),
    );
    assert!(matches!(default_seed.patch.get_named("container_loot"), Some(DataComponent::ContainerLoot { seed: 0, .. })));
    assert!(parse_item_modifier(
        &json!({"function":"minecraft:set_loot_table","name":"minecraft:x","type":"minecraft:not_a_block_entity"})
    )
    .is_err());
}

#[test]
fn copy_custom_data_copies_matches_by_each_strategy_and_keeps_the_stack_without_a_source() {
    let save = mc_nbt::snbt::parse_compound("{name:\"Rex\",stats:{hp:20,mp:5}}").expect("snbt");
    let from_entity = move |role: mc_loot::EntityRole, name: &str| {
        (role == mc_loot::EntityRole::This && name == mc_loot::ENTITY_SAVE_NBT)
            .then(|| DataComponent::Nbt(Tag::Compound(save.clone())))
    };
    let ctx = LootContext { entity_components: Some(&from_entity), ..Default::default() };
    let s = run_in(
        json!({"function":"minecraft:copy_custom_data","source":"this","ops":[
            {"source":"name","target":"copied.name","op":"replace"},
            {"source":"stats","target":"copied.stats","op":"merge"},
            {"source":"stats.hp","target":"copied.hp","op":"append"}]}),
        stack("minecraft:stone", 1),
        &ctx,
    );
    let Some(DataComponent::Nbt(Tag::Compound(data))) = s.patch.get_named("custom_data") else {
        panic!("no custom_data: {:?}", s.patch.get_named("custom_data"));
    };
    let Some(Tag::Compound(copied)) = data.get("copied") else { panic!("no copied compound") };
    assert!(matches!(copied.get("name"), Some(Tag::String(n)) if n == "Rex"));
    let Some(Tag::Compound(stats)) = copied.get("stats") else { panic!("no copied.stats") };
    assert!(matches!(stats.get("hp"), Some(Tag::Int(20))));
    assert!(matches!(stats.get("mp"), Some(Tag::Int(5))));
    assert!(matches!(copied.get("hp"), Some(Tag::List(l)) if l.0.len() == 1 && matches!(l.0[0], Tag::Int(20))));

    // No source (no context entity): the stack is returned as it was.
    let none = LootContext::default();
    let untouched = run_in(
        json!({"function":"minecraft:copy_custom_data","source":"this","ops":[{"source":"name","target":"x","op":"replace"}]}),
        stack("minecraft:stone", 1),
        &none,
    );
    assert!(untouched.patch.get_named("custom_data").is_none());
}

/// `SetContainerContents.run` (`SetContainerContents`): the entries expand and their
/// stacks become the `container` component, dense up to the last non-empty slot
/// (`ItemContainerContents.fromItems`).
#[test]
fn set_contents_fills_the_container_component() {
    let out = run(
        json!({
            "function": "minecraft:set_contents",
            "component": "minecraft:container",
            "entries": [
                {"type": "minecraft:item", "name": "minecraft:stone", "functions": [{"function": "minecraft:set_count", "count": 3}]},
                {"type": "minecraft:item", "name": "minecraft:dirt"}
            ]
        }),
        stack("minecraft:chest", 1),
    );
    let Some(DataComponent::ContainerContents(slots)) = out.patch.get_named("container") else {
        panic!("no container component: {:?}", out.patch);
    };
    assert_eq!(slots.len(), 2);
    let first = slots[0].as_ref().expect("slot 0");
    assert_eq!(first.item, Item::from_name("minecraft:stone").unwrap().0 as i32);
    assert_eq!(first.count, 3);
    assert_eq!(slots[1].as_ref().expect("slot 1").count, 1);
}

/// `SetContainerContents` on an empty stack returns it untouched
/// (`if (itemStack.isEmpty()) return itemStack`).
#[test]
fn set_contents_keeps_an_empty_stack() {
    let out = run(
        json!({
            "function": "minecraft:set_contents",
            "component": "minecraft:container",
            "entries": [{"type": "minecraft:item", "name": "minecraft:stone"}]
        }),
        ItemStack { item: Item::from_name("minecraft:chest").unwrap(), count: 0, patch: DataComponentPatch::default() },
    );
    assert!(out.patch.get_named("container").is_none());
}

/// `ContainerComponentManipulators.CODEC` rejects a component with no manipulator:
/// `"No items in component"` (`ContainerComponentManipulators`).
#[test]
fn set_contents_rejects_a_non_container_component() {
    let e = parse_item_modifier(&json!({
        "function": "minecraft:set_contents",
        "component": "minecraft:max_damage",
        "entries": []
    }))
    .unwrap_err();
    assert!(format!("{e:?}").contains("no items in component"), "{e:?}");
}

/// `ModifyContainerContents` `run`: every non-empty stack goes through the modifier and
/// keeps at most its own max stack size.
#[test]
fn modify_contents_runs_the_modifier_on_each_stack() {
    let mut source = stack("minecraft:chest", 1);
    source.patch.set_named(
        "container",
        DataComponent::ContainerContents(vec![
            Some(mc_protocol::item::ItemStackTemplate {
                item: Item::from_name("minecraft:stone").unwrap().0 as i32,
                count: 2,
                patch: DataComponentPatch::default(),
            }),
            None,
        ]),
    );
    let out = run(
        json!({
            "function": "minecraft:modify_contents",
            "component": "minecraft:container",
            "modifier": {"function": "minecraft:set_count", "count": 5}
        }),
        source,
    );
    let Some(DataComponent::ContainerContents(slots)) = out.patch.get_named("container") else {
        panic!("no container component");
    };
    assert_eq!(slots[0].as_ref().expect("slot 0").count, 5);
    // The `None` hole stays a hole: `getContents` maps it to `ItemStack.EMPTY`, which the
    // `nonEmptyModifier` returns unchanged, and `fromItems` drops the trailing hole.
    assert_eq!(slots.len(), 1);
}

/// `charged_projectiles` takes the non-empty stacks only (`ChargedProjectiles` `ofNonEmpty`).
#[test]
fn set_contents_charged_projectiles_skips_empties() {
    let out = run(
        json!({
            "function": "minecraft:set_contents",
            "component": "minecraft:charged_projectiles",
            "entries": [{"type": "minecraft:item", "name": "minecraft:arrow", "functions": [{"function": "minecraft:set_count", "count": 2}]}]
        }),
        stack("minecraft:crossbow", 1),
    );
    let Some(DataComponent::ItemStackTemplates(v)) = out.patch.get_named("charged_projectiles") else {
        panic!("no charged_projectiles");
    };
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].count, 2);
}

/// The bundle manipulator goes through the host hook (the weight model lives above this crate);
/// with no hook the stack is unchanged (`ContainerComponentManipulators`).
#[test]
fn set_contents_bundle_needs_the_host_hook() {
    let json = json!({
        "function": "minecraft:set_contents",
        "component": "minecraft:bundle_contents",
        "entries": [{"type": "minecraft:item", "name": "minecraft:stone"}]
    });
    let bare = run(json.clone(), stack("minecraft:bundle", 1));
    assert!(bare.patch.get_named("bundle_contents").is_none(), "no hook leaves the stack alone");

    let hook = |stack: &ItemStack, items: &[ItemStack]| {
        let mut out = stack.clone();
        if let Some(first) = items.first() {
            out.patch.set_named(
                "bundle_contents",
                DataComponent::ItemStackTemplates(vec![mc_protocol::item::ItemStackTemplate {
                    item: first.item.0 as i32,
                    count: first.count,
                    patch: first.patch.clone(),
                }]),
            );
        }
        out
    };
    let ctx = LootContext { bundle_set_contents: Some(&hook), ..Default::default() };
    let out = run_in(json, stack("minecraft:bundle", 1), &ctx);
    let Some(DataComponent::ItemStackTemplates(v)) = out.patch.get_named("bundle_contents") else {
        panic!("hook did not write bundle_contents");
    };
    assert_eq!(v.len(), 1);
}

/// `ItemEnchantments.Mutable.upgrade` (`ItemEnchantments`) under `ItemStack.enchant`
/// (`ItemStack`): a roll for an enchantment the stack already has keeps the higher
/// level and never adds a second entry for it. Level 5 is the maximum a roll can reach for sharpness,
/// so whatever the roll picks the stack keeps exactly one `sharpness 5`.
#[test]
fn enchant_randomly_upgrades_an_existing_enchantment_instead_of_duplicating_it() {
    let sharpness = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness")
        .expect("sharpness is a synced registry entry") as i32;
    let s = run(
        json!({"function":"minecraft:set_enchantments","enchantments":{"minecraft:sharpness":5}}),
        stack("minecraft:diamond_sword", 1),
    );
    let s = run(json!({"function":"minecraft:enchant_randomly","options":"minecraft:sharpness"}), s);
    let Some(DataComponent::Enchantments(list)) = s.patch.get_named("enchantments") else {
        panic!("the sword keeps its enchantments component");
    };
    let sharpness_entries: Vec<i32> = list.iter().filter(|(id, _)| *id == sharpness).map(|(_, lvl)| *lvl).collect();
    assert_eq!(sharpness_entries, vec![5], "one sharpness entry at the higher level: {list:?}");
}

/// `EnchantmentHelper.enchantItem` (`EnchantmentHelper`): a book becomes a fresh
/// enchanted book whether or not the roll picks anything, so a zero-cost roll still converts it,
/// and the converted stack has count 1.
#[test]
fn enchant_with_levels_turns_a_book_into_an_enchanted_book_even_with_no_pick() {
    let s = run(json!({"function":"minecraft:enchant_with_levels","levels":0}), stack("minecraft:book", 3));
    assert_eq!(s.item.name(), "minecraft:enchanted_book");
    assert_eq!(s.count, 1);
}

/// The `additional_trade_cost` an item carries, if any.
fn trade_cost(stack: &ItemStack) -> Option<i32> {
    match stack.patch.get_named("additional_trade_cost") {
        Some(DataComponent::Int(v)) => Some(*v),
        _ => None,
    }
}

/// `enchant_randomly` with `include_additional_cost_component: true`
/// (`EnchantRandomlyFunction`): the component is written only when the context carries
/// `ADDITIONAL_COST_COMPONENT_ALLOWED`, at `2 + random.nextInt(5 + level * 10) + 3 * level` for the
/// rolled level.
#[test]
fn enchant_randomly_writes_the_additional_cost_only_for_a_context_that_allows_it() {
    let sharpness = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness")
        .expect("sharpness is a synced registry entry") as i32;
    let function = || {
        json!({
            "function": "minecraft:enchant_randomly",
            "options": "minecraft:sharpness",
            "include_additional_cost_component": true
        })
    };
    let allowed = LootContext { additional_cost_component_allowed: true, ..Default::default() };
    let s = run_in(function(), stack("minecraft:diamond_sword", 1), &allowed);
    let level = match s.patch.get_named("enchantments") {
        Some(DataComponent::Enchantments(list)) => {
            list.iter().find(|(id, _)| *id == sharpness).map(|(_, l)| *l).expect("the roll enchanted")
        }
        other => panic!("no enchantments component: {other:?}"),
    };
    let cost = trade_cost(&s).expect("the allowed context writes the component");
    // `2 + random.nextInt(5 + level * 10) + 3 * level`: the draw lies in `0..5 + level * 10`.
    let lowest = 2 + 3 * level;
    let highest = lowest + (5 + level * 10) - 1;
    assert!(
        (lowest..=highest).contains(&cost),
        "cost {cost} outside {lowest}..={highest} for level {level}"
    );

    // The param absent (chest/block/entity param sets, `LootContextParamSets`): no write.
    let plain = run_in(function(), stack("minecraft:diamond_sword", 1), &LootContext::default());
    assert_eq!(trade_cost(&plain), None, "a context without the param writes no cost");
    assert!(plain.patch.get_named("enchantments").is_some(), "the enchantment itself still lands");
    // The skipped draw changes nothing else: same seed, same enchantment ( draws after the
    // enchantment lands, so a closed gate never shifts the level roll).
    assert_eq!(plain.patch.get_named("enchantments"), s.patch.get_named("enchantments"));

    // The function's own flag is what asks for the write, so without it a context that
    // allows the component still gets none.
    let unasked = run_in(
        json!({"function":"minecraft:enchant_randomly","options":"minecraft:sharpness"}),
        stack("minecraft:diamond_sword", 1),
        &allowed,
    );
    assert_eq!(trade_cost(&unasked), None, "no flag, no cost");
    assert_eq!(unasked.patch.get_named("enchantments"), s.patch.get_named("enchantments"));
}

/// `enchant_with_levels` with `include_additional_cost_component: true`
/// (`EnchantWithLevelsFunction`): the component holds the rolled level, and both the
/// `enchantmentCost > 0` and `!result.isEmpty()` gates apply on top of the context param.
#[test]
fn enchant_with_levels_writes_the_level_as_the_additional_cost() {
    let allowed = LootContext { additional_cost_component_allowed: true, ..Default::default() };
    let levels = |n: i32, flag: bool| {
        json!({
            "function": "minecraft:enchant_with_levels",
            "levels": n,
            "options": "#minecraft:on_random_loot",
            "include_additional_cost_component": flag
        })
    };
    let s = run_in(levels(30, true), stack("minecraft:book", 1), &allowed);
    assert_eq!(trade_cost(&s), Some(30), "the component is the cost, not the jittered one");
    assert_eq!(s.item.name(), "minecraft:enchanted_book");

    // `enchantmentCost > 0`: a zero-level roll writes nothing, though the book still converts.
    let zero = run_in(levels(0, true), stack("minecraft:book", 3), &allowed);
    assert_eq!(trade_cost(&zero), None);
    assert_eq!(zero.item.name(), "minecraft:enchanted_book");
    assert_eq!(zero.count, 1);

    // `!result.isEmpty()`: an empty stack (`ItemStack.EMPTY`, no `enchantable`) keeps no component.
    let empty = run_in(levels(30, true), stack("minecraft:air", 0), &allowed);
    assert!(empty.is_empty());
    assert_eq!(trade_cost(&empty), None);

    // A context without the param (chest/block/entity sets) never writes it.
    let plain = run_in(levels(30, true), stack("minecraft:book", 1), &LootContext::default());
    assert_eq!(trade_cost(&plain), None);

    // No flag: a context that allows the component still gets none.
    let unasked = run_in(levels(30, false), stack("minecraft:book", 1), &allowed);
    assert_eq!(trade_cost(&unasked), None);
}

/// A chest table's function pipeline runs under `LootContextParamSets.CHEST`
/// (`LootContextParamSets`), which does not list `ADDITIONAL_COST_COMPONENT_ALLOWED`, so
/// even a table element that asks for the component writes none — the same table under a
/// villager-trade-shaped context does write it (`AbstractVillager`).
#[test]
fn a_chest_context_never_gets_the_additional_trade_cost() {
    let table = parse_table(&json!({
        "pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:book",
                "functions": [{
                    "function": "minecraft:enchant_with_levels",
                    "levels": 30,
                    "include_additional_cost_component": true
                }]
            }]
        }]
    }))
    .unwrap();
    // The chest param set only requires `ORIGIN` (`LootContextParamSets`), and
    // `chest_loot::fill_pending` builds its context without this param either.
    let chest = LootContext { origin: Some([0.5, 64.5, 0.5]), ..Default::default() };
    let mut rng = StdRng::seed_from_u64(7);
    let out = eval_table(&table, &chest, &mut rng);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].item.name(), "minecraft:enchanted_book");
    assert_eq!(trade_cost(&out[0]), None, "the chest param set carries no cost flag");

    let trade = LootContext {
        origin: Some([0.5, 64.5, 0.5]),
        additional_cost_component_allowed: true,
        ..Default::default()
    };
    let mut rng = StdRng::seed_from_u64(7);
    let out = eval_table(&table, &trade, &mut rng);
    assert_eq!(out.len(), 1);
    assert_eq!(trade_cost(&out[0]), Some(30), "the same table under the trade param");
}

/// `SetItemDamageFunction.run` (`SetItemDamageFunction`) only touches an `isDamageableItem` stack
/// (`ItemStack`: `max_damage` present, no `unbreakable`): an unbreakable pickaxe keeps its damage, and the
/// same pickaxe without the component is set to half its durability.
#[test]
fn set_damage_skips_an_unbreakable_item() {
    let modifier = json!({"function": "minecraft:set_damage", "damage": 0.5});
    let damage_of = |s: &ItemStack| match s.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    };
    let breakable = run(modifier.clone(), stack("minecraft:iron_pickaxe", 1));
    assert_eq!(damage_of(&breakable), 125, "control: 250 max damage, half remaining");
    let mut unbreakable = stack("minecraft:iron_pickaxe", 1);
    unbreakable.patch.set_named("unbreakable", DataComponent::Unit);
    let out = run(modifier, unbreakable);
    assert_eq!(damage_of(&out), 0, "an unbreakable item is not damageable: set_damage leaves it");
}

#[test]
fn set_components_accepts_styled_custom_name_object() {
    let name_json = json!({
        "text": "Golden Cookie",
        "color": "gold",
        "bold": true,
        "italic": false
    });
    let modifier = json!({
        "function": "minecraft:set_components",
        "components": {
            "minecraft:custom_name": name_json
        }
    });
    let out = run(modifier, stack("minecraft:cookie", 1));
    let expected = mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(&name_json)).expect("styled text parses");
    assert_eq!(out.patch.get_named("custom_name"), Some(&DataComponent::Component(Box::new(expected))));
}

#[test]
fn set_name_and_set_lore_preserve_styling_and_lists() {
    let styled_name = json!({"text": "Relic Blade", "color": "aqua", "bold": true, "italic": false});
    let name_mod = json!({"function": "minecraft:set_name", "name": styled_name});
    let out = run(name_mod, stack("minecraft:iron_sword", 1));
    let expected_name = mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(&styled_name)).unwrap();
    assert_eq!(out.patch.get_named("custom_name"), Some(&DataComponent::Component(Box::new(expected_name))));

    let line1 = json!([{"text": "Line ", "color": "gray"}, {"text": "1", "color": "yellow", "bold": true}]);
    let lore_mod = json!({"function": "minecraft:set_lore", "lore": [line1], "mode": "replace_all"});
    let out = run(lore_mod, stack("minecraft:iron_sword", 1));
    let expected_line = mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(&line1)).unwrap();
    assert_eq!(out.patch.get_named("lore"), Some(&DataComponent::Lore(vec![expected_line])));
}
