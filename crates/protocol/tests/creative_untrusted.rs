//! Vanilla 26.3 creative writes carry length-delimited component values.
use mc_protocol::{Decode, Encode, VarInt};
use mc_protocol::item::{component_id, DataComponent, DataComponentPatch, ItemStack, ItemStackTemplate, Slot};
use mc_protocol::packets::play_serverbound::SetCreativeModeSlot;
use mc_data::item::Item;

fn creative_packet(name: &str, value: DataComponent) -> SetCreativeModeSlot {
    let mut patch = DataComponentPatch::default();
    assert!(patch.set_named(name, value), "known component {name}");
    SetCreativeModeSlot {
        slot_num: 36,
        item_stack: Slot(Some(ItemStack {
            item: Item::from_name("minecraft:wind_charge").unwrap(),
            count: 1,
            patch,
        })),
    }
}

fn assert_creative_value(name: &str, value: DataComponent, accepted: bool) {
    let packet = creative_packet(name, value);
    let mut bytes = Vec::new();
    packet.encode(&mut bytes);
    let decoded = SetCreativeModeSlot::decode(&mut bytes.as_slice());
    if accepted {
        let decoded = decoded.expect("vanilla persistent codec accepts this value");
        let mut roundtrip = Vec::new();
        decoded.encode(&mut roundtrip);
        assert_eq!(roundtrip, bytes, "{name} must round-trip");
    } else {
        assert!(decoded.is_err(), "{name} must fail ItemStack.validatedStreamCodec");
    }
}

#[test]
fn oracle_accepted_sharpness_book_creative_drop_fixture() {
    // Updated for 26.4: minecraft:enchanted_book = 1420 (0x8c 0x0b),
    // stored_enchantments = 46 (0x2e), payload length 3: Sharpness id 33, level 3.
    let bytes = [0xff, 0xff, 1, 0x8c, 0x0b, 1, 0, 0x2e, 3, 1, 0x21, 3];
    let mut input = &bytes[..];
    let packet = SetCreativeModeSlot::decode(&mut input).unwrap();
    assert!(input.is_empty());
    assert_eq!(packet.slot_num, -1);
    let stack = packet.item_stack.0.as_ref().unwrap();
    assert_eq!(stack.item.name(), "minecraft:enchanted_book");
    assert_eq!(stack.patch.get_named("stored_enchantments"), Some(&DataComponent::Enchantments(vec![(33, 3)])));
    let mut encoded = Vec::new();
    packet.encode(&mut encoded);
    assert_eq!(encoded, bytes);
}

#[test]
fn creative_delimits_every_component_not_only_enchantments() {
    for (name, value) in [
        ("custom_name", DataComponent::Component(Box::new(mc_protocol::Text::literal("named helmet")))),
        ("lore", DataComponent::Lore(vec![mc_protocol::Text::literal("a".repeat(180))])),
        ("damage", DataComponent::Int(23)),
        ("unbreakable", DataComponent::Unit),
        ("custom_data", DataComponent::Nbt(mc_nbt::Tag::Compound(mc_nbt::Compound::new()))),
        ("stored_enchantments", DataComponent::Enchantments(vec![(33, 3), (31, 4)])),
    ] {
        let mut patch = DataComponentPatch::default();
        patch.set_named(name, value.clone());
        patch.remove_named("enchantment_glint_override");
        let slot = Slot(Some(ItemStack { item: Item::from_name("enchanted_book").unwrap(), count: 1, patch }));
        let packet = SetCreativeModeSlot { slot_num: 36, item_stack: slot.clone() };
        let mut encoded = Vec::new();
        packet.encode(&mut encoded);
        let mut input = &encoded[..];
        assert_eq!(SetCreativeModeSlot::decode(&mut input).unwrap(), packet, "{name}");
        assert!(input.is_empty());
        // The length prefix is at the component boundary, not around the whole patch.
        let mut r = &encoded[2..];
        assert_eq!(VarInt::decode(&mut r).unwrap().0, 1);
        VarInt::decode(&mut r).unwrap(); // item
        assert_eq!(VarInt::decode(&mut r).unwrap().0, 1);
        assert_eq!(VarInt::decode(&mut r).unwrap().0, 1);
        assert_eq!(VarInt::decode(&mut r).unwrap().0, component_id(name).unwrap());
        let length = VarInt::decode(&mut r).unwrap().0 as usize;
        let mut expected_value = Vec::new();
        value.encode_typed(component_id(name).unwrap(), &mut expected_value);
        assert_eq!(&r[..length], expected_value);
        // Trusted serverbound fixtures must keep their original format too.
        let mut trusted = Vec::new();
        slot.encode(&mut trusted);
        let mut r = &trusted[..];
        assert_eq!(Slot::decode(&mut r).unwrap(), slot);
        assert!(r.is_empty());
    }
}

