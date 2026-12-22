//! Every persistent data component the typed model carries survives the item
//! NBT codec and the playerdata file, unchanged and lossless. Groups follow
//! `item_components`: A (text, identity, appearance) and B (behaviour and
//! containers). A component is only in this table if it has a `DataComponent`
//! variant and a persistent codec in vanilla 26.3 (`DataComponents`).

use beichen_world::item_components::{component_from_nbt, component_to_nbt, patch_to_nbt};
use beichen_world::items_nbt::{stack_from_nbt, stack_to_nbt};
use beichen_world::playerdata::{put_items, read_player_data, ENDER_SLOTS, INV_SLOTS};
use mc_data::item::Item;
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::{
    component_id, ArmorTrim, AttributeDisplay, AttributeModifierEntry, BeeOccupant, BlocksAttacks, Consumable,
    ConsumeEffect, CustomModelData, DataComponent, DataComponentPatch, EquipmentSlot, EquipmentSlotGroup, Equippable,
    Filterable, Fireworks, FireworkExplosion, GlobalPos, Holder, HolderSet, ItemDamageFunction, ItemStack,
    ItemStackTemplate, JukeboxSong, KineticWeaponComponent, KineticWeaponCondition, LodestoneTracker,
    MapDecorationEntry, PotionContents, Resolvable,
    ResolvableProfile, SignTextContent, SoundEvent, Slot, Tool, ToolRule, TrimMaterialValue, WritableBookContent,
    WrittenBookContent,
};
use mc_protocol::text::Text;
use mc_protocol::Identifier;
use uuid::Uuid;

fn item(name: &str) -> Item {
    Item::from_name(name).unwrap_or_else(|| panic!("unknown item {name}"))
}

fn template(name: &str, count: i32) -> ItemStackTemplate {
    ItemStackTemplate { item: item(name).0 as i32, count, patch: DataComponentPatch::default() }
}

fn id(s: &str) -> Identifier {
    s.parse().unwrap_or_else(|_| panic!("bad identifier {s}"))
}

/// A sound by its vanilla registry name (`SoundEvent::named`).
fn sound(name: &str) -> SoundEvent {
    SoundEvent::named(name)
}

