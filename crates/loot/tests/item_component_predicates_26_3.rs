//! Item component predicates with fields (26.3 `core/component/predicates/* Java`), matched
//! through `ItemPredicate.test` (`ItemPredicate`). Each case parses its JSON with the
//! vanilla codec field names and checks one field's behaviour against the class's `matches`.

use mc_data::item::Item;
use mc_loot::{item_predicate_matches, parse_item_predicate, LootContext};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{
    ArmorTrim, AttributeModifierEntry, AttributeDisplay, DataComponent, DataComponentPatch, Filterable, FireworkExplosion,
    Fireworks, ItemStack, ItemStackTemplate, RegistryHolder, WritableBookContent, WrittenBookContent,
};
use mc_protocol::text::Text;
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::{json, Value};

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: DataComponentPatch::default() }
}

fn with(mut s: ItemStack, name: &str, c: DataComponent) -> ItemStack {
    s.patch.set_named(name, c);
    s
}

/// `ItemPredicate.test` on `stack` with the predicate `json` (an `ItemPredicate` object).
fn matches(json: Value, stack: &ItemStack) -> bool {
    let pred = parse_item_predicate(&json).unwrap_or_else(|e| panic!("parse {json}: {e:?}"));
    let mut rng = StdRng::seed_from_u64(7);
    item_predicate_matches(&LootContext::default(), &pred, stack, &mut rng)
}

fn parses_err(json: Value) -> bool {
    parse_item_predicate(&json).is_err()
}

fn partial(key: &str, value: Value) -> Value {
    json!({ "predicates": { key: value } })
}

#[test]
fn damage_bounds_durability_against_max_damage_and_damage_against_damage() {
    // Diamond sword max damage 1561 (the item default); damage 10 leaves durability 1551.
    let sword = with(stack("minecraft:diamond_sword", 1), "damage", DataComponent::Int(10));
    assert!(matches(partial("minecraft:damage", json!({"damage": {"min": 5}})), &sword));
    assert!(!matches(partial("minecraft:damage", json!({"damage": {"min": 11}})), &sword));
    assert!(matches(partial("minecraft:damage", json!({"durability": {"min": 1551}})), &sword));
    assert!(!matches(partial("minecraft:damage", json!({"durability": {"max": 1550}})), &sword));
    // No `damage` component fails (`DamagePredicate.matches`).
    // Diamond swords carry `damage: 0` as an item default (items.json), so the no-component case uses a stone.
    assert!(!matches(partial("minecraft:damage", json!({})), &stack("minecraft:stone", 1)));
}

#[test]
fn custom_data_is_a_subset_match_over_the_compound() {
    let mut c = Compound::new();
    // JSON integers convert to byte tags (`json_number_to_nbt`), as `/give` writes `1b`.
    c.insert("a", Tag::Byte(1));
    c.insert("b", Tag::Byte(2));
    let s = with(stack("minecraft:stick", 1), "custom_data", DataComponent::Nbt(Tag::Compound(c)));
    assert!(matches(partial("minecraft:custom_data", json!({"a": 1})), &s));
    assert!(!matches(partial("minecraft:custom_data", json!({"a": 2})), &s));
    // An absent component reads as `CustomData.EMPTY`: only the empty compound matches.
    assert!(matches(partial("minecraft:custom_data", json!({})), &stack("minecraft:stick", 1)));
    assert!(!matches(partial("minecraft:custom_data", json!({"a": 1})), &stack("minecraft:stick", 1)));
}

#[test]
fn container_contains_and_counts_over_non_empty_items() {
    let slots = vec![
        Some(ItemStackTemplate { item: Item::from_name("minecraft:gold_ingot").unwrap().0 as i32, count: 3, patch: Default::default() }),
        None,
        Some(ItemStackTemplate { item: Item::from_name("minecraft:stone").unwrap().0 as i32, count: 5, patch: Default::default() }),
    ];
    let chest = with(stack("minecraft:chest", 1), "container", DataComponent::ContainerContents(slots));
    assert!(matches(partial("minecraft:container", json!({"items": {"contains": [{"items": "minecraft:stone"}]}})), &chest));
    assert!(!matches(partial("minecraft:container", json!({"items": {"contains": [{"items": "minecraft:dirt"}]}})), &chest));
    // Two non-empty stacks: `size` counts non-empty items only (`nonEmptyItems`).
    assert!(matches(partial("minecraft:container", json!({"items": {"size": {"min": 2, "max": 2}}})), &chest));
    // `count` entries count matching elements (`CollectionCountsPredicate.Entry.test`).
    assert!(matches(
        partial("minecraft:container", json!({"items": {"count": [{"test": {"items": "minecraft:stone"}, "count": {"min": 1, "max": 1}}]}})),
        &chest
    ));
    // Without a container component the predicate fails.
    assert!(!matches(partial("minecraft:container", json!({})), &stack("minecraft:chest", 1)));
}