#[test]
fn untrusted_component_slice_cannot_consume_the_next_component() {
    let mut bytes = Vec::new();
    VarInt(2).encode(&mut bytes);
    VarInt(0).encode(&mut bytes);
    VarInt(component_id("stored_enchantments").unwrap()).encode(&mut bytes);
    VarInt(1).encode(&mut bytes); // payload has count=1, but no enchantment/level
    bytes.push(1);
    VarInt(component_id("damage").unwrap()).encode(&mut bytes);
    bytes.extend([1, 7]);
    assert!(DataComponentPatch::decode_delimited(&mut &bytes[..]).is_err());
    // Negative and out-of-buffer frame lengths must not turn into unchecked slicing.
    for size in [-1, 100] {
        let mut bytes = vec![1, 0];
        VarInt(component_id("damage").unwrap()).encode(&mut bytes);
        VarInt(size).encode(&mut bytes);
        bytes.push(7);
        assert!(DataComponentPatch::decode_delimited(&mut &bytes[..]).is_err());
    }
}

#[test]
fn delimited_codec_skips_extension_bytes_like_netty_limited_slice() {
    let mut bytes = vec![1, 0];
    VarInt(component_id("damage").unwrap()).encode(&mut bytes);
    bytes.extend([3, 7, 0xee, 0xff, 0x55]);
    let mut r = &bytes[..];
    let patch = DataComponentPatch::decode_delimited(&mut r).unwrap();
    assert_eq!(patch.get_named("damage"), Some(&DataComponent::Int(7)));
    assert_eq!(r, &[0x55]);
}

#[test]
fn creative_persistent_count_range_and_item_registry_are_validated() {
    for count in [100, i32::MAX] {
        let mut bytes = Vec::new();
        VarInt(count).encode(&mut bytes);
        assert!(Slot::decode_untrusted(&mut &bytes[..]).is_err());
    }
    for id in [0, Item::count() as i32, 65535] {
        let mut bytes = vec![1];
        VarInt(id).encode(&mut bytes);
        bytes.extend([0, 0]);
        assert!(Slot::decode_untrusted(&mut &bytes[..]).is_err());
    }
    assert_eq!(Slot::decode_untrusted(&mut &[0][..]).unwrap(), Slot(None));
}

#[test]
fn nested_item_templates_validate_item_ids_and_counts() {
    // `ItemStackTemplate.STREAM_CODEC` (`ItemStackTemplate`)
    // reads a registry id and a raw VarInt count; the *constructor* rejects air
    // and a zero count, and an absent registry id fails
    // `Item.STREAM_CODEC`. The 1..99 range is the persistent codec's
    // which only `Slot::decode_untrusted` re-applies
    // (`ItemStack`).
    for (item, count) in [(0, 1), (-1, 1), (Item::count() as i32, 1), (65535, 1), (1, 0)] {
        let mut bytes = Vec::new();
        VarInt(item).encode(&mut bytes);
        VarInt(count).encode(&mut bytes);
        bytes.extend([0, 0]);
        assert!(ItemStackTemplate::decode(&mut bytes.as_slice()).is_err(), "item {item}, count {count}");
    }
    // Any non-zero count is the raw stream's contract: clientbound recipe,
    // advancement and item-particle templates go through this codec and must
    // not be narrowed by the creative-only cap.
    for count in [1, 99, 100, i32::MAX, -1] {
        let mut bytes = Vec::new();
        VarInt(35).encode(&mut bytes);
        VarInt(count).encode(&mut bytes);
        bytes.extend([0, 0]);
        let template = ItemStackTemplate::decode(&mut bytes.as_slice()).unwrap();
        assert_eq!((template.item, template.count), (35, count), "count {count}");
    }
}