/// One `(component name, value)` per persistent component the model carries.
/// The name is bare (`minecraft:` stripped), as `DataComponentPatch::set_named` takes it.
fn samples() -> Vec<(&'static str, DataComponent)> {
    let mut custom = Compound::new();
    custom.put_str("beichen:item_id", "golden_head");
    let mut entity = Compound::new();
    entity.put_str("CustomName", "Cerdo");
    let mut predicate = Compound::new();
    predicate.put_str("id", "minecraft:stone");

    vec![
        // Group A: text, identity and appearance.
        ("custom_name", DataComponent::Component(Box::new(Text::literal("Nombre")))),
        ("item_name", DataComponent::Component(Box::new(Text::literal("Objeto")))),
        ("lore", DataComponent::Lore(vec![Text::literal("uno"), Text::literal("dos")])),
        ("custom_data", DataComponent::Nbt(Tag::Compound(custom))),
        ("profile", DataComponent::Profile(ResolvableProfile::named("Notch"))),
        ("rarity", DataComponent::Rarity(2)),
        (
            "custom_model_data",
            DataComponent::CustomModelData(CustomModelData {
                floats: vec![1.5],
                flags: vec![true],
                strings: vec!["modelo".to_string()],
                colors: vec![0x00ff00],
            }),
        ),
        (
            "tooltip_display",
            DataComponent::TooltipDisplay {
                split_lines: true,
                hide_tooltip: true,
                hidden_components: vec![component_id("minecraft:damage").expect("damage id")],
            },
        ),
        ("dyed_color", DataComponent::DyedColor(0x336699)),
        ("dye", DataComponent::Dye(4)),
        ("base_color", DataComponent::BaseColor(3)),
        ("map_id", DataComponent::MapId(7)),
        ("banner_patterns", DataComponent::BannerPatterns(vec![(0, 1)])),
        (
            "trim",
            DataComponent::ArmorTrim(ArmorTrim::reference(0, 0)),
        ),
        (
            "pot_decorations",
            DataComponent::PotDecorations([Some(template("minecraft:brick", 1)), None, None, None]),
        ),
        (
            "fireworks",
            DataComponent::Fireworks(Fireworks {
                flight_duration: 2,
                explosions: vec![FireworkExplosion {
                    shape: 2,
                    colors: vec![0xff0000],
                    fade_colors: vec![0x00ff00],
                    has_trail: true,
                    has_twinkle: false,
                }],
            }),
        ),
        (
            "firework_explosion",
            DataComponent::FireworkExplosion(FireworkExplosion {
                shape: 0,
                colors: vec![1],
                fade_colors: vec![],
                has_trail: false,
                has_twinkle: true,
            }),
        ),
        (
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("Libro".to_string()),
                author: "Autor".to_string(),
                generation: 1,
                pages: vec![Filterable::raw(Text::literal("pagina"))],
                resolved: true,
            }),
        ),
        (
            "writable_book_content",
            DataComponent::WritableBookContent(WritableBookContent {
                pages: vec![Filterable::raw("escrito".to_string())],
            }),
        ),
        ("enchantments", DataComponent::Enchantments(vec![(0, 5)])),
        ("stored_enchantments", DataComponent::Enchantments(vec![(0, 2)])),
        ("enchantment_glint_override", DataComponent::Bool(true)),
        ("max_stack_size", DataComponent::Int(16)),
        ("max_damage", DataComponent::Int(250)),
        ("damage", DataComponent::Int(5)),
        ("repair_cost", DataComponent::Int(3)),
        ("ominous_bottle_amplifier", DataComponent::Int(2)),
        ("unbreakable", DataComponent::Unit),
        ("glider", DataComponent::Unit),
        ("minimum_attack_charge", DataComponent::Float(0.5)),
        ("potion_duration_scale", DataComponent::Float(1.5)),
        ("item_model", DataComponent::Identifier(id("beichen:model"))),
        ("tooltip_style", DataComponent::Identifier(id("minecraft:tooltip"))),
        ("note_block_sound", DataComponent::Identifier(id("minecraft:bell"))),
        ("instrument", DataComponent::Instrument(0)),
        // Group B: behaviour and containers.
        (
            "attribute_modifiers",
            DataComponent::AttributeModifiers(vec![AttributeModifierEntry {
                attribute: 0,
                modifier_id: id("minecraft:test_modifier"),
                amount: 3.5,
                operation: 0,
                slot: EquipmentSlotGroup::MainHand,
                display: AttributeDisplay::Default,
            }]),
        ),
        ("food", DataComponent::Food { nutrition: 4, saturation: 2.4, can_always_eat: true }),
        (
            "consumable",
            DataComponent::Consumable(Consumable {
                consume_seconds: 1.6,
                animation: 1,
                sound: sound("minecraft:entity.generic.eat"),
                has_consume_particles: true,
                effects: vec![],
            }),
        ),
        (
            "use_cooldown",
            DataComponent::UseCooldown { seconds: 1.0, cooldown_group: Some(id("minecraft:pearls")) },
        ),
        ("use_remainder", DataComponent::UseRemainder(Box::new(template("minecraft:stone", 1)))),
        (
            "tool",
            DataComponent::Tool(Tool {
                rules: vec![ToolRule {
                    blocks: HolderSet::NamedTag(id("minecraft:mineable/pickaxe")),
                    speed: Some(6.0),
                    correct_for_drops: Some(true),
                }],
                default_mining_speed: 1.0,
                damage_per_block: 1,
                can_destroy_blocks_in_creative: true,
            }),
        ),
        ("weapon", DataComponent::Weapon { item_damage_per_attack: 2, disable_blocking_for_seconds: 1.5 }),
        (
            "equippable",
            DataComponent::Equippable(Equippable {
                slot: EquipmentSlot::Head,
                equip_sound: sound("minecraft:item.armor.equip_leather"),
                asset_id: Some(id("minecraft:leather")),
                camera_overlay: None,
                allowed_entities: None,
                dispensable: true,
                swappable: true,
                damage_on_hurt: true,
                equip_on_interact: false,
                can_be_sheared: false,
                shearing_sound: sound("minecraft:item.shears.snip"),
            }),
        ),
        (
            "blocks_attacks",
            DataComponent::BlocksAttacks(BlocksAttacks {
                block_delay_seconds: 0.25,
                disable_cooldown_scale: 1.0,
                damage_reductions: vec![],
                item_damage: ItemDamageFunction { threshold: 1.0, base: 0.0, factor: 1.0 },
                bypassed_by: None,
                block_sound: None,
                disable_sound: None,
            }),
        ),
        ("death_protection", DataComponent::DeathProtection(vec![ConsumeEffect::ClearAll])),
        ("attack_animation", DataComponent::SwingAnimation { animation: 0, duration: 6 }),
        (
            "potion_contents",
            DataComponent::PotionContents(PotionContents {
                potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:water"),
                custom_color: Some(0x3f76e4),
                custom_effects: vec![],
                custom_name: Some("Agua".to_string()),
            }),
        ),
        ("suspicious_stew_effects", DataComponent::SuspiciousStewEffects(vec![(0, 100)])),
        ("charged_projectiles", DataComponent::ItemStackTemplates(vec![template("minecraft:stone", 2)])),
        ("bundle_contents", DataComponent::ItemStackTemplates(vec![template("minecraft:stone", 3)])),
        ("container", DataComponent::ContainerContents(vec![None, Some(template("minecraft:stone", 1))])),
        (
            "container_loot",
            DataComponent::ContainerLoot { loot_table: id("minecraft:chests/simple_dungeon"), seed: 42 },
        ),
        (
            "entity_data",
            DataComponent::EntityData {
                entity_type: mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:pig")
                    .expect("pig entity type"),
                tag: entity.clone(),
            },
        ),
        ("bucket_entity_data", DataComponent::Nbt(Tag::Compound(entity))),
        (
            "can_place_on",
            DataComponent::AdventureModePredicate(Tag::List(List::from_vec(vec![Tag::Compound(predicate.clone())]))),
        ),
        (
            "can_break",
            DataComponent::AdventureModePredicate(Tag::List(List::from_vec(vec![Tag::Compound(predicate)]))),
        ),
        (
            "lodestone_tracker",
            DataComponent::LodestoneTracker(LodestoneTracker {
                target: Some(GlobalPos {
                    dimension: id("minecraft:overworld"),
                    pos: mc_data::math::BlockPos::new(1, 2, 3),
                }),
                tracked: true,
            }),
        ),
        (
            "map_decorations",
            DataComponent::MapDecorations(vec![(
                "frame-1".to_string(),
                MapDecorationEntry { type_id: 0, x: 1.0, z: 2.0, rotation: 90.0 },
            )]),
        ),
        ("recipes", DataComponent::Recipes(vec!["minecraft:bread".to_string()])),
        ("sulfur_cube_content", DataComponent::SulfurCubeContent(Box::new(template("minecraft:stone", 1)))),
        // Wave 2: components the port used to keep as `Opaque` (`DataComponents` codecs; values are
        // non-default wherever a default is omitted on the way to NBT).
        ("interact_animation", DataComponent::SwingAnimation { animation: 0, duration: 10 }),
        (
            "use_effects",
            DataComponent::UseEffects { can_sprint: true, interact_vibrations: false, speed_multiplier: 0.5 },
        ),
        (
            "attack_range",
            DataComponent::AttackRange {
                min_reach: 0.0,
                max_reach: 4.0,
                min_creative_reach: 0.5,
                max_creative_reach: 6.0,
                hitbox_margin: 0.25,
                mob_factor: 1.5,
            },
        ),
        ("enchantable", DataComponent::Enchantable(15)),
        ("villager_food", DataComponent::VillagerFood(3)),
        ("damage_resistant", DataComponent::DamageResistant(HolderSet::NamedTag(id("minecraft:is_fire")))),
        (
            "repairable",
            DataComponent::Repairable(HolderSet::of_entries(&[
                item("minecraft:iron_ingot").0 as i32,
                item("minecraft:stone").0 as i32,
            ])),
        ),
        (
            "provides_banner_patterns",
            DataComponent::ProvidesBannerPatterns(HolderSet::NamedTag(id("minecraft:pattern_item/creeper"))),
        ),
        (
            "mob_visibility",
            DataComponent::MobVisibility {
                targeting_entity_types: HolderSet::NamedTag(id("minecraft:undead")),
                visibility: 0.5,
            },
        ),
        (
            "piercing_weapon",
            DataComponent::PiercingWeapon {
                deals_knockback: false,
                dismounts: true,
                sound: Some(sound("minecraft:entity.generic.eat")),
                hit_sound: None,
            },
        ),
        (
            "kinetic_weapon",
            DataComponent::KineticWeapon(KineticWeaponComponent {
                contact_cooldown_ticks: 12,
                delay_ticks: 15,
                dismount_conditions: Some(KineticWeaponCondition {
                    max_duration_ticks: 100,
                    min_speed: 14.0,
                    min_relative_speed: 0.0,
                }),
                knockback_conditions: Some(KineticWeaponCondition {
                    max_duration_ticks: 200,
                    min_speed: 5.1,
                    min_relative_speed: 0.0,
                }),
                damage_conditions: Some(KineticWeaponCondition {
                    max_duration_ticks: 300,
                    min_speed: 0.0,
                    min_relative_speed: 4.6,
                }),
                forward_movement: 0.38,
                damage_multiplier: 0.7,
                sound: Some(sound("minecraft:item.spear_wood.use")),
                hit_sound: Some(sound("minecraft:item.spear_wood.hit")),
            }),
        ),
        ("break_sound", DataComponent::BreakSound(sound("minecraft:item.shears.snip"))),
        (
            "jukebox_playable",
            DataComponent::JukeboxPlayable(Holder::reference_entry(
                mc_data::synced::entry_id("minecraft:jukebox_song", "minecraft:cat").map(i32::from).expect("cat song"),
            )),
        ),
        (
            "jukebox_playable",
            DataComponent::JukeboxPlayable(Holder::Direct(JukeboxSong {
                sound_event: sound("minecraft:item.shears.snip"),
                description: Text::literal("Demo"),
                length_in_seconds: 2.5,
                comparator_output: 4,
            })),
        ),
        (
            "block_state",
            DataComponent::BlockItemState(vec![
                ("facing".to_string(), "north".to_string()),
                ("half".to_string(), "top".to_string()),
            ]),
        ),
        (
            "block_entity_data",
            {
                let mut tag = Compound::new();
                tag.put_str("CustomName", "Estandarte");
                DataComponent::BlockEntityData {
                    block_entity_type: mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:banner")
                        .expect("banner block entity"),
                    tag,
                }
            },
        ),
        (
            "bees",
            {
                let mut bee_tag = Compound::new();
                bee_tag.put_bool("HasNectar", true);
                DataComponent::Bees(vec![BeeOccupant {
                    entity_type: mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:bee")
                        .expect("bee entity type"),
                    entity_tag: bee_tag,
                    ticks_in_hive: 120,
                    min_ticks_in_hive: 600,
                }])
            },
        ),
        (
            "sign_text_front",
            DataComponent::SignText(SignTextContent {
                messages: vec![Text::literal("a"), Text::literal("b"), Text::literal("c"), Text::literal("d")],
                filtered_messages: vec![Text::literal("a"), Text::literal("b"), Text::literal("c"), Text::literal("d")],
                color: 14,
                has_glowing_text: true,
            }),
        ),
        (
            "sign_text_back",
            DataComponent::SignText(SignTextContent {
                messages: vec![Text::literal("e"), Text::literal("f"), Text::literal("g"), Text::literal("h")],
                filtered_messages: vec![Text::literal("E"), Text::literal("F"), Text::literal("G"), Text::literal("H")],
                color: 0,
                has_glowing_text: false,
            }),
        ),
        ("compostable", DataComponent::Compostable(Resolvable::Constant(30))),
        (
            "cooking_fuel",
            DataComponent::CookingFuel {
                burn_time: Resolvable::Constant(800),
                speed_multiplier: Resolvable::Reference(id("minecraft:context/speed")),
            },
        ),
        (
            "brewing_fuel",
            DataComponent::BrewingFuel { uses: Resolvable::Constant(4), speed_multiplier: Resolvable::Constant(1.0) },
        ),
        ("wolf/collar", DataComponent::DyeColorValue(14)),
        ("sheep/color", DataComponent::DyeColorValue(0)),
        ("fox/variant", DataComponent::VariantId(1)),
        ("tropical_fish/pattern", DataComponent::VariantId(257)),
        ("rabbit/variant", DataComponent::VariantId(99)),
        ("horse/variant", DataComponent::VariantId(6)),
        ("wolf/variant", DataComponent::RegistryEntry(0)),
        ("villager/variant", DataComponent::RegistryEntry(0)),
        ("damage_type", DataComponent::RegistryEntry(0)),
        (
            "lock",
            {
                let mut key = Compound::new();
                key.put_str("id", "minecraft:stone");
                DataComponent::Lock(Tag::Compound(key))
            },
        ),
        (
            "debug_stick_state",
            {
                let mut state = Compound::new();
                state.put_str("minecraft:redstone_wire", "north");
                DataComponent::DebugStickState(Tag::Compound(state))
            },
        ),
        ("intangible_projectile", DataComponent::IntangibleProjectile),
        ("provides_pottery_pattern", DataComponent::RegistryEntry(0)),
        ("block_transformer", DataComponent::RegistryEntry(0)),
        (
            "provides_trim_material",
            DataComponent::ProvidesTrimMaterial(Holder::reference_entry(
                mc_data::synced::entry_id("minecraft:trim_material", "minecraft:amethyst").map(i32::from).expect("amethyst"),
            )),
        ),
        (
            "provides_trim_material",
            DataComponent::ProvidesTrimMaterial(Holder::Direct(TrimMaterialValue {
                palette_id: id("minecraft:custom"),
                description: Text::literal("Custom"),
            })),
        ),
        (
            "painting/variant",
            DataComponent::PaintingVariant(Holder::reference_entry(
                mc_data::synced::entry_id("minecraft:painting_variant", "minecraft:kebab").map(i32::from).expect("kebab"),
            )),
        ),
        ("waxed", DataComponent::Unit),
    ]
}