#[test]
fn bundle_contents_tests_every_stack_inside() {
    let items = vec![
        ItemStackTemplate { item: Item::from_name("minecraft:stone").unwrap().0 as i32, count: 3, patch: Default::default() },
        ItemStackTemplate { item: Item::from_name("minecraft:dirt").unwrap().0 as i32, count: 2, patch: Default::default() },
    ];
    let bundle = with(stack("minecraft:bundle", 1), "bundle_contents", DataComponent::ItemStackTemplates(items));
    assert!(matches(partial("minecraft:bundle_contents", json!({"items": {"contains": [{"items": "minecraft:dirt"}]}})), &bundle));
    assert!(matches(partial("minecraft:bundle_contents", json!({"items": {"size": {"min": 2}}})), &bundle));
    assert!(!matches(partial("minecraft:bundle_contents", json!({"items": {"size": {"min": 3}}})), &bundle));
}

#[test]
fn firework_explosion_checks_shape_twinkle_and_trail() {
    let fe = FireworkExplosion { shape: 1, colors: vec![], fade_colors: vec![], has_trail: true, has_twinkle: false };
    let s = with(stack("minecraft:firework_star", 1), "firework_explosion", DataComponent::FireworkExplosion(fe));
    assert!(matches(partial("minecraft:firework_explosion", json!({"shape": "large_ball", "has_trail": true})), &s));
    assert!(!matches(partial("minecraft:firework_explosion", json!({"shape": "star"})), &s));
    assert!(!matches(partial("minecraft:firework_explosion", json!({"has_twinkle": true})), &s));
}

#[test]
fn fireworks_checks_explosions_and_flight_duration() {
    let f = Fireworks {
        flight_duration: 2,
        explosions: vec![FireworkExplosion { shape: 2, colors: vec![], fade_colors: vec![], has_trail: false, has_twinkle: true }],
    };
    let s = with(stack("minecraft:firework_rocket", 1), "fireworks", DataComponent::Fireworks(f));
    assert!(matches(partial("minecraft:fireworks", json!({"explosions": {"contains": [{"has_twinkle": true}]}, "flight_duration": {"min": 2}})), &s));
    assert!(!matches(partial("minecraft:fireworks", json!({"flight_duration": {"min": 3}})), &s));
}

#[test]
fn writable_book_pages_match_their_raw_text() {
    let book = with(
        stack("minecraft:writable_book", 1),
        "writable_book_content",
        DataComponent::WritableBookContent(WritableBookContent {
            pages: vec![Filterable::raw("hello".to_string()), Filterable::raw("world".to_string())],
        }),
    );
    assert!(matches(partial("minecraft:writable_book_content", json!({"pages": {"contains": ["world"]}})), &book));
    assert!(!matches(partial("minecraft:writable_book_content", json!({"pages": {"contains": ["nope"]}})), &book));
    assert!(matches(partial("minecraft:writable_book_content", json!({"pages": {"size": {"min": 2, "max": 2}}})), &book));
}

#[test]
fn written_book_checks_author_title_generation_resolved_and_pages() {
    let book = with(
        stack("minecraft:written_book", 1),
        "written_book_content",
        DataComponent::WrittenBookContent(WrittenBookContent {
            title: Filterable::raw("Tome".to_string()),
            author: "Ann".to_string(),
            generation: 1,
            pages: vec![Filterable::raw(Text::literal("first"))],
            resolved: true,
        }),
    );
    assert!(matches(partial("minecraft:written_book_content", json!({"author": "Ann", "title": "Tome", "generation": {"max": 1}})), &book));
    assert!(!matches(partial("minecraft:written_book_content", json!({"author": "Bob"})), &book));
    assert!(matches(partial("minecraft:written_book_content", json!({"resolved": true})), &book));
    assert!(!matches(partial("minecraft:written_book_content", json!({"resolved": false})), &book));
    // A page's component JSON: a plain string is a literal text component (`ComponentSerialization`).
    assert!(matches(partial("minecraft:written_book_content", json!({"pages": {"contains": ["first"]}})), &book));
    assert!(!matches(partial("minecraft:written_book_content", json!({"pages": {"contains": ["second"]}})), &book));
}