#[test]
fn clientbound_recipe_and_item_particle_templates_keep_any_nonzero_count() {
    use mc_protocol::metadata::{ParticleData, ParticleOptions};
    use mc_protocol::packets::play_clientbound_ui::{encode_slot_display, DisplayInfo, SlotDisplay};

    // Recipe book (`SlotDisplay::ItemStack`) and advancement icons
    // (`DisplayInfo.icon`) decode `ItemStackTemplate.STREAM_CODEC` as-is
    // (`ItemStackTemplate`): a server-built
    // template with count 100 must survive the clientbound decode.
    let recipe = SlotDisplay::ItemStack(ItemStackTemplate {
        item: 35,
        count: 100,
        patch: DataComponentPatch::default(),
    });
    let mut bytes = Vec::new();
    encode_slot_display(&recipe, &mut bytes);
    assert_eq!(SlotDisplay::decode(&mut bytes.as_slice()).unwrap(), recipe);

    // `ItemParticleOption.STREAM_CODEC` (`ItemParticleOption`) carries
    // the same template; it is not a creative path and takes no 1..99 cap.
    let item_particle = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:item")
        .expect("minecraft:item particle type id");
    let particle = ParticleOptions {
        particle_type: item_particle,
        data: ParticleData::Item(Box::new(ItemStackTemplate {
            item: 35,
            count: 100,
            patch: DataComponentPatch::default(),
        })),
    };
    let mut bytes = Vec::new();
    particle.encode(&mut bytes);
    assert_eq!(ParticleOptions::decode(&mut bytes.as_slice()).unwrap(), particle);

    // Advancement icons (`DisplayInfo.icon`) share the codec.
    let display = DisplayInfo {
        title: mc_protocol::text::Text::literal("t"),
        description: mc_protocol::text::Text::literal("d"),
        icon: ItemStackTemplate { item: 35, count: 100, patch: DataComponentPatch::default() },
        frame: DisplayInfo::FRAME_TASK,
        background: None,
        show_toast: false,
        hidden: false,
    };
    let mut bytes = Vec::new();
    display.encode(&mut bytes);
    assert_eq!(DisplayInfo::decode(&mut bytes.as_slice()).unwrap(), display);
}

#[test]
fn creative_slot_rejects_invalid_templates_in_every_component() {
    for (item, count) in [(65535, 1), (1, 0), (1, 100), (1, -1)] {
        let invalid = || ItemStackTemplate { item, count, patch: DataComponentPatch::default() };
        for (name, value) in [
            ("bundle_contents", DataComponent::ItemStackTemplates(vec![invalid()])),
            ("charged_projectiles", DataComponent::ItemStackTemplates(vec![invalid()])),
            ("container", DataComponent::ContainerContents(vec![Some(invalid())])),
            ("use_remainder", DataComponent::UseRemainder(Box::new(invalid()))),
            ("sulfur_cube_content", DataComponent::SulfurCubeContent(Box::new(invalid()))),
            ("pot_decorations", DataComponent::PotDecorations([Some(invalid()), None, None, None])),
        ] {
            let mut patch = DataComponentPatch::default();
            assert!(patch.set_named(name, value));
            let packet = SetCreativeModeSlot {
                slot_num: 36,
                item_stack: Slot(Some(ItemStack { item: Item::from_name("minecraft:bundle").unwrap(), count: 1, patch })),
            };
            let mut bytes = Vec::new();
            packet.encode(&mut bytes);
            assert!(SetCreativeModeSlot::decode(&mut bytes.as_slice()).is_err(), "{name}, item {item}, count {count}");
        }
    }
}

