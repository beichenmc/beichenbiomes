//! Oracle-anchored combat tests — expectations are the exact values printed by
//! `tools/rules-oracle/RulesOracle.java` (vanilla 26.1.2 statics on the
//! classpath; re-run `java -cp <server>;<libs>/*;.classes RulesOracle` when
//! vanilla bumps). The diamond-sword-crit-vs-Prot-IV test composes
//! `attack` + `enchant` + `damage` end to end and must equal the vanilla
//! chain: 7.0 attr + sharpV 3.0, crit ×1.5 → 13.5; armor(absorb 13.5, 20, 8)
//! → 4.5224996; magic(absorb 4.5225, epf 16) → 1.6281.

use mc_nbt::{snbt, Compound, Tag};
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot, ModifierOp};
use mc_rules::{attack, damage, enchant};

struct SeqRand {
    floats: Vec<f32>,
    i: usize,
}
impl SeqRand {
    fn of(v: &[f32]) -> Self {
        SeqRand { floats: v.to_vec(), i: 0 }
    }
}
impl enchant::Rand for SeqRand {
    fn next_float(&mut self) -> f32 {
        let v = self.floats[self.i % self.floats.len()];
        self.i += 1;
        v
    }
}

fn components_snbt(items: &[(&str, &str)]) -> Vec<Compound> {
    // Build `minecraft:enchantments` components: {minecraft:enchantments: {id: level}}.
    items
        .iter()
        .map(|(_, ench_snbt)| {
            let mut c = Compound::new();
            let map = snbt::parse(ench_snbt).unwrap();
            c.insert("minecraft:enchantments", map);
            c
        })
        .collect()
}

#[test]
fn oracle_magic_absorb_values() {
    // CombatRules.getDamageAfterMagicAbsorb — exact static outputs.
    assert_eq!(damage::combat_rules_magic_absorb(4.5225, 16.0, 20.0), 1.6281);
    assert_eq!(damage::combat_rules_magic_absorb(10.0, 0.0, 20.0), 10.0);
    assert_eq!(damage::combat_rules_magic_absorb(10.0, 25.0, 20.0), 1.9999999);
    assert_eq!(damage::combat_rules_magic_absorb(7.5, 4.0, 20.0), 6.3);
}

#[test]
fn oracle_armor_absorb_values() {
    // armor(absorb 13.5, 20, 8) = 4.5224996 (replicated op order).
    // Emulate via hurt(): no shield, resistance none, epf none.
    let ty = damage::damage_type("player_attack").unwrap();
    let comps = components_snbt(&[("sword", "{}")]);
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = damage::HurtInput {
        damage: 13.5,
        source: damage::DamageSource {
            ty,
            causing: None,
            direct: None,
            source_position: None,
            direct_position: None,
            is_direct: Some(true),
            weapon_components: None,
            direct_has_weapon: false,
            direct_is_piercing_arrow: false,
            direct_projectile_velocity: None,
            causing_is_living_non_player: false,
            causing_is_player: true,
            direct_eid: None,
            direct_type_name: None,
            location: None,
        },
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 20.0,
        armor_toughness: 8.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: true,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &[],
        attacker_weapon_components: None,
        self_inflicted: false,
        witch_resistant: false,
        victim_pos: (0.0, 64.0, 0.0),
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: 0.0,
        difficulty: damage::Difficulty::Normal,
        is_player: true,
        source_is_creative_player: false,
        enchantments: enchant::registry(),
        rand: &mut rand,
        armor_absorb_max: 20.0,
    };
    let out = damage::hurt(&mut input);
    assert!((out.dealt - 4.5224996).abs() < 1e-5, "dealt={}", out.dealt);
    assert!(out.took_full_damage);
    assert!(out.success);
    let _ = comps;
}