#[test]
fn trim_matches_the_material_and_pattern_holders() {
    let quartz = mc_data::synced::entry_id("minecraft:trim_material", "minecraft:quartz").expect("quartz") as i32;
    let trim = with(
        stack("minecraft:iron_chestplate", 1),
        "trim",
        DataComponent::ArmorTrim(ArmorTrim { material: RegistryHolder { holder_id: quartz + 1 }, pattern: RegistryHolder { holder_id: 0 }, inline: None }),
    );
    assert!(matches(partial("minecraft:trim", json!({"material": "minecraft:quartz"})), &trim));
    assert!(!matches(partial("minecraft:trim", json!({"material": "minecraft:gold"})), &trim));
}

#[test]
fn attribute_modifiers_check_attribute_id_amount_operation_and_slot() {
    let attack = mc_data::registry::protocol_id("minecraft:attribute", "minecraft:attack_damage").expect("attack_damage");
    let entry = AttributeModifierEntry {
        attribute: attack,
        modifier_id: "minecraft:weapon".parse().expect("id"),
        amount: 6.0,
        operation: 0,
        slot: mc_protocol::item::EquipmentSlotGroup::MainHand,
        display: AttributeDisplay::Default,
    };
    let s = with(stack("minecraft:iron_sword", 1), "attribute_modifiers", DataComponent::AttributeModifiers(vec![entry]));
    assert!(matches(
        partial("minecraft:attribute_modifiers", json!({"modifiers": {"contains": [{"attribute": "minecraft:attack_damage", "amount": {"min": 6}, "operation": "add_value", "slot": "mainhand", "id": "minecraft:weapon"}]}})),
        &s
    ));
    assert!(!matches(partial("minecraft:attribute_modifiers", json!({"modifiers": {"contains": [{"slot": "offhand"}]}})), &s));
    assert!(!matches(partial("minecraft:attribute_modifiers", json!({"modifiers": {"contains": [{"operation": "add_multiplied_base"}]}})), &s));
}

#[test]
fn potion_contents_matches_the_potion_id_without_effects() {
    let potion = mc_data::registry::protocol_id("minecraft:potion", "minecraft:healing").expect("healing");
    let s = with(
        stack("minecraft:potion", 1),
        "potion_contents",
        DataComponent::PotionContents(mc_protocol::item::PotionContents {
            potion: Some(potion),
            custom_color: None,
            custom_effects: vec![],
            custom_name: None,
        }),
    );
    assert!(matches(partial("minecraft:potion_contents", json!({"potions": "minecraft:healing"})), &s));
    assert!(!matches(partial("minecraft:potion_contents", json!({"potions": "minecraft:swiftness"})), &s));
    // The `effects` predicate needs the potion effect table, which the port does not embed: a refused parse.
    assert!(parses_err(partial("minecraft:potion_contents", json!({"effects": {"minecraft:speed": {}}}))));
}

#[test]
fn jukebox_playable_matches_the_song_of_a_disc() {
    let disc = stack("minecraft:music_disc_cat", 1);
    assert!(matches(partial("minecraft:jukebox_playable", json!({})), &disc));
    assert!(matches(partial("minecraft:jukebox_playable", json!({"song": "minecraft:cat"})), &disc));
    assert!(!matches(partial("minecraft:jukebox_playable", json!({"song": "minecraft:13"})), &disc));
    assert!(!matches(partial("minecraft:jukebox_playable", json!({})), &stack("minecraft:stone", 1)));
}

#[test]
fn a_bare_component_name_is_a_presence_check_whatever_its_value() {
    let named = with(stack("minecraft:stick", 1), "custom_name", DataComponent::Component(Box::new(Text::literal("x"))));
    assert!(matches(partial("minecraft:custom_name", json!({})), &named));
    assert!(matches(partial("minecraft:custom_name", json!("ignored")), &named));
    assert!(!matches(partial("minecraft:custom_name", json!({})), &stack("minecraft:stick", 1)));
}

#[test]
fn unknown_predicate_keys_are_parse_errors() {
    assert!(parses_err(partial("minecraft:not_a_component", json!({}))));
    assert!(parses_err(partial("minecraft:damage", json!({"durability": "x"}))));
}

#[test]
fn exact_custom_name_matches_styled_text_compound() {
    let name_json = json!({
        "text": "Golden Cookie",
        "color": "gold",
        "bold": true,
        "italic": false
    });
    let expected = Text::from_nbt(&mc_nbt::json_to_nbt(&name_json)).expect("styled text parses");
    let matching = with(stack("minecraft:cookie", 1), "custom_name", DataComponent::Component(Box::new(expected)));
    let pred = json!({
        "items": "minecraft:cookie",
        "components": { "minecraft:custom_name": name_json }
    });
    assert!(matches(pred.clone(), &matching));

    let unstyled = with(
        stack("minecraft:cookie", 1),
        "custom_name",
        DataComponent::Component(Box::new(Text::literal("Golden Cookie"))),
    );
    assert!(!matches(pred, &unstyled));
}