/// A creative write whose *nested* template count is outside 1..99 is a decode
/// fault at any depth: vanilla's `validatedStreamCodec`
/// (`ItemStack`) re-encodes the whole
/// stack through the persistent codec, whose template count is
/// `ExtraCodecs.intRange(1, 99)` (`ItemStackTemplate`).
#[test]
fn creative_slot_rejects_a_bad_nested_count_two_levels_deep() {
    let bundle_item = Item::from_name("minecraft:bundle").unwrap();
    let bundle_id = bundle_item.0 as i32;
    for count in [0, 100, -1] {
        let mut inner = DataComponentPatch::default();
        assert!(inner.set_named(
            "bundle_contents",
            DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
                item: 35,
                count,
                patch: DataComponentPatch::default(),
            }]),
        ));
        let mut outer = DataComponentPatch::default();
        assert!(outer.set_named(
            "bundle_contents",
            DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
                item: bundle_id,
                count: 1,
                patch: inner,
            }]),
        ));
        let packet = SetCreativeModeSlot {
            slot_num: 36,
            item_stack: Slot(Some(ItemStack { item: bundle_item, count: 1, patch: outer })),
        };
        let mut bytes = Vec::new();
        packet.encode(&mut bytes);
        assert!(
            SetCreativeModeSlot::decode(&mut bytes.as_slice()).is_err(),
            "nested count {count}"
        );
    }
    // The valid maximum survives the walk.
    let mut patch = DataComponentPatch::default();
    assert!(patch.set_named(
        "bundle_contents",
        DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
            item: 35,
            count: 99,
            patch: DataComponentPatch::default(),
        }]),
    ));
    let packet = SetCreativeModeSlot {
        slot_num: 36,
        item_stack: Slot(Some(ItemStack { item: bundle_item, count: 1, patch })),
    };
    let mut bytes = Vec::new();
    packet.encode(&mut bytes);
    assert!(SetCreativeModeSlot::decode(&mut bytes.as_slice()).is_ok(), "count 99 nested is valid");
}

#[test]
fn creative_bundle_crash_payload_is_rejected_during_decode() {
    // Crash-hunt CH-06: slot 36, bundle 1153, bundle_contents with item 65535.
    let bytes = [0x00, 0x24, 0x01, 0x81, 0x09, 0x01, 0x00, 0x34, 0x07, 0x01, 0xff, 0xff, 0x03, 0x01, 0x00, 0x00];
    assert!(SetCreativeModeSlot::decode(&mut &bytes[..]).is_err());
}

/// `ItemStack.validatedStreamCodec` re-encodes through the persistent codec,
/// whose `UseCooldown.seconds` is `ExtraCodecs.POSITIVE_FLOAT`
/// (`UseCooldown`; `ExtraCodecs`). The untrusted stream
/// codec itself is a bare float, so validation belongs in `decode_untrusted`.
#[test]
fn creative_use_cooldown_requires_positive_finite_seconds() {
    let packet = |seconds| SetCreativeModeSlot {
        slot_num: 36,
        item_stack: Slot(Some(ItemStack {
            item: Item::from_name("minecraft:wind_charge").unwrap(),
            count: 1,
            patch: DataComponentPatch::from_parts(
                vec![(
                    component_id("use_cooldown").unwrap(),
                    DataComponent::UseCooldown { seconds, cooldown_group: None },
                )],
                vec![],
            ),
        })),
    };

    for seconds in [f32::NEG_INFINITY, -1.0, -0.0, 0.0, f32::NAN, f32::INFINITY] {
        let mut bytes = Vec::new();
        packet(seconds).encode(&mut bytes);
        assert!(
            SetCreativeModeSlot::decode(&mut bytes.as_slice()).is_err(),
            "UseCooldown.seconds {seconds:?} must fail POSITIVE_FLOAT validation",
        );
    }
    for seconds in [f32::MIN_POSITIVE, 0.001, 1.0, f32::MAX] {
        let want = packet(seconds);
        let mut bytes = Vec::new();
        want.encode(&mut bytes);
        assert_eq!(SetCreativeModeSlot::decode(&mut bytes.as_slice()).unwrap(), want, "seconds {seconds:?}");
    }

    // The same persistent re-encode validates components on nested templates.
    let mut inner = DataComponentPatch::default();
    assert!(inner.set_named(
        "use_cooldown",
        DataComponent::UseCooldown { seconds: f32::NAN, cooldown_group: None },
    ));
    let mut outer = DataComponentPatch::default();
    assert!(outer.set_named(
        "bundle_contents",
        DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
            item: Item::from_name("minecraft:wind_charge").unwrap().0 as i32,
            count: 1,
            patch: inner,
        }]),
    ));
    let nested = SetCreativeModeSlot {
        slot_num: 36,
        item_stack: Slot(Some(ItemStack {
            item: Item::from_name("minecraft:bundle").unwrap(),
            count: 1,
            patch: outer,
        })),
    };
    let mut bytes = Vec::new();
    nested.encode(&mut bytes);
    assert!(SetCreativeModeSlot::decode(&mut bytes.as_slice()).is_err(), "nested NaN cooldown must be rejected");
}