fn stack_with(name: &'static str, value: DataComponent) -> ItemStack {
    let mut patch = DataComponentPatch::default();
    assert!(patch.set_named(name, value), "{name} is not a registry component");
    ItemStack { item: item("minecraft:stone"), count: 1, patch }
}

#[test]
fn every_persistent_component_round_trips_through_the_item_codec() {
    for (name, value) in samples() {
        let stack = stack_with(name, value.clone());
        let nbt = stack_to_nbt(&stack);
        let back = stack_from_nbt(&nbt).unwrap_or_else(|| panic!("{name}: stack did not decode"));
        assert!(back.patch.opaque().is_empty(), "{name}: a key fell to the opaque carrier on decode");
        assert_eq!(back, stack, "{name}: value changed across stack_to_nbt -> stack_from_nbt");

        // The wire codec is independent of persistence: every component
        // vanilla synchronizes must decode to the same typed variant.
        if value.is_network_synced()
            && let Some(id) = component_id(name)
        {
            let mut bytes = Vec::new();
            value.encode_typed(id, &mut bytes);
            let mut r: &[u8] = &bytes;
            let back = DataComponent::decode_typed(id, &mut r).expect("wire decode");
            assert_eq!(back, value, "{name}: value changed across encode_typed -> decode_typed");
            assert!(r.is_empty(), "{name} left {} trailing wire bytes", r.len());
        }
    }
}

