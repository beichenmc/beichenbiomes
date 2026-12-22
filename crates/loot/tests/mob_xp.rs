//! `Mob.getBaseExperienceReward` for the chicken (`Chicken`): a jockey gives a flat 10 with no
//! `nextInt` draw, a plain chicken is `Animal`'s `1 + nextInt(3)` (`Animal`). The draws are the mob's
//! `RandomSource.nextInt(bound)` calls, so the test records the bounds asked for.
//!
//! The headless parity oracle cannot build a chicken (`chicken_variant` is a data-driven registry), so these two
//! branches are proved here instead of by `tools/parity/test_xp_parity.py`.

use mc_loot::{base_experience_reward, EntityInfo, LootContext};

#[test]
fn chicken_jockeys_give_ten_without_drawing() {
    let jockey = EntityInfo {
        type_name: Some("minecraft:chicken"),
        is_living: true,
        is_jockey: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&jockey),
        ..Default::default()
    };
    let mut draws = Vec::new();
    let xp = base_experience_reward("minecraft:chicken", &ctx, &mut |bound| {
        draws.push(bound);
        0
    });
    assert_eq!(xp, 10);
    assert!(draws.is_empty(), "a jockey draws nothing, drew {draws:?}");
}

#[test]
fn a_plain_chicken_is_one_plus_next_int_three() {
    let chicken = EntityInfo {
        type_name: Some("minecraft:chicken"),
        is_living: true,
        ..Default::default()
    };
    let ctx = LootContext {
        this_entity: Some(&chicken),
        ..Default::default()
    };
    let mut draws = Vec::new();
    let xp = base_experience_reward("minecraft:chicken", &ctx, &mut |bound| {
        draws.push(bound);
        2
    });
    assert_eq!(xp, 3);
    assert_eq!(draws, vec![3]);
}