/// `ItemStack.validatedStreamCodec` mirrors the persistent integer codecs in
/// `DataComponents`, `FoodProperties`,
/// `Weapon`, and `VillagerFood`.
#[test]
fn creative_components_match_persistent_integer_ranges() {
    for (name, invalid, valid) in [
        ("max_stack_size", vec![i32::MIN, 0, 100], vec![1, 99]),
        ("max_damage", vec![i32::MIN, 0], vec![1, i32::MAX]),
        ("damage", vec![i32::MIN, -1], vec![0, i32::MAX]),
        ("repair_cost", vec![i32::MIN, -1], vec![0, i32::MAX]),
    ] {
        for value in invalid {
            assert_creative_value(name, DataComponent::Int(value), false);
        }
        for value in valid {
            assert_creative_value(name, DataComponent::Int(value), true);
        }
    }
    for nutrition in [i32::MIN, 0] {
        assert_creative_value("villager_food", DataComponent::VillagerFood(nutrition), false);
    }
    for nutrition in [1, i32::MAX] {
        assert_creative_value("villager_food", DataComponent::VillagerFood(nutrition), true);
    }
    for nutrition in [i32::MIN, -1] {
        assert_creative_value(
            "food",
            DataComponent::Food { nutrition, saturation: 0.0, can_always_eat: false },
            false,
        );
    }
    for nutrition in [0, i32::MAX] {
        assert_creative_value(
            "food",
            DataComponent::Food { nutrition, saturation: 0.0, can_always_eat: false },
            true,
        );
    }
    for damage in [i32::MIN, -1] {
        assert_creative_value(
            "weapon",
            DataComponent::Weapon { item_damage_per_attack: damage, disable_blocking_for_seconds: 0.0 },
            false,
        );
    }
    for damage in [0, i32::MAX] {
        assert_creative_value(
            "weapon",
            DataComponent::Weapon { item_damage_per_attack: damage, disable_blocking_for_seconds: 0.0 },
            true,
        );
    }
}