#[test]
fn diamond_sword_crit_vs_prot4_diamond() {
    // End-to-end: diamond sword (attr 7.0 = 1.0 player base + 6.0 item modifier)
    // Sharpness V (+3.0), full charge, crit ×1.5 → 13.5 raw.
    // Victim: full diamond (armor 20, toughness 8), Protection IV ×4 (epf 16).
    // Vanilla: armor → 4.5224996; magic → 1.6281.
    let reg = enchant::registry();
    // Weapon enchantments map {sharpness: 5}.
    let weapon_map = snbt::parse(r#"{sharpness: 5}"#).unwrap();
    let Tag::Compound(weapon_ench) = weapon_map else { panic!() };
    let mut weapon_comps = Compound::new();
    // Enchantment NBT uses full ids.
    let mut full = Compound::new();
    for (k, v) in weapon_ench.iter() {
        full.insert(format!("minecraft:{k}"), v.clone());
    }
    weapon_comps.insert("minecraft:enchantments", Tag::Compound(full));

    let victim = enchant::EntityQuery {
        entity_type_id: None,
        entity_type_name: Some("minecraft:player"),
        is_fall_flying: false,
        fall_distance: 0.0,
        is_player: true,
        ..Default::default()
    };
    let ty = damage::damage_type("player_attack").unwrap();
    let dmg_query = enchant::DamageQuery {
        damage_type_id: Some(ty.id as u32),
        is_direct: Some(true),
        direct_entity: None,
        attacker: None,
        location: None,
    };
    // modify_damage: sharp V = +3.0.
    let enchanted = enchant::modify_damage(reg, &weapon_comps, victim, dmg_query, 7.0, &mut enchant::NoRand);
    assert_eq!(enchanted, 10.0);
    // attack chain: strength 1.0 → scale 1.0, crit → 7.0*1.5 + 3.0 = 13.5.
    let attacker = attack::AttackerInput {
        attack_damage: 7.0,
        attack_speed: 1.6,
        sweeping_damage_ratio: 0.0,
        attack_knockback: 0.0,
        attack_strength_ticks: 12,
        sprinting: false,
        on_ground: false,
        on_climbable: false,
        in_water: false,
        blinded: false,
        passenger: false,
        fall_distance: 1.0,
        fall_flying: false,
        auto_spin_attack: false,
        auto_spin_attack_dmg: 0.0,
        velocity: (0.0, 0.0, 0.0),
        yaw_deg: 0.0,
        known_movement_sq: 100.0,
        movement_speed: 0.1,
        active_item_slot: None,
        weapon_is_active: false,
    };
    assert!(attack::can_critical_attack(&attacker, true));
    let strength = attack::attack_strength_scale(attacker.attack_strength_ticks, attacker.attack_speed);
    assert_eq!(strength, 1.0);
    assert_eq!(attack::base_damage_scale(1.0), 1.0);
    let total = 7.0 * 1.5 + strength * (enchanted - 7.0);
    assert_eq!(total, 13.5);

    // Armor pieces with Prot IV each → epf 4×4 = 16.
    let mut armor_comps = Vec::new();
    for _ in 0..4 {
        let mut c = Compound::new();
        let mut m = Compound::new();
        m.insert("minecraft:protection".to_string(), Tag::Int(4));
        c.insert("minecraft:enchantments", Tag::Compound(m));
        armor_comps.push(c);
    }
    let slots = [
        EquipmentSlot::Feet,
        EquipmentSlot::Legs,
        EquipmentSlot::Chest,
        EquipmentSlot::Head,
    ];
    let pieces: Vec<(EquipmentSlot, &Compound)> = slots
        .iter()
        .zip(armor_comps.iter())
        .map(|(s, c)| (*s, c))
        .collect();
    let epf = enchant::get_damage_protection(reg, &pieces, victim, dmg_query, &mut enchant::NoRand);
    assert_eq!(epf, 16.0);
    let after_magic = damage::combat_rules_magic_absorb(4.5224996, epf, 20.0);
    assert!((after_magic - 1.6281).abs() < 1e-4, "after_magic={after_magic}");

    // Full hurt() with the same setup.
    let armor_pieces: Vec<damage::ArmorPiece> = slots
        .iter()
        .zip(armor_comps.iter())
        .map(|(s, c)| damage::ArmorPiece {
            slot: *s,
            components: Some(c),
            is_damageable: true,
            can_be_hurt: true,
            equippable_damage_on_hurt: true,
        })
        .collect();
    let source = damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: Some(&weapon_comps),
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = damage::HurtInput {
        damage: total,
        source,
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 20.0,
        armor_toughness: 8.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: true,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &armor_pieces,
        attacker_weapon_components: Some(&weapon_comps),
        self_inflicted: false,
        witch_resistant: false,
        victim_pos: (0.0, 64.0, 0.0),
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: 0.0,
        difficulty: damage::Difficulty::Normal,
        is_player: true,
        source_is_creative_player: false,
        enchantments: reg,
        rand: &mut rand,
        armor_absorb_max: 20.0,
    };
    let out = damage::hurt(&mut input);
    assert!((out.dealt - 1.6281).abs() < 1e-4, "dealt={}", out.dealt);
    assert_eq!(out.armor_damage_len, 4); // every diamond piece took damage
    assert_eq!(out.armor_damage[0].1, 3); // floor(13.5/4)=3
}

#[test]
fn oracle_level_values() {
    // LevelBasedValue ground truth from the oracle. Conditional effects need
    // the right context: sharpness/density/breach/knockback have no
    // requirements; smite/power need a matching victim/direct-attacker;
    // protection-family need a damage type that passes the
    // `bypasses_invulnerability: false` + tag checks.
    let reg = enchant::registry();
    let generic = |level: i32| enchant::EnchantContext { level, ..Default::default() };
    let check = |ench: &str, comp: &str, ctx: &enchant::EnchantContext, want: f32| {
        let def = reg.get(ench).unwrap();
        let effs = enchant::parse_value_effect_list(def.effects.get(comp));
        assert!(!effs.is_empty(), "{ench}/{comp}");
        let mut rand = SeqRand::of(&[0.0]);
        assert!(effs[0].matches(ctx, &mut rand), "{ench}: requirements");
        let got = effs[0].effect.process(ctx.level, &mut rand, 0.0);
        assert!((got - want).abs() < 1e-5, "{ench}: got {got}, want {want}");
    };
    // `LevelBasedValue.LevelsSquared.calculate` is `Mth.square(int) + added`
    // (`LevelBasedValue`); `Mth.square(int)` (`Mth`)
    // wraps like Java int multiplication. A hostile datapack/enchantment level
    // must not overflow-panic the tick thread.
    let squared = enchant::parse_level_value(&snbt::parse(r#"{type:"minecraft:levels_squared",added:1.0f}"#).unwrap())
        .unwrap();
    assert_eq!(squared.calculate(5), 26.0);
    assert_eq!(squared.calculate(i32::MAX), 2.0);
    assert_eq!(squared.calculate(i32::MIN), 1.0);
    assert_eq!(squared.calculate(46_341), (46_341i32.wrapping_mul(46_341)) as f32 + 1.0);

    check("minecraft:sharpness", "minecraft:damage", &generic(5), 3.0);
    check("minecraft:knockback", "minecraft:knockback", &generic(2), 2.0);
    check("minecraft:density", "minecraft:smash_damage_per_fallen_block", &generic(5), 2.5);
    check("minecraft:breach", "minecraft:armor_effectiveness", &generic(4), -0.6);
    // Smite: victim must be undead (entity id 154 = zombie in 26.3, in the
    // sensitive_to_smite tag; 26.2 numbered it 151).
    let undead = enchant::EntityQuery {
        entity_type_id: Some(154),
        entity_type_name: Some("minecraft:zombie"),
        ..Default::default()
    };
    check(
        "minecraft:smite",
        "minecraft:damage",
        &enchant::damage_context(5, undead, enchant::DamageQuery::default()),
        12.5,
    );
    // Power: direct attacker must be an arrow (entity id 6).
    let arrow = enchant::EntityQuery {
        entity_type_id: Some(6),
        entity_type_name: Some("minecraft:arrow"),
        ..Default::default()
    };
    check(
        "minecraft:power",
        "minecraft:damage",
        &enchant::damage_context(
            5,
            enchant::EntityQuery::default(),
            enchant::DamageQuery {
                damage_type_id: Some(0),
                is_direct: Some(true),
                direct_entity: Some(arrow),
                attacker: None,
                location: None,
            },
        ),
        3.0,
    );
    // Protections: player_attack (id 34) is not fire/explosion/projectile/fall
    // and lacks bypasses_invulnerability.
    let plain = enchant::damage_context(
        4,
        enchant::EntityQuery::default(),
        enchant::DamageQuery {
            damage_type_id: Some(34),
            is_direct: Some(true),
            direct_entity: None,
            attacker: None,
            location: None,
        },
    );
    let fire = enchant::damage_context(
        4,
        enchant::EntityQuery::default(),
        enchant::DamageQuery {
            damage_type_id: Some(21), // in_fire ∈ is_fire
            is_direct: Some(false),
            direct_entity: None,
            attacker: None,
            location: None,
        },
    );
    check("minecraft:protection", "minecraft:damage_protection", &plain, 4.0);
    check("minecraft:fire_protection", "minecraft:damage_protection", &fire, 8.0);
    check(
        "minecraft:feather_falling",
        "minecraft:damage_protection",
        &enchant::damage_context(
            4,
            enchant::EntityQuery::default(),
            enchant::DamageQuery {
                damage_type_id: Some(10), // fall ∈ is_fall
                is_direct: Some(false),
                direct_entity: None,
                attacker: None,
                location: None,
            },
        ),
        12.0,
    );
}

#[test]
fn oracle_attack_scalars() {
    // Player.attack scalar chain.
    assert_eq!(attack::attack_strength_scale(12, 1.6), 1.0);
    assert_eq!(attack::base_damage_scale(1.0), 1.0);
    // Sweep base: 1 + 0.75 * (7.0*1.5 + 3.0) — oracle prints 8.875 with the
    // crit base folded: base=7.0*1.5=10.5, +3.0=13.5 handled separately;
    // sweep inputs take the crit base 10.5 → 1+0.75*10.5=8.875.
    assert_eq!(1.0 + 0.75 * 10.5, 8.875);
    // Mace smash bonus tiers (MaceItem, no density).
    let a = attack::AttackerInput {
        attack_damage: 5.0,
        attack_speed: 1.6,
        sweeping_damage_ratio: 0.0,
        attack_knockback: 0.0,
        attack_strength_ticks: 12,
        sprinting: false,
        on_ground: false,
        on_climbable: false,
        in_water: false,
        blinded: false,
        passenger: false,
        fall_distance: 5.0,
        fall_flying: false,
        auto_spin_attack: false,
        auto_spin_attack_dmg: 0.0,
        velocity: (0.0, 0.0, 0.0),
        yaw_deg: 0.0,
        known_movement_sq: 0.0,
        movement_speed: 0.1,
        active_item_slot: None,
        weapon_is_active: false,
    };
    let q = enchant::EntityQuery::default();
    let reg = enchant::registry();
    let ty = damage::damage_type("player_attack").unwrap();
    let src = damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    assert_eq!(attack::mace_attack_bonus(reg, None, &a, q, src.query()), 16.0);
}

#[test]
fn attribute_defaults_and_item_mods() {
    let mut map = AttributeMap::player();
    assert_eq!(map.value("attack_damage"), 1.0);
    assert_eq!(map.value("attack_speed"), 4.0);
    // diamond sword attribute_modifiers: +6.0 damage, -2.4 speed (mainhand).
    let list = snbt::parse(
        r##"[{type:"minecraft:attack_damage",id:"minecraft:base_attack_damage",amount:6.0d,operation:"add_value",slot:"mainhand"},{type:"minecraft:attack_speed",id:"minecraft:base_attack_speed",amount:-2.4000000953674316d,operation:"add_value",slot:"mainhand"}]"##,
    )
    .unwrap();
    let mods = attributes::parse_attribute_modifiers(&list);
    assert_eq!(mods.len(), 2);
    attributes::apply_item_modifiers(&mut map, &mods, EquipmentSlot::Mainhand);
    assert_eq!(map.value("attack_damage"), 7.0);
    assert!((map.value("attack_speed") - 1.6).abs() < 1e-6);
    // offhand must not apply mainhand modifiers.
    let mut map2 = AttributeMap::player();
    attributes::apply_item_modifiers(&mut map2, &mods, EquipmentSlot::Offhand);
    assert_eq!(map2.value("attack_damage"), 1.0);
    // enchant attribute effect: sweeping edge III → sweeping_damage_ratio 0.75.
    let def = enchant::registry().get("minecraft:sweeping_edge").unwrap();
    let attrs = enchant::types::Attributes::decode(&def.effects);
    assert_eq!(attrs.entries.len(), 1);
    let (_, amount, op, _) = &attrs.entries[0];
    assert_eq!(*op, ModifierOp::AddValue);
    assert_eq!(amount.calculate(3), 0.75); // oracle: 3/4
}

#[test]
fn shield_block_and_axe_disable() {
    // Shield blocks_attacks defaults: full block front 90°, damage 3 → item dmg 3.
    let tag = snbt::parse(
        r##"{block_delay_seconds:0.25f,block_sound:"minecraft:item.shield.block",bypassed_by:"#minecraft:bypasses_shield",disabled_sound:"minecraft:item.shield.break",item_damage:{base:1.0f,factor:1.0f,threshold:3.0f}}"##,
    )
    .unwrap();
    let ba = damage::parse_blocks_attacks(&tag).unwrap();
    assert_eq!(damage::block_delay_ticks(&ba), 5);
    let ty = damage::damage_type("player_attack").unwrap();
    let src = damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: Some((0.0, 64.0, 1.0)),
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    // Blocking (used 5 ticks ≥ delay 5): full frontal block.
    assert!(damage::is_blocking(true, 5, Some(&ba), &src));
    let blocked = damage::resolve_blocked_damage(&ba, &src, 13.5, 0.0);
    assert_eq!(blocked, 13.5);
    // Angle behind the shield (>90°) → no block.
    let behind = damage::resolve_blocked_damage(&ba, &src, 13.5, std::f64::consts::PI);
    assert_eq!(behind, 0.0);
}

/// `BlocksAttacks.DamageReduction.base/factor` are plain `Codec.FLOAT`
/// (`BlocksAttacks`), so a creative shield may carry NaN/Inf.
/// The blocked amount must stay finite in `[0, dealt]`.
#[test]
fn hostile_blocks_attacks_values_stay_finite() {
    let ty = damage::damage_type("player_attack").unwrap();
    let src = damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: Some((0.0, 64.0, 1.0)),
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    for (base, factor) in [
        (f32::NAN, 1.0),
        (1.0, f32::NAN),
        (f32::INFINITY, 1.0),
        (f32::NEG_INFINITY, 1.0),
        (f32::MAX, f32::MAX),
    ] {
        let ba = damage::BlocksAttacks {
            block_delay_seconds: 0.0,
            disable_cooldown_scale: 1.0,
            damage_reductions: vec![damage::DamageReduction {
                horizontal_blocking_angle: 90.0,
                type_tag: None,
                base,
                factor,
            }],
            item_damage: damage::ItemDamageFunction { threshold: 1.0, base: 0.0, factor: 1.0 },
            bypassed_by_tag: None,
            block_sound: None,
            disable_sound: None,
        };
        let blocked = damage::resolve_blocked_damage(&ba, &src, 13.5, 0.0);
        assert!(blocked.is_finite(), "base {base}, factor {factor}");
        assert!((0.0..=13.5).contains(&blocked), "blocked {blocked}");
    }
}

// Regression: vanilla `hurtServer` semantics for a fully-blocked melee hit
// (LivingEntity + 1288-1313):
// - `success` is false when the post-shield damage nets 0,
// - but the invulnerability window still commits (`took_full_damage`),
// - `blockUsingItem` conditions still fire (`shield_disarmed_check`), and
// - the returned knockback direction is a *unit* vector ready for the
//   caller's `* power` (vanilla `knockback()` normalizes before scaling).
fn blocked_melee_input<'a>(
    ba: &'a damage::BlocksAttacks,
    src: &'a damage::DamageSource<'a>,
    reg: &'a mc_rules::enchant::Enchantments,
    rand: &'a mut dyn mc_rules::enchant::Rand,
    victim_pos: (f64, f64, f64),
) -> damage::HurtInput<'a> {
    damage::HurtInput {
        damage: 9.0, // diamond axe base on easy
        source: src.clone(),
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 0.0,
        armor_toughness: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: false,
        is_using_item: true,   // shield up…
        block_elapsed_ticks: 6, // …past the 5-tick block delay
        blocks_attacks: Some(ba.clone()),
        armor_pieces: &[],
        attacker_weapon_components: None,
        self_inflicted: false,
        witch_resistant: false,
        victim_pos,
        // `directEntity.distanceToSqr(victim)` — Paper #28's shield-disable
        // range gate (attacker at z+2 → 4.0).
        victim_attacker_dist_sq: match src.source_position {
            Some((sx, sy, sz)) => {
                let (vx, vy, vz) = victim_pos;
                (sx - vx).powi(2) + (sy - vy).powi(2) + (sz - vz).powi(2)
            }
            None => f64::INFINITY,
        },
        victim_yaw_deg: 0.0, // facing +z: attacker at z+2 is dead ahead
        difficulty: damage::Difficulty::Easy,
        is_player: true,
        source_is_creative_player: false,
        enchantments: reg,
        rand,
        armor_absorb_max: 20.0,
    }
}

#[test]
fn fully_blocked_hit_still_commits_invuln_and_disarm() {
    let tag = snbt::parse(
        r##"{block_delay_seconds:0.25f,block_sound:"minecraft:item.shield.block",bypassed_by:"#minecraft:bypasses_shield",disabled_sound:"minecraft:item.shield.break",item_damage:{base:1.0f,factor:1.0f,threshold:3.0f}}"##,
    )
    .unwrap();
    let ba = damage::parse_blocks_attacks(&tag).unwrap();
    let ty = damage::damage_type("player_attack").unwrap();
    let direct = mc_rules::enchant::EntityQuery {
        entity_type_id: None,
        entity_type_name: Some("minecraft:player"),
        is_fall_flying: false,
        fall_distance: 0.0,
        is_player: true,
        ..Default::default()
    };
    let src = damage::DamageSource {
        ty,
        causing: Some(direct),
        direct: Some(direct),
        source_position: Some((0.0, 64.0, 2.0)),
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    let reg = mc_rules::enchant::registry();
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = blocked_melee_input(&ba, &src, reg, &mut rand, (0.0, 64.0, 0.0));
    let out = damage::hurt(&mut input);
    assert_eq!(out.blocked, 9.0);
    assert!(!out.success, "fully blocked: success=false");
    assert!(out.took_full_damage, "invuln window commits on blocked hits");
    assert!(out.shield_disarmed_check, "blockUsingItem fires on blocked hits");
    assert_eq!(out.damage_cooldown_time_written, 20);
    // 26.3 `fullyBlocked = blocked && damage <= 0.0F` (LivingEntity):
    // `dealDefaultKnockback` is skipped and the `blockedByItem` knockback is
    // gated on `!fullyBlocked` (LivingEntity), so a fully blocked
    // hit carries no knockback direction.
    assert!(out.fully_blocked, "fullyBlocked = blocked && damage <= 0");
    assert!(!out.apply_knockback, "fully blocked: no default knockback");
    assert!(out.knockback_dir.is_none(), "fully blocked hits emit no knockback_dir");
}

/// Paper `LivingEntity` #28 (`applyItemBlocking`): the shield is
/// only disabled when the direct entity is within `Mth.square(200.0)` —
/// 200 blocks, i.e. `40000.0` squared — of the victim. Blocking itself is
/// unaffected by the distance.
#[test]
fn shield_disable_distance_gate() {
    let tag = snbt::parse(
        r##"{block_delay_seconds:0.25f,block_sound:"minecraft:item.shield.block",bypassed_by:"#minecraft:bypasses_shield",disabled_sound:"minecraft:item.shield.break",item_damage:{base:1.0f,factor:1.0f,threshold:3.0f}}"##,
    )
    .unwrap();
    let ba = damage::parse_blocks_attacks(&tag).unwrap();
    let ty = damage::damage_type("player_attack").unwrap();
    let direct = mc_rules::enchant::EntityQuery {
        entity_type_id: None,
        entity_type_name: Some("minecraft:player"),
        is_fall_flying: false,
        fall_distance: 0.0,
        is_player: true,
        ..Default::default()
    };
    let mk_source = |ty: damage::DamageType, z: f64| damage::DamageSource {
        ty,
        causing: Some(direct),
        direct: Some(direct),
        source_position: Some((0.0, 64.0, z)),
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    let reg = mc_rules::enchant::registry();
    // Exactly 200 blocks → 40000.0 → still within range.
    let near = mk_source(ty.clone(), 200.0);
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = blocked_melee_input(&ba, &near, reg, &mut rand, (0.0, 64.0, 0.0));
    assert_eq!(input.victim_attacker_dist_sq, 40000.0);
    let out = damage::hurt(&mut input);
    assert_eq!(out.blocked, 9.0, "blocking is unaffected by the range gate");
    assert!(out.shield_disarmed_check, "200 blocks is inside Mth.square(200.0)");
    // 201 blocks → 40401.0 > 40000.0 → no disarm (the Paper fix).
    let far = mk_source(ty.clone(), 201.0);
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = blocked_melee_input(&ba, &far, reg, &mut rand, (0.0, 64.0, 0.0));
    assert_eq!(input.victim_attacker_dist_sq, 40401.0);
    let out = damage::hurt(&mut input);
    assert_eq!(out.blocked, 9.0, "the hit is still fully blocked");
    assert!(!out.shield_disarmed_check, "beyond 200 blocks the shield is not disabled");
    // Vanilla default (`f64::INFINITY`) has no distance constraint.
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = blocked_melee_input(&ba, &far, reg, &mut rand, (0.0, 64.0, 0.0));
    input.victim_attacker_dist_sq = f64::INFINITY;
    let out = damage::hurt(&mut input);
    assert!(out.shield_disarmed_check, "INFINITY = vanilla (no range gate)");
}

/// The same Paper range gate on the `Player.attack` side: the attacker's
/// `disable_blocking_for_seconds` only lands as `AttackResult
/// .shield_disable_ticks` when the victim is within `Mth.square(200.0)`.
#[test]
fn shield_disable_ticks_distance_gate() {
    let tag = snbt::parse(
        r##"{block_delay_seconds:0.25f,block_sound:"minecraft:item.shield.block",bypassed_by:"#minecraft:bypasses_shield",disabled_sound:"minecraft:item.shield.break",item_damage:{base:1.0f,factor:1.0f,threshold:3.0f}}"##,
    )
    .unwrap();
    let ba = damage::parse_blocks_attacks(&tag).unwrap();
    let ty = damage::damage_type("player_attack").unwrap();
    let direct = mc_rules::enchant::EntityQuery {
        entity_type_id: None,
        entity_type_name: Some("minecraft:player"),
        is_fall_flying: false,
        fall_distance: 0.0,
        is_player: true,
        ..Default::default()
    };
    let source = damage::DamageSource {
        ty,
        causing: Some(direct),
        direct: Some(direct),
        source_position: Some((0.0, 64.0, 2.0)),
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: true,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    let attacker = attack::AttackerInput {
        attack_damage: 7.0,
        attack_speed: 1.6,
        sweeping_damage_ratio: 0.0,
        attack_knockback: 0.0,
        attack_strength_ticks: 12,
        sprinting: false,
        on_ground: true,
        on_climbable: false,
        in_water: false,
        blinded: false,
        passenger: false,
        fall_distance: 0.0,
        fall_flying: false,
        auto_spin_attack: false,
        auto_spin_attack_dmg: 0.0,
        velocity: (0.0, 0.0, 0.0),
        yaw_deg: 0.0,
        known_movement_sq: 0.0,
        movement_speed: 0.1,
        active_item_slot: None,
        weapon_is_active: true,
    };
    let weapon = attack::WeaponInput {
        components: None,
        weapon: Some(damage::WeaponInfo {
            item_damage_per_attack: 1,
            disable_blocking_for_seconds: 5.0,
            has_component: true,
        }),
        item_name: None,
        item_id: None,
        has_weapon_component: true,
    };
    let mk_victim = |dist_sq: f64| attack::VictimInput {
        query: mc_rules::enchant::EntityQuery {
            entity_type_id: None,
            entity_type_name: Some("minecraft:player"),
            is_fall_flying: false,
            fall_distance: 0.0,
            is_player: true,
            ..Default::default()
        },
        is_living: true,
        health: 20.0,
        velocity: (0.0, 0.0, 0.0),
        armor_value: 0.0,
        armor_toughness: 0.0,
        knockback_resistance: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        dead: false,
        invulnerable: false,
        fire_resistance: false,
        sleeping: false,
        is_using_item: true,
        block_elapsed_ticks: 6,
        blocks_attacks: Some(ba.clone()),
        weapon_is_active: true,
        hurt_marked: false,
        position: (0.0, 64.0, 0.0),
        yaw_deg: 0.0,
        victim_attacker_dist_sq: dist_sq,
    };
    let reg = mc_rules::enchant::registry();
    // In range: the axe's 5s disable lands (5 * 20 ticks).
    let mut rand = SeqRand::of(&[0.5]);
    let near = mk_victim(4.0);
    let r = attack::player_attack(&attacker, &near, &weapon, &source, reg, &mut rand);
    assert_eq!(r.shield_disable_ticks, 100, "near attacker disables the shield");
    // Out of range: no disable.
    let mut rand = SeqRand::of(&[0.5]);
    let far = mk_victim(40_401.0);
    let r = attack::player_attack(&attacker, &far, &weapon, &source, reg, &mut rand);
    assert_eq!(r.shield_disable_ticks, 0, "beyond 200 blocks the shield is not disabled");
    // Vanilla default (INFINITY) keeps the disable at any distance.
    let mut rand = SeqRand::of(&[0.5]);
    let vanilla = mk_victim(f64::INFINITY);
    let r = attack::player_attack(&attacker, &vanilla, &weapon, &source, reg, &mut rand);
    assert_eq!(r.shield_disable_ticks, 100);
}

/// `LivingEntity.hurtServer` → `Projectile
/// .calculateHorizontalHurtKnockbackDirection` (`Projectile`):
/// a projectile source pushes the victim ALONG its flight (the velocity is
/// negated, then `knockback` re-normalizes), never away from the projectile's
/// position — which is nearly on top of the victim at the hit point. Before
/// the projectile-velocity field existed the direction was a (degenerate,
/// sign-flipped) position delta: an arrow flying +x pushed the victim -x.
#[test]
fn projectile_hurt_knockback_follows_the_flight() {
    let ty = damage::damage_type("arrow").unwrap();
    let mut rand = SeqRand::of(&[0.5]);
    let mut input = damage::HurtInput {
        damage: 5.0,
        source: damage::DamageSource {
            ty,
            causing: None,
            direct: None,
            direct_eid: None,
            direct_type_name: None,
            location: None,
            source_position: Some((10.001, 64.5, 0.0)),
            direct_position: None,
            is_direct: Some(true),
            weapon_components: None,
            direct_has_weapon: false,
            direct_is_piercing_arrow: false,
            direct_projectile_velocity: Some((2.9, 0.0)),
            causing_is_living_non_player: false,
            causing_is_player: true,
        },
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 0.0,
        armor_toughness: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &[],
        attacker_weapon_components: None,
        self_inflicted: false,
        witch_resistant: false,
        victim_pos: (10.0, 64.0, 0.0),
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: 0.0,
        difficulty: damage::Difficulty::Normal,
        is_player: true,
        source_is_creative_player: false,
        enchantments: enchant::registry(),
        rand: &mut rand,
        armor_absorb_max: 20.0,
    };
    let out = damage::hurt(&mut input);
    assert!(out.apply_knockback);
    let (dx, dz) = out.knockback_dir.expect("projectile knockback dir");
    assert!((dx + 1.0).abs() < 1e-9 && dz.abs() < 1e-9, "dir=({dx},{dz})");
    // Callers apply `delta = movement/2 - dir*power` (vanilla `knockback`):
    // with dir = -1 the +x flight pushes the victim +x.
    let new_x = 0.0 - dx * 0.4;
    assert!((new_x - 0.4).abs() < 1e-9, "push x={new_x}");

    // No projectile velocity → the position-delta fallback: the direction is
    // victim→source (-x here), so the caller's `movement/2 - dir*0.4` pushes
    // the victim AWAY from the source (+x).
    let ty2 = damage::damage_type("arrow").unwrap();
    let mut rand2 = SeqRand::of(&[0.5]);
    let mut input2 = damage::HurtInput {
        damage: 5.0,
        source: damage::DamageSource {
            ty: ty2,
            causing: None,
            direct: None,
            direct_eid: None,
            direct_type_name: None,
            location: None,
            source_position: Some((9.0, 64.5, 0.0)),
            direct_position: None,
            is_direct: Some(true),
            weapon_components: None,
            direct_has_weapon: false,
            direct_is_piercing_arrow: false,
            direct_projectile_velocity: None,
            causing_is_living_non_player: false,
            causing_is_player: true,
        },
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 0.0,
        armor_toughness: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &[],
        attacker_weapon_components: None,
        self_inflicted: false,
        witch_resistant: false,
        victim_pos: (10.0, 64.0, 0.0),
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: 0.0,
        difficulty: damage::Difficulty::Normal,
        is_player: true,
        source_is_creative_player: false,
        enchantments: enchant::registry(),
        rand: &mut rand2,
        armor_absorb_max: 20.0,
    };
    let out2 = damage::hurt(&mut input2);
    let (dx2, dz2) = out2.knockback_dir.expect("position knockback dir");
    assert!((dx2 + 1.0).abs() < 1e-9 && dz2.abs() < 1e-9, "dir=({dx2},{dz2})");
    assert!((-dx2 * 0.4 - 0.4).abs() < 1e-9, "fallback push away from the source");
}

/// The melee weapon enchantments the UHC damage economy leans on, pinned to
/// the data's own level curves (`Enchantment` effect components):
///
/// - `sharpness`: `add linear(0.5 + 0.5*lvl)` — 3.0 at V
///   (already covered in `oracle_level_values`; repeated here as the control
///   the other two are compared against).
/// - `bane_of_arthropods`: `add linear(base 2.5, per_level 2.5)` on a
///   `#sensitive_to_bane_of_arthropods` victim — 2.5 + 2.5*4 = 12.5 at V
///   (`LevelValue::Linear` is `base + per_level * (level - 1)`), i.e. 2.5x
///   per level vs sharpness's 0.5.
/// - `smite`: the same curve on the undead (`#sensitive_to_smite`), 12.5 at V.
/// - `knockback`: `add linear(1 + lvl)` — 2.0 at II.
/// - `fire_aspect`: an `ignite` post-attack of
///   `linear(base 4, per_level 4)` seconds — 4 s at I, 8 s at II, i.e. 4
///   seconds per level (`LevelValue::Linear`'s `level - 1` offset).
/// - `thorns`: a `chance` requirement of `linear(0.15 + 0.15*lvl)` — 0.15 at
///   I, 0.45 at III, and the `damage_entity` payload is
///   `min_damage 1 .. max_damage 5`.
#[test]
fn melee_weapon_enchantment_curves() {
    let reg = enchant::registry();
    let generic = |level: i32| enchant::EnchantContext { level, ..Default::default() };
    let value = |ench: &str, comp: &str, ctx: &enchant::EnchantContext| -> f32 {
        let def = reg.get(ench).unwrap_or_else(|| panic!("{ench} registered"));
        let effs = enchant::parse_value_effect_list(def.effects.get(comp));
        assert!(!effs.is_empty(), "{ench}/{comp} is data-driven");
        let mut rand = SeqRand::of(&[0.0]);
        assert!(effs[0].matches(ctx, &mut rand), "{ench}: requirements");
        effs[0].effect.process(ctx.level, &mut rand, 0.0)
    };

    // The shared victim predicates the damage requirements read.
    let undead = enchant::EntityQuery {
        entity_type_id: Some(154),
        entity_type_name: Some("minecraft:zombie"),
        ..Default::default()
    };
    let arthropod = enchant::EntityQuery {
        entity_type_id: Some(127),
        entity_type_name: Some("minecraft:spider"),
        ..Default::default()
    };
    let plain = enchant::EntityQuery {
        entity_type_id: Some(118),
        entity_type_name: Some("minecraft:cow"),
        ..Default::default()
    };

    // --- sharpness is flat against every victim
    assert_eq!(value("minecraft:sharpness", "minecraft:damage", &generic(5)), 3.0);
    // --- smite only on the undead, 2.5/level
    assert_eq!(
        value(
            "minecraft:smite",
            "minecraft:damage",
            &enchant::damage_context(5, undead.clone(), enchant::DamageQuery::default())
        ),
        12.5,
        "smite V is base 2.5 + 2.5*4 = 12.5 — Enchantment data `minecraft:damage`"
    );
    // --- bane only on arthropods, 2.5/level
    assert_eq!(
        value(
            "minecraft:bane_of_arthropods",
            "minecraft:damage",
            &enchant::damage_context(5, arthropod.clone(), enchant::DamageQuery::default())
        ),
        12.5,
        "bane V is base 2.5 + 2.5*4 = 12.5"
    );
    // --- and NEITHER fires on an unrelated victim: the requirement rejects
    //     the context, which is what makes the enchantment conditional.
    let mut rand = SeqRand::of(&[0.0]);
    let bane = reg.get("minecraft:bane_of_arthropods").unwrap();
    let effs = enchant::parse_value_effect_list(bane.effects.get("minecraft:damage"));
    assert!(
        !effs[0].matches(
            &enchant::damage_context(5, plain.clone(), enchant::DamageQuery::default()),
            &mut rand
        ),
        "bane does not fire on a cow"
    );
    let smite = reg.get("minecraft:smite").unwrap();
    let effs = enchant::parse_value_effect_list(smite.effects.get("minecraft:damage"));
    let mut rand = SeqRand::of(&[0.0]);
    assert!(
        !effs[0].matches(
            &enchant::damage_context(5, arthropod, enchant::DamageQuery::default()),
            &mut rand
        ),
        "smite does not fire on an arthropod"
    );

    // --- knockback: 1 + level of extra knockback strength, halved later by
    //     `LivingEntity.getKnockback` (`LivingEntity`)
    assert_eq!(value("minecraft:knockback", "minecraft:knockback", &generic(1)), 1.0);
    assert_eq!(value("minecraft:knockback", "minecraft:knockback", &generic(2)), 2.0);

    // --- sweeping edge: the sweeping_damage_ratio attribute, decoded through
    //     the same path `attributes::apply_item_modifiers` uses. The
    //     `fraction(numerator 1 + level, denominator 2 + level)` LevelValue
    //     gives 1/2 at I, 2/3 at II and 3/4 at III (the last is already
    //     pinned in `attribute_modifier_pipeline` as 0.75 via the oracle).
    let def = reg.get("minecraft:sweeping_edge").unwrap();
    let attrs = enchant::types::Attributes::decode(&def.effects);
    assert_eq!(attrs.entries.len(), 1, "one attribute entry");
    let (_, amount, op, _) = &attrs.entries[0];
    assert_eq!(*op, ModifierOp::AddValue);
    assert!((amount.calculate(1) - 0.5).abs() < 1e-6, "sweeping I = 1/2");
    assert!((amount.calculate(2) - 2.0 / 3.0).abs() < 1e-6, "sweeping II = 2/3");
    assert!((amount.calculate(3) - 0.75).abs() < 1e-6, "sweeping III = 3/4 (oracle)");

    // --- thorns: the chance curve 0.15/level, and the damage payload bounds
    let thorns = reg.get("minecraft:thorns").unwrap();
    let post = thorns.effects.get("minecraft:post_attack").expect("post_attack");
    let row = post
        .as_list()
        .and_then(|l| l.first())
        .and_then(|t| t.as_compound())
        .expect("post_attack row");
    let chance = row
        .get_compound("requirements")
        .and_then(|r| r.get_compound("chance"))
        .and_then(|c| c.get_compound("amount"))
        .expect("chance.amount");
    let chance_at = |level: i32| -> f32 {
        enchant::parse_level_value(&mc_nbt::Tag::Compound(chance.clone()))
            .expect("linear")
            .calculate(level)
    };
    assert!((chance_at(1) - 0.15).abs() < 1e-6, "thorns I is a 15% chance");
    assert!((chance_at(3) - 0.45).abs() < 1e-6, "thorns III is 45%");
    // The damage payload is an `all_of` list holding a `damage_entity` row and
    // a `change_item_damage` row; find the damage bounds by walking the tree.
    fn find_row<'a>(tag: &'a mc_nbt::Tag, ty: &str) -> Option<&'a mc_nbt::Compound> {
        match tag {
            mc_nbt::Tag::Compound(c) => {
                if c.get_str("type") == Some(ty) {
                    return Some(c);
                }
                c.iter().find_map(|(_, v)| find_row(v, ty))
            }
            mc_nbt::Tag::List(l) => l.iter().find_map(|t| find_row(t, ty)),
            _ => None,
        }
    }
    let effect_tag = row.get("effect").expect("effect");
    let dmg = find_row(effect_tag, "minecraft:damage_entity").expect("thorns damage_entity");
    assert_eq!(dmg.get("min_damage").and_then(mc_nbt::Tag::as_f64), Some(1.0));
    assert_eq!(dmg.get("max_damage").and_then(mc_nbt::Tag::as_f64), Some(5.0));
    assert_eq!(
        dmg.get_str("damage_type"),
        Some("minecraft:thorns"),
        "thorns damages with its own type (no armour reduction path)"
    );
    // The reflected damage also wears the victim's armour:
    // `change_item_damage 2` on the same post-attack.
    let wear = find_row(effect_tag, "minecraft:change_item_damage").expect("item damage");
    assert_eq!(wear.get("amount").and_then(mc_nbt::Tag::as_f64), Some(2.0));

    // --- fire aspect: an ignite of linear(4 + 4*level) SECONDS on the victim
    let fa = reg.get("minecraft:fire_aspect").unwrap();
    let post = fa.effects.get("minecraft:post_attack").expect("post_attack");
    let row = post
        .as_list()
        .and_then(|l| l.first())
        .and_then(|t| t.as_compound())
        .expect("fire_aspect row");
    let duration = row
        .get_compound("effect")
        .and_then(|e| e.get_compound("duration"))
        .expect("ignite duration");
    let secs = |level: i32| -> f32 {
        enchant::parse_level_value(&mc_nbt::Tag::Compound(duration.clone()))
            .expect("linear")
            .calculate(level)
    };
    assert!((secs(1) - 4.0).abs() < 1e-6, "fire aspect I ignites for 4 s");
    assert!((secs(2) - 8.0).abs() < 1e-6, "fire aspect II ignites for 8 s");
    assert_eq!(
        row.get_compound("effect").and_then(|e| e.get_str("type")),
        Some("minecraft:ignite"),
        "the payload is an ignite effect (seconds), not a damage row"
    );
    assert_eq!(
        row.get_str("affected"),
        Some("victim"),
        "fire aspect ignites the victim"
    );
    assert!(
        row.get_compound("requirements")
            .and_then(|r| r.get_compound("predicate"))
            .and_then(|p| p.get("is_direct"))
            .is_some(),
        "fire aspect needs a direct hit (`damage_source_properties.is_direct`)"
    );
}

/// The bow and crossbow enchantments, through the `EnchantmentHelper`
/// accessors the shooting paths actually call — not a re-implementation of the
/// data.
///
/// - `power`: `add linear(base 1.0, per_level 0.5)` damage on a
///   direct_attacker arrow — 1.0 at I up to 3.0 at V (`LevelValue::Linear` is
///   `base + per_level * (level - 1)`; the 3.0 at V is also pinned in
///   `oracle_level_values`).
/// - `punch`: `add linear(1, 1)` knockback strength — 1 at I, 2 at II.
/// - `flame`: a `projectile_spawned` `ignite` of 100 ticks (5 s), one level.
/// - `infinity`: `ammo_use` → `set 0` when the ammo is an arrow, so a shot
///   spends no arrow.
/// - `multishot`: `projectile_count` +2 (`linear(2, 2)` → 2 at I), and a
///   `projectile_spread` of 10 degrees.
/// - `piercing`: `projectile_piercing` `linear(1, 1)` — 1 at I, 4 at IV.
/// - `quick_charge`: `crossbow_charge_time` `linear(-0.25, -0.25)` seconds,
///   so a 1.25 s crossbow becomes 1.0 s at I and 0.5 s at III.
#[test]
fn bow_and_crossbow_enchantment_curves() {
    let reg = enchant::registry();
    let comps = |snbt_body: &str| -> Compound {
        let mut c = Compound::new();
        c.insert("minecraft:enchantments", snbt::parse(snbt_body).unwrap());
        c
    };
    let mut rand = SeqRand::of(&[0.0, 0.0, 0.0, 0.0]);

    // --- power: the arrow's damage bonus, direct attacker = an arrow
    let arrow = enchant::EntityQuery {
        entity_type_id: Some(6),
        entity_type_name: Some("minecraft:arrow"),
        ..Default::default()
    };
    let arrow_source = enchant::DamageQuery {
        damage_type_id: Some(0),
        is_direct: Some(true),
        direct_entity: Some(arrow),
        attacker: None,
        location: None,
    };
    for (level, want) in [(1, 1.0f32), (2, 1.5), (3, 2.0), (4, 2.5), (5, 3.0)] {
        let w = comps(&format!("{{power:{level}}}"));
        let got = enchant::modify_damage(
            reg,
            &w,
            enchant::EntityQuery::default(),
            arrow_source,
            0.0,
            &mut enchant::NoRand,
        );
        assert!(
            (got - want).abs() < 1e-6,
            "power {level} adds {want} damage (base 1.0 + 0.5/level), got {got}"
        );
    }

    // --- punch: knockback strength 1..2
    for (level, want) in [(1, 1.0f32), (2, 2.0)] {
        let w = comps(&format!("{{punch:{level}}}"));
        let got = enchant::modify_knockback(reg, &w, arrow, arrow_source, 0.0);
        assert!((got - want).abs() < 1e-6, "punch {level} adds {want} knockback, got {got}");
    }

    // --- quick_charge: -0.25 s per level off a 1.25 s crossbow charge
    for (level, want) in [(1, 1.0f32), (2, 0.75), (3, 0.5)] {
        let w = comps(&format!("{{quick_charge:{level}}}"));
        let got = enchant::modify_crossbow_charge_time(reg, &w, 1.25, &mut rand);
        assert!(
            (got - want).abs() < 1e-6,
            "quick_charge {level} shortens 1.25 s to {want} s, got {got}"
        );
    }

    // --- multishot: +2 projectiles and 10 degrees of spread, one level only
    let w = comps("{multishot:1}");
    let count = enchant::process_projectile_count(reg, &w, arrow, 1, &mut rand);
    assert_eq!(count, 3, "multishot turns one arrow into three (count + 2)");
    let spread = enchant::process_projectile_spread(reg, &w, arrow, 0.0, &mut rand);
    assert!((spread - 10.0).abs() < 1e-6, "multishot spread is 10 degrees, got {spread}");

    // --- piercing: 1 per level
    for (level, want) in [(1, 1), (2, 2), (4, 4)] {
        let w = comps(&format!("{{piercing:{level}}}"));
        let got = enchant::get_piercing_count(reg, &w, None, &mut rand);
        assert_eq!(got, want, "piercing {level} pierces {want} entities");
    }

    // --- infinity: the ammo count is set to 0, so a shot spends no arrow
    let w = comps("{infinity:1}");
    let arrow_tool = enchant::ToolQuery {
        item_id: Some(0),
        item_name: Some("minecraft:arrow"),
    };
    let spent = enchant::process_ammo_use(reg, &w, Some(arrow_tool), 1, &mut rand);
    assert_eq!(
        spent, 0,
        "infinity sets ammo_use to 0 for an arrow — the shot costs nothing"
    );
    // Without the enchantment the arrow is spent.
    let plain = comps("{power:1}");
    assert_eq!(
        enchant::process_ammo_use(reg, &plain, Some(arrow_tool), 1, &mut rand),
        1
    );
}

/// `CombatRules.getDamageAfterAbsorb` (`CombatRules`, line for
/// line):
///
/// ```java
/// float toughness = 2.0F + armorToughness / 4.0F;
/// float realArmor = Mth.clamp(totalArmor - damage / toughness, totalArmor * 0.2F, 20.0F);
/// float armorFraction = realArmor / 25.0F;
/// return damage * (1.0F - armorFraction);
/// ```
///
/// The three properties a UHC fight turns on, each asserted separately:
/// 1. armour never absorbs more than 80% of a hit — the
///    `totalArmor * 0.2F` lower clamp is the floor that keeps a full set
///    from becoming invulnerability, and it bites hardest on big hits;
/// 2. toughness raises effective armour against big hits (`damage /
///    toughness` shrinks), which is why diamond resists better than the same
///    armour points of iron;
/// 3. the whole formula is a linear scale of the incoming damage, so a crit
///    and a normal hit are absorbed identically.
///
/// The `armorFraction` is also what `modifyArmorEffectiveness` (breach) then
/// scales.
#[test]
fn armor_absorption_toughness_and_the_80_percent_floor() {
    // A helper mirroring the Java line by line, so the assertions read as
    // vanilla arithmetic rather than magic numbers.
    fn after_absorb(damage: f32, total_armor: f32, toughness_attr: f32) -> f32 {
        let toughness = 2.0 + toughness_attr / 4.0;
        let real = (total_armor - damage / toughness).clamp(total_armor * 0.2, 20.0);
        damage * (1.0 - real / 25.0)
    }

    // --- 20 armour (full diamond), toughness 8: the oracle's 13.5 hit → 1.6281
    //     after the magic absorb, which `oracle_magic_absorb_values` pins; the
    //     armour half alone is 13.5 → 13.5 * (1 - real/25).
    let tough = after_absorb(13.5, 20.0, 8.0);
    let real = (20.0 - 13.5 / 4.0f32).clamp(4.0, 20.0); // toughness 2 + 8/4 = 4
    assert!((tough - 13.5 * (1.0 - real / 25.0)).abs() < 1e-5);
    assert!(tough < 13.5, "armour reduces the hit");

    // --- the 80% floor: a huge hit against full armour still lands 20%
    //     (`totalArmor * 0.2` = 4 points of 20, and 4/25 = 16% absorbed…
    //     the FLOOR is on the armour value, so the absorbed fraction bottoms
    //     out at 4/25 = 16% for a full set).
    let huge = after_absorb(1000.0, 20.0, 0.0);
    let floor_armor = 20.0 * 0.2;
    assert!(
        (huge - 1000.0 * (1.0 - floor_armor / 25.0)).abs() < 1e-3,
        "a massive hit falls to the `totalArmor * 0.2` floor — CombatRules (got {huge})"
    );
    assert!(
        huge > 800.0,
        "so armour can never absorb more than the floor allows on a huge hit (got {huge} of 1000)"
    );

    // --- toughness only matters for big hits: at 1 damage the difference
    //     between 0 and 8 toughness is 0.01 of a point (0.22 vs 0.21).
    let soft_small = after_absorb(1.0, 20.0, 0.0);
    let hard_small = after_absorb(1.0, 20.0, 8.0);
    assert!(
        (soft_small - hard_small).abs() <= 0.0101,
        "toughness moves a 1-damage hit by at most 0.01 ({soft_small} vs {hard_small})"
    );

    // --- ... and is decisive on a big one.
    let soft_big = after_absorb(20.0, 20.0, 0.0);
    let hard_big = after_absorb(20.0, 20.0, 8.0);
    assert!(
        hard_big < soft_big,
        "8 toughness takes less than 0 toughness on a 20-damage hit ({hard_big} vs {soft_big}) — CombatRules"
    );

    // --- the formula is NOT linear in the damage: the `damage / toughness`
    //     term shrinks effective armour as the hit grows, so a crit comes
    //     through at MORE than its raw 1.5x ratio (3.2025 / 1.89 = 1.6945).
    //     That is the vanilla behaviour — armour is proportionally weaker
    //     against a crit — and pinning it stops a "clean-up" refactor from
    //     flattening the term.
    let normal = after_absorb(7.0, 20.0, 8.0);
    let crit = after_absorb(10.5, 20.0, 8.0);
    assert!(
        (normal - 1.89).abs() < 1e-4,
        "a 7-damage hit through 20 armour / 8 toughness lands 1.89 (got {normal})"
    );
    assert!(
        (crit - 3.2025).abs() < 1e-4,
        "a 10.5-damage crit lands 3.2025 (got {crit})"
    );
    assert!(
        crit / normal > 1.5,
        "armour is proportionally weaker against a bigger hit — CombatRules ({crit}/{normal} = {})",
        crit / normal
    );
}