/// B6.1 wrote `MapId` through the generic integer arm. Vanilla's `MapId.CODEC`
/// reads that same Int tag (`MapId`), so old filled maps must heal to
/// the typed variant instead of becoming an unrelated `Int` component.
#[test]
fn a_b61_map_id_int_tag_loads_as_a_typed_map_id() {
    let saved = mc_nbt::snbt::parse_compound(
        r#"{id:"minecraft:filled_map",count:1,components:{"minecraft:map_id":7}}"#,
    )
    .expect("B6.1-shaped filled map");
    let stack = stack_from_nbt(&saved).expect("saved map loads");
    assert!(stack.patch.opaque().is_empty(), "the map id must not be dropped");
    assert_eq!(stack.item, item("minecraft:filled_map"));
    assert_eq!(
        stack.patch.get_named("map_id"),
        Some(&DataComponent::MapId(7)),
        "a saved map keeps the typed MapId consumed by rendering and cartography"
    );
}

/// 26.3 has no `minecraft:map_color` component (`DataComponents` and
/// `registries.json` agree). `MapColorComponentRemovalFix` (v5008,
/// `DataFixers`) strips the key from older saves before decode, so
/// the patch layer must reject it and must never write it back.
#[test]
fn map_color_cannot_enter_the_26_3_patch() {
    let value = DataComponent::MapColor(0x336699);
    assert!(component_id("map_color").is_none(), "26.3 registers no map_color");
    let mut patch = DataComponentPatch::default();
    assert!(!patch.set_named("map_color", value.clone()));
    assert!(
        patch_to_nbt(&patch).get("minecraft:map_color").is_none(),
        "patch_to_nbt must not emit an unregistered component"
    );
    assert_eq!(component_to_nbt("map_color", &value), None);
}