/// Persistent finite/range constraints: `Consumable`,
/// `ApplyStatusEffectsConsumeEffect`,
/// `TeleportRandomlyConsumeEffect`, `Weapon`,
/// `UseCooldown`, and `DataComponents`.
#[test]
fn creative_components_match_persistent_float_ranges() {
    for seconds in [f32::NEG_INFINITY, -0.05, -0.0, f32::NAN, f32::INFINITY] {
        assert_creative_value(
            "consumable",
            DataComponent::Consumable(mc_protocol::item::Consumable {
                consume_seconds: seconds,
                animation: 0,
                sound: mc_protocol::item::SoundEvent::named("minecraft:entity.generic.eat"),
                has_consume_particles: true,
                effects: vec![],
            }),
            false,
        );
        assert_creative_value(
            "weapon",
            DataComponent::Weapon { item_damage_per_attack: 1, disable_blocking_for_seconds: seconds },
            false,
        );
    }
    for seconds in [0.0, f32::MIN_POSITIVE, 1.6, f32::MAX] {
        assert_creative_value(
            "consumable",
            DataComponent::Consumable(mc_protocol::item::Consumable {
                consume_seconds: seconds,
                animation: 0,
                sound: mc_protocol::item::SoundEvent::named("minecraft:entity.generic.eat"),
                has_consume_particles: true,
                effects: vec![],
            }),
            true,
        );
        assert_creative_value(
            "weapon",
            DataComponent::Weapon { item_damage_per_attack: 0, disable_blocking_for_seconds: seconds },
            true,
        );
    }
    for diameter in [f32::NEG_INFINITY, -1.0, -0.0, 0.0, f32::NAN, f32::INFINITY] {
        let effect = mc_protocol::item::ConsumeEffect::TeleportRandomly {
            diameter,
            directional_particles: true,
        };
        assert_creative_value("death_protection", DataComponent::DeathProtection(vec![effect.clone()]), false);
        assert_creative_value(
            "consumable",
            DataComponent::Consumable(mc_protocol::item::Consumable {
                consume_seconds: 1.6,
                animation: 0,
                sound: mc_protocol::item::SoundEvent::named("minecraft:entity.generic.eat"),
                has_consume_particles: true,
                effects: vec![effect],
            }),
            false,
        );
    }
    for diameter in [f32::MIN_POSITIVE, 16.0, f32::MAX] {
        assert_creative_value(
            "death_protection",
            DataComponent::DeathProtection(vec![mc_protocol::item::ConsumeEffect::TeleportRandomly {
                diameter,
                directional_particles: false,
            }]),
            true,
        );
    }
    for probability in [f32::NEG_INFINITY, -0.1, f32::NAN, f32::INFINITY, 1.1] {
        assert_creative_value(
            "death_protection",
            DataComponent::DeathProtection(vec![mc_protocol::item::ConsumeEffect::ApplyEffects {
                effects: vec![],
                probability,
            }]),
            false,
        );
    }
    for probability in [0.0, 0.5, 1.0] {
        assert_creative_value(
            "death_protection",
            DataComponent::DeathProtection(vec![mc_protocol::item::ConsumeEffect::ApplyEffects {
                effects: vec![],
                probability,
            }]),
            true,
        );
    }
    for value in [f32::NEG_INFINITY, -0.1, f32::NAN, f32::INFINITY] {
        assert_creative_value("minimum_attack_charge", DataComponent::Float(value), false);
    }
    for value in [0.0, 0.5, 1.0] {
        assert_creative_value("minimum_attack_charge", DataComponent::Float(value), true);
    }
    for value in [f32::NEG_INFINITY, -0.1, f32::NAN, f32::INFINITY] {
        assert_creative_value("potion_duration_scale", DataComponent::Float(value), false);
    }
    for value in [0.0, f32::MAX] {
        assert_creative_value("potion_duration_scale", DataComponent::Float(value), true);
    }
}

fn blocks_attacks(
    block_delay_seconds: f32,
    disable_cooldown_scale: f32,
    horizontal_blocking_angle: f32,
    threshold: f32,
) -> mc_protocol::item::BlocksAttacks {
    mc_protocol::item::BlocksAttacks {
        block_delay_seconds,
        disable_cooldown_scale,
        damage_reductions: vec![mc_protocol::item::DamageReduction {
            horizontal_blocking_angle,
            damage_type: None,
            base: 0.0,
            factor: 1.0,
        }],
        item_damage: mc_protocol::item::ItemDamageFunction { threshold, base: 0.0, factor: 1.0 },
        bypassed_by: None,
        block_sound: None,
        disable_sound: None,
    }
}