#[test]
fn every_persistent_component_survives_the_playerdata_file() {
    let world = std::env::temp_dir().join(format!(
        "beichen-item-components-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(world.join("players/data")).expect("world dir");
    for (index, (name, value)) in samples().into_iter().enumerate() {
        let stack = stack_with(name, value);
        // A fresh uuid per component: `read_player_data` answers from the in-process write cache by path,
        // so each case must read the file it wrote.
        let uuid = Uuid::from_u128(0x5eed_0000_0000_0000_0000_0000_0000_0000 | index as u128);
        let mut inventory = vec![Slot(None); INV_SLOTS];
        inventory[0] = Slot(Some(stack.clone()));
        // `put_items` is the one writer of `EnderItems` and `Inventory` (`Player.addAdditionalSaveData`).
        let mut root = Compound::new();
        put_items(&mut root, &vec![Slot(None); ENDER_SLOTS], &inventory);
        let bytes = mc_nbt::write_gzip_named("", &root).expect("gzip playerdata");
        std::fs::write(world.join("players/data").join(format!("{uuid}.dat")), bytes).expect("write playerdata");

        let data = read_player_data(&world, &uuid);
        assert_eq!(data.inventory[0], Slot(Some(stack)), "{name}: changed across the playerdata file");
    }
    std::fs::remove_dir_all(&world).ok();
}

/// The NBT form must be the one a vanilla server writes: the wooden spear's default components are
/// the vanilla encoder's own output (generated from `Items` into `items.json`), so decoding that
/// value and encoding it again has to reproduce it field for field. A component that only survives
/// our own round trip but not vanilla's would still be rewritten or dropped on the next real save.
#[test]
fn kinetic_weapon_reproduces_the_vanilla_codec_of_a_wooden_spear() {
    let snbt = item("minecraft:wooden_spear").components_snbt().expect("wooden spear default components");
    let defaults = mc_nbt::snbt::parse_compound(snbt).expect("vanilla SNBT");
    let vanilla = defaults.get("minecraft:kinetic_weapon").expect("the wooden spear carries kinetic_weapon");
    let value = component_from_nbt("kinetic_weapon", vanilla).expect("kinetic_weapon decodes");
    let encoded = component_to_nbt("kinetic_weapon", &value).expect("kinetic_weapon encodes");
    assert_eq!(&encoded, vanilla, "kinetic_weapon NBT differs from the vanilla codec's own write");
}

/// `SoundEvent.DIRECT_CODEC` (`SoundEvent`): `range` is `Codec.FLOAT.lenientOptionalFieldOf`,
/// so a range that is not a float is dropped — the inline sound, and the kinetic weapon holding it, still
/// decode. Rejecting the whole sound lost `kinetic_weapon` (`BMC-40`); a readable range is kept.
#[test]
fn an_inline_sound_range_that_is_not_a_float_is_ignored() {
    use mc_nbt::{Compound, Tag};

    fn inline_sound(range: Tag) -> Tag {
        let mut c = Compound::new();
        c.put_str("sound_id", "minecraft:item.spear.attack");
        c.insert("range", range);
        Tag::Compound(c)
    }

    let mut weapon = Compound::new();
    weapon.insert("sound", inline_sound(Tag::String("wide".to_string())));
    weapon.insert("hit_sound", inline_sound(Tag::Float(16.0)));
    let decoded = component_from_nbt("kinetic_weapon", &Tag::Compound(weapon)).expect("the component decodes");
    let DataComponent::KineticWeapon(k) = &decoded else { panic!("kinetic_weapon arm") };
    assert_eq!(
        k.sound,
        Some(SoundEvent::Direct {
            name: "minecraft:item.spear.attack".parse().expect("identifier"),
            fixed_range: None
        }),
        "an unreadable range is dropped, not the sound"
    );
    assert_eq!(
        k.hit_sound,
        Some(SoundEvent::Direct {
            name: "minecraft:item.spear.attack".parse().expect("identifier"),
            fixed_range: Some(16.0)
        }),
        "a readable range is kept"
    );

    // The same field on the other sound components (`break_sound`, the equippable sounds).
    let decoded =
        component_from_nbt("break_sound", &inline_sound(Tag::String("wide".to_string()))).expect("break_sound decodes");
    assert_eq!(
        decoded,
        DataComponent::BreakSound(SoundEvent::Direct {
            name: "minecraft:item.spear.attack".parse().expect("identifier"),
            fixed_range: None
        })
    );
}

/// R6-60: `Fireworks.flight_duration` is `ExtraCodecs.UNSIGNED_BYTE` (`ExtraCodecs`): written as the
/// signed byte of its low 8 bits and read back unsigned, so 128..=255 survive. It used to read the `Byte(-56)`
/// written for 200 as -56, refuse it, and lose the whole component.
#[test]
fn fireworks_flight_duration_covers_the_whole_unsigned_byte() {
    for duration in [0, 1, 3, 127, 128, 200, 255] {
        let value = DataComponent::Fireworks(Fireworks { flight_duration: duration, explosions: Vec::new() });
        let tag = component_to_nbt("fireworks", &value).unwrap_or_else(|| panic!("{duration}: did not encode"));
        let back = component_from_nbt("fireworks", &tag).unwrap_or_else(|| panic!("{duration}: did not decode"));
        assert_eq!(back, value, "flight_duration {duration} changed across the codec");
    }
    // A signed byte as vanilla writes it, and a wider numeric tag (`byteValue()` keeps the low 8 bits).
    let mut c = Compound::new();
    c.put_byte("flight_duration", -56);
    let Some(DataComponent::Fireworks(f)) = component_from_nbt("fireworks", &Tag::Compound(c)) else { panic!("decode") };
    assert_eq!(f.flight_duration, 200);
    // Above 255 is an encode error, as `UNSIGNED_BYTE` reports.
    let too_long = DataComponent::Fireworks(Fireworks { flight_duration: 256, explosions: Vec::new() });
    assert!(component_to_nbt("fireworks", &too_long).is_none());
}

/// Round 2: `Codec.BYTE` reads a float or double with `Number.byteValue()`: cast to `int` (truncating toward zero,
/// saturating), then the low 8 bits. `-1.5d` is 255, not 254; `300.9d` is 44; a long keeps its low byte.
#[test]
fn fireworks_flight_duration_reads_wide_numbers_like_number_byte_value() {
    let read = |tag: Tag| {
        let mut c = Compound::new();
        c.insert("flight_duration", tag);
        let Some(DataComponent::Fireworks(f)) = component_from_nbt("fireworks", &Tag::Compound(c)) else { panic!("decode") };
        f.flight_duration
    };
    assert_eq!(read(Tag::Double(-1.5)), 255);
    assert_eq!(read(Tag::Float(-1.5)), 255);
    assert_eq!(read(Tag::Double(300.9)), 44);
    assert_eq!(read(Tag::Double(f64::MAX)), 255, "saturates to i32::MAX, whose low byte is 255");
    assert_eq!(read(Tag::Double(f64::NAN)), 0);
    assert_eq!(read(Tag::Long(0x1_0000_0000 + 7)), 7);
    assert_eq!(read(Tag::Int(-1)), 255);
}