/// `BlocksAttacks` constrains only the delay,
/// scale, angle and threshold. Base/factor deliberately remain `Codec.FLOAT`.
#[test]
fn creative_blocks_attacks_matches_persistent_ranges() {
    for value in [f32::NEG_INFINITY, -0.1, f32::NAN, f32::INFINITY] {
        assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(value, 1.0, 90.0, 1.0)), false);
        assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(0.0, value, 90.0, 1.0)), false);
        assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(0.0, 1.0, value, 1.0)), false);
        assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(0.0, 1.0, 90.0, value)), false);
    }
    assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(0.0, 1.0, 0.0, 1.0)), false);
    assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(blocks_attacks(0.0, 1.0, 90.0, 0.0)), true);
    assert_creative_value(
        "blocks_attacks",
        DataComponent::BlocksAttacks(blocks_attacks(f32::MAX, f32::MAX, f32::MAX, f32::MAX)),
        true,
    );
    let mut unconstrained = blocks_attacks(0.0, 1.0, 90.0, 1.0);
    unconstrained.damage_reductions[0].base = f32::NAN;
    unconstrained.damage_reductions[0].factor = f32::INFINITY;
    unconstrained.item_damage.base = f32::NEG_INFINITY;
    unconstrained.item_damage.factor = f32::NAN;
    assert_creative_value("blocks_attacks", DataComponent::BlocksAttacks(unconstrained), true);
}

/// `AttributeModifier.MAP_CODEC` uses plain `Codec.DOUBLE` for `amount`
/// (`AttributeModifier`), so finite-clamping it at decode would
/// reject stacks vanilla accepts. Attribute evaluation must stay finite.
#[test]
fn creative_attribute_modifier_amount_remains_unconstrained() {
    for amount in [f64::NEG_INFINITY, -1.0, 0.0, f64::NAN, f64::INFINITY, f64::MAX] {
        assert_creative_value(
            "attribute_modifiers",
            DataComponent::AttributeModifiers(vec![mc_protocol::item::AttributeModifierEntry {
                attribute: 0,
                modifier_id: "minecraft:test".parse().unwrap(),
                amount,
                operation: 0,
                slot: mc_protocol::item::EquipmentSlotGroup::Any,
                display: mc_protocol::item::AttributeDisplay::Default,
            }]),
            true,
        );
    }
    // FoodProperties.saturation is likewise plain Codec.FLOAT.
    for saturation in [f32::NEG_INFINITY, -1.0, f32::NAN, f32::INFINITY, f32::MAX] {
        assert_creative_value(
            "food",
            DataComponent::Food { nutrition: i32::MAX, saturation, can_always_eat: true },
            true,
        );
    }
}

/// The untrusted stream writes a bare VarInt, but the decoded object is
/// constructed through `MobEffectInstance(..., amplifier, ...)`, which clamps
/// to 0..=255 (`MobEffectInstance`). Such creative stacks are
/// accepted, not disconnected; nested hidden effects clamp the same way.
#[test]
fn creative_effect_amplifier_clamps_like_vanilla_constructor() {
    for (wire, want) in [(i32::MIN, 0), (-5, 0), (-1, 0), (0, 0), (255, 255), (300, 255), (i32::MAX, 255)] {
        let effect = mc_protocol::item::MobEffectInstance {
            effect: 0,
            amplifier: wire,
            duration: 20,
            ambient: false,
            show_particles: true,
            show_icon: true,
            hidden_effect: Some(Box::new(mc_protocol::item::MobEffectInstance {
                effect: -1,
                amplifier: wire,
                duration: 10,
                ambient: false,
                show_particles: true,
                show_icon: true,
                hidden_effect: None,
            })),
        };
        let packet = creative_packet(
            "death_protection",
            DataComponent::DeathProtection(vec![mc_protocol::item::ConsumeEffect::ApplyEffects {
                effects: vec![effect],
                probability: 1.0,
            }]),
        );
        let mut bytes = Vec::new();
        packet.encode(&mut bytes);
        let SetCreativeModeSlot { item_stack: Slot(Some(stack)), .. } =
            SetCreativeModeSlot::decode(&mut bytes.as_slice()).expect("vanilla constructor clamps amplifier")
        else { panic!("creative stack present") };
        let DataComponent::DeathProtection(effects) = stack.patch.get_named("death_protection").unwrap()
        else { panic!("death protection present") };
        let mc_protocol::item::ConsumeEffect::ApplyEffects { effects, .. } = &effects[0]
        else { panic!("apply effects") };
        assert_eq!(effects[0].amplifier, want, "wire amplifier {wire}");
        assert_eq!(effects[0].hidden_effect.as_ref().unwrap().amplifier, want, "nested {wire}");
    }
}
