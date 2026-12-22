//! Hunger/food model — `FoodData` +
//! `FoodConstants` for vanilla 26.1.2.
//!
//! All the per-tick decisions are pure; world inputs (difficulty,
//! `natural_health_regeneration` gamerule — **false under Meetups**, "is the
//! player hurt") are supplied via [`FoodTickCtx`]. Exhaustion is driven by
//! `EXHAUSTION_*` constants from `FoodConstants`.

use crate::effects::DamageType;

/// `FoodConstants` (`world/food/FoodConstants`).
pub mod consts {
    /// `MAX_FOOD`.
    pub const MAX_FOOD: i32 = 20;
    /// `MAX_SATURATION`.
    pub const MAX_SATURATION: f32 = 20.0;
    /// `START_SATURATION` — default on a fresh `FoodData`.
    pub const START_SATURATION: f32 = 5.0;
    /// `SATURATION_FLOOR` (declared in vanilla, unused by `FoodData.tick`).
    pub const SATURATION_FLOOR: f32 = 2.5;
    /// `EXHAUSTION_DROP` — exhaustion quantum that consumes 1 saturation/food.
    pub const EXHAUSTION_DROP: f32 = 4.0;
    /// `EXHAUSTION_MAX` — `addExhaustion` clamp.
    pub const EXHAUSTION_MAX: f32 = 40.0;
    /// `HEALTH_TICK_COUNT` — slow regen / starvation interval.
    pub const HEALTH_TICK_COUNT: i32 = 80;
    /// `HEALTH_TICK_COUNT_SATURATED` — saturated fast regen interval.
    pub const HEALTH_TICK_COUNT_SATURATED: i32 = 10;
    /// `HEAL_LEVEL` — `foodLevel >= 18` enables slow regen.
    pub const HEAL_LEVEL: i32 = 18;
    /// `SPRINT_LEVEL` — `foodLevel > 6` enables sprinting.
    pub const SPRINT_LEVEL: i32 = 6;
    /// `STARVE_LEVEL` — `foodLevel <= 0` starves.
    pub const STARVE_LEVEL: i32 = 0;

    /// `FOOD_SATURATION_POOR`.
    pub const FOOD_SATURATION_POOR: f32 = 0.1;
    /// `FOOD_SATURATION_LOW`.
    pub const FOOD_SATURATION_LOW: f32 = 0.3;
    /// `FOOD_SATURATION_NORMAL`.
    pub const FOOD_SATURATION_NORMAL: f32 = 0.6;
    /// `FOOD_SATURATION_GOOD`.
    pub const FOOD_SATURATION_GOOD: f32 = 0.8;
    /// `FOOD_SATURATION_MAX`.
    pub const FOOD_SATURATION_MAX: f32 = 1.0;
    /// `FOOD_SATURATION_SUPERNATURAL`.
    pub const FOOD_SATURATION_SUPERNATURAL: f32 = 1.2;

    /// `EXHAUSTION_HEAL` — cost of one slow-regen 1.0 heal.
    pub const EXHAUSTION_HEAL: f32 = 6.0;
    /// `EXHAUSTION_JUMP` — per jump (non-sprint).
    pub const EXHAUSTION_JUMP: f32 = 0.05;
    /// `EXHAUSTION_SPRINT_JUMP` — per sprint jump.
    pub const EXHAUSTION_SPRINT_JUMP: f32 = 0.2;
    /// `EXHAUSTION_MINE` — per broken block.
    pub const EXHAUSTION_MINE: f32 = 0.005;
    /// `EXHAUSTION_ATTACK` — per attack.
    pub const EXHAUSTION_ATTACK: f32 = 0.1;
    /// `EXHAUSTION_WALK` — per meter walked.
    pub const EXHAUSTION_WALK: f32 = 0.0;
    /// `EXHAUSTION_CROUCH` — per meter crouched.
    pub const EXHAUSTION_CROUCH: f32 = 0.0;
    /// `EXHAUSTION_SPRINT` — per meter sprinted.
    pub const EXHAUSTION_SPRINT: f32 = 0.1;
    /// `EXHAUSTION_SWIM` — per meter swum (`swim`/underwater/water-walk stats).
    pub const EXHAUSTION_SWIM: f32 = 0.01;

    /// `FoodConstants.saturationByModifier(nutrition, modifier)` —
    /// `nutrition * modifier * 2`.
    #[inline]
    pub fn saturation_by_modifier(nutrition: i32, modifier: f32) -> f32 {
        nutrition as f32 * modifier * 2.0
    }
}

/// Vanilla difficulty (`world/Difficulty` ordinal semantics used by
/// starvation gating).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Difficulty {
    /// `PEACEFUL` — no hunger drain, no starvation damage, passive regen.
    Peaceful,
    /// `EASY` — starvation stops at 10 hp.
    Easy,
    /// `NORMAL` — starvation stops at 1 hp.
    Normal,
    /// `HARD` — starvation kills.
    Hard,
}

/// Everything `FoodData.tick` needs from the world each tick.
#[derive(Clone, Copy, Debug)]
pub struct FoodTickCtx {
    /// `level.getDifficulty()`.
    pub difficulty: Difficulty,
    /// `GameRules.NATURAL_HEALTH_REGENERATION` — **false in Meetups**.
    pub natural_health_regeneration: bool,
    /// `player.isHurt()` — `0 < health < max_health`.
    pub is_hurt: bool,
    /// `player.getHealth()`.
    pub health: f32,
}

/// What `tick` decided this tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FoodTickAction {
    /// Nothing.
    Nothing,
    /// `player.heal(amount)` — saturated fast regen `saturation_spent / 6`,
    /// or slow regen `1.0`.
    Heal(f32),
    /// `player.hurtServer(starve(), 1.0)` — starvation tick fired.
    Starve,
}

/// `FoodData` (`world/food/FoodData`) — the per-player hunger state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoodData {
    /// `foodLevel` 0..=20.
    pub food_level: i32,
    /// `saturationLevel`.
    pub saturation_level: f32,
    /// `exhaustionLevel`.
    pub exhaustion_level: f32,
    /// `tickTimer` — shared counter for the regen/starve branches.
    pub tick_timer: i32,
}

impl Default for FoodData {
    /// Vanilla constructor defaults (`FoodData`).
    fn default() -> Self {
        FoodData {
            food_level: consts::MAX_FOOD,
            saturation_level: consts::START_SATURATION,
            exhaustion_level: 0.0,
            tick_timer: 0,
        }
    }
}

impl FoodData {
    /// `FoodData.eat(nutrition, saturationModifier)` — the `saturation`
    /// parameter is the *modifier*, converted via
    /// `FoodConstants.saturationByModifier` (`FoodData`).
    pub fn eat_modifier(&mut self, nutrition: i32, saturation_modifier: f32) {
        self.add(nutrition, consts::saturation_by_modifier(nutrition, saturation_modifier));
    }

    /// `FoodData.eat(FoodProperties)` — `saturation` is already the absolute
    /// value stored in the component (`FoodData`).
    pub fn eat(&mut self, nutrition: i32, saturation: f32) {
        self.add(nutrition, saturation);
    }

    /// `FoodData.add` (`FoodData`) — food clamps 0..20; saturation
    /// clamps 0..food_level (cap tracks *current* food).
    fn add(&mut self, food: i32, saturation: f32) {
        // Java integer addition wraps (`FoodData`); a creative
        // client can send `nutrition: i32::MAX` because `FoodProperties`
        // accepts every NON_NEGATIVE_INT. Wrapping keeps vanilla's result
        // instead of panicking in debug. `saturation` is a plain
        // `Codec.FLOAT`, so NaN/Inf must clamp to a finite level.
        self.food_level = food.wrapping_add(self.food_level).clamp(0, consts::MAX_FOOD);
        self.saturation_level =
            crate::mth::clamp_finite(saturation + self.saturation_level, 0.0, self.food_level as f32);
    }

    /// `FoodData.hasEnoughFood` — `foodLevel > 6` (sprint gate).
    #[inline]
    pub fn has_enough_food(&self) -> bool {
        self.food_level as f32 > consts::SPRINT_LEVEL as f32
    }

    /// `FoodData.needsFood` — `foodLevel < 20` (can-eat gate).
    #[inline]
    pub fn needs_food(&self) -> bool {
        self.food_level < consts::MAX_FOOD
    }

    /// `FoodData.addExhaustion` (`FoodData`) — capped at 40.
    #[inline]
    pub fn add_exhaustion(&mut self, amount: f32) {
        self.exhaustion_level = (self.exhaustion_level + amount).min(consts::EXHAUSTION_MAX);
    }

    /// `Player.canEat(canAlwaysEat)` (`Player`).
    #[inline]
    pub fn can_eat(&self, can_always_eat: bool, invulnerable: bool) -> bool {
        invulnerable || can_always_eat || self.needs_food()
    }

    /// `FoodData.tick` exhaustion drain — the block before the regen
    /// branches (`FoodData`). Split out of [`Self::tick`] so the
    /// host can wrap the food-level write in `FoodLevelChangeEvent` (Paper
    /// `FoodData` #2 calls the event around
    /// `this.foodLevel = Math.max(this.foodLevel - 1, 0)`).
    ///
    /// Spends the exhaustion quantum and the saturation point itself;
    /// returns `true` when the *food level* must drop by one, which the
    /// caller applies (and may veto through the event).
    pub fn drain_exhaustion(&mut self, difficulty: Difficulty) -> bool {
        if self.exhaustion_level > consts::EXHAUSTION_DROP {
            self.exhaustion_level -= consts::EXHAUSTION_DROP;
            if self.saturation_level > 0.0 {
                self.saturation_level = (self.saturation_level - 1.0).max(0.0);
                return false;
            }
            return difficulty != Difficulty::Peaceful;
        }
        false
    }

    /// `FoodData.tick(ServerPlayer)` (`FoodData`).
    ///
    /// The exhaustion quantum drains saturation first, then hunger (never on
    /// peaceful) — call [`Self::drain_exhaustion`] first. Regen branches are
    /// gated by `natural_health_regeneration` — under Meetups (`false`) they
    /// never fire; starvation still runs. `Peaceful` also skips the food
    /// drain (saturation still drains).
    pub fn tick(&mut self, ctx: &FoodTickCtx) -> FoodTickAction {
        let natural_regen = ctx.natural_health_regeneration;
        if natural_regen
            && self.saturation_level > 0.0
            && ctx.is_hurt
            && self.food_level >= consts::MAX_FOOD
        {
            // Saturated fast regen: every 10 ticks spend up to 6 saturation,
            // heal proportionally.
            self.tick_timer += 1;
            if self.tick_timer >= consts::HEALTH_TICK_COUNT_SATURATED {
                let spent = self.saturation_level.min(consts::EXHAUSTION_HEAL);
                self.add_exhaustion(spent);
                self.tick_timer = 0;
                return FoodTickAction::Heal(spent / 6.0);
            }
        } else if natural_regen && self.food_level >= consts::HEAL_LEVEL && ctx.is_hurt {
            // Slow regen: every 80 ticks heal 1.0, cost 6 exhaustion.
            self.tick_timer += 1;
            if self.tick_timer >= consts::HEALTH_TICK_COUNT {
                self.add_exhaustion(consts::EXHAUSTION_HEAL);
                self.tick_timer = 0;
                return FoodTickAction::Heal(1.0);
            }
        } else if self.food_level <= consts::STARVE_LEVEL {
            self.tick_timer += 1;
            if self.tick_timer >= consts::HEALTH_TICK_COUNT {
                self.tick_timer = 0;
                // Starvation gate (FoodData): EASY stops at 10 hp,
                // NORMAL at 1 hp, HARD kills, PEACEFUL never (health>10 guard
                // plus hurtServer peaceful zeroing).
                let fires = ctx.health > 10.0
                    || ctx.difficulty == Difficulty::Hard
                    || (ctx.health > 1.0 && ctx.difficulty == Difficulty::Normal);
                if fires {
                    return FoodTickAction::Starve;
                }
                return FoodTickAction::Nothing;
            }
        } else {
            self.tick_timer = 0;
        }
        FoodTickAction::Nothing
    }

    /// The `starve` damage type for the [`FoodTickAction::Starve`] action.
    pub const STARVE_DAMAGE_TYPE: DamageType = DamageType::Starve;
}

/// `ServerPlayer.tickRegeneration` (`ServerPlayer`) — peaceful
/// bonus regen, independent of `FoodData.tick` but also gated by
/// `natural_health_regeneration`. Returns what happened this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeacefulRegen {
    /// Healed 1.0 hp this tick.
    pub healed: bool,
    /// Saturation bumped +1 this tick.
    pub saturation: bool,
    /// Food level bumped +1 this tick.
    pub food: bool,
}

/// `tickRegeneration` for `tick_count`, the player's `Entity.tickCount` (not the
/// server tick). Call once per player tick, before `FoodData::tick`
/// (`Player.aiStep` → `tickRegeneration`, `Player`). The `% 20` / `% 10`
/// cadence is inside (`ServerPlayer`). `LivingEntity.heal` only
/// acts while `health > 0` (`LivingEntity`); the guard below mirrors it.
pub fn tick_peaceful_regeneration(
    food: &mut FoodData,
    tick_count: i32,
    ctx: &FoodTickCtx,
    max_health: f32,
) -> PeacefulRegen {
    let mut out = PeacefulRegen::default();
    if ctx.difficulty == Difficulty::Peaceful && ctx.natural_health_regeneration {
        if tick_count % 20 == 0 {
            if ctx.health < max_health && ctx.health > 0.0 {
                out.healed = true;
            }
            if food.saturation_level < consts::MAX_SATURATION {
                food.saturation_level += 1.0;
                out.saturation = true;
            }
        }
        if tick_count % 10 == 0 && food.needs_food() {
            food.food_level += 1;
            out.food = true;
        }
    }
    out
}

/// `Foods` table (`world/food/Foods`) — `(name, nutrition,
/// saturation_modifier, always_edible)`. Saturation shown as the final value
/// (`nutrition * modifier * 2`).
pub static FOODS: &[(&str, i32, f32, bool)] = &[
    ("minecraft:apple", 4, 0.3, false),
    ("minecraft:baked_potato", 5, 0.6, false),
    ("minecraft:beef", 3, 0.3, false),
    ("minecraft:beetroot", 1, 0.6, false),
    ("minecraft:beetroot_soup", 6, 0.6, false),
    ("minecraft:bread", 5, 0.6, false),
    ("minecraft:carrot", 3, 0.6, false),
    ("minecraft:chicken", 2, 0.3, false),
    ("minecraft:chorus_fruit", 4, 0.3, true),
    ("minecraft:cod", 2, 0.1, false),
    ("minecraft:cooked_beef", 8, 0.8, false),
    ("minecraft:cooked_chicken", 6, 0.6, false),
    ("minecraft:cooked_cod", 5, 0.6, false),
    ("minecraft:cooked_mutton", 6, 0.8, false),
    ("minecraft:cooked_porkchop", 8, 0.8, false),
    ("minecraft:cooked_rabbit", 5, 0.6, false),
    ("minecraft:cooked_salmon", 6, 0.8, false),
    ("minecraft:cookie", 2, 0.1, false),
    ("minecraft:dried_kelp", 1, 0.3, false),
    ("minecraft:enchanted_golden_apple", 4, 1.2, true),
    ("minecraft:golden_apple", 4, 1.2, true),
    ("minecraft:golden_carrot", 6, 1.2, false),
    ("minecraft:honey_bottle", 6, 0.1, true),
    ("minecraft:melon_slice", 2, 0.3, false),
    ("minecraft:mushroom_stew", 6, 0.6, false),
    ("minecraft:mutton", 2, 0.3, false),
    ("minecraft:poisonous_potato", 2, 0.3, false),
    ("minecraft:porkchop", 3, 0.3, false),
    ("minecraft:potato", 1, 0.3, false),
    ("minecraft:pufferfish", 1, 0.1, false),
    ("minecraft:pumpkin_pie", 8, 0.3, false),
    ("minecraft:rabbit", 3, 0.3, false),
    ("minecraft:rabbit_stew", 10, 0.6, false),
    ("minecraft:rotten_flesh", 4, 0.1, false),
    ("minecraft:salmon", 2, 0.1, false),
    ("minecraft:spider_eye", 2, 0.8, false),
    ("minecraft:suspicious_stew", 6, 0.6, true),
    ("minecraft:sweet_berries", 2, 0.1, false),
    ("minecraft:glow_berries", 2, 0.1, false),
    ("minecraft:tropical_fish", 1, 0.1, false),
];

/// `Foods.<name>` lookup → `(nutrition, saturation_value, can_always_eat)`.
pub fn food_properties(name: &str) -> Option<(i32, f32, bool)> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    FOODS
        .iter()
        .find(|(n, _, _, _)| n.strip_prefix("minecraft:") == Some(short))
        .map(|(_, n, m, always)| (*n, consts::saturation_by_modifier(*n, *m), *always))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEACEFUL: FoodTickCtx = FoodTickCtx {
        difficulty: Difficulty::Peaceful,
        natural_health_regeneration: false,
        is_hurt: false,
        health: 20.0,
    };
    const NORMAL_REGEN: FoodTickCtx = FoodTickCtx {
        difficulty: Difficulty::Normal,
        natural_health_regeneration: true,
        is_hurt: true,
        health: 10.0,
    };

    #[test]
    fn saturation_by_modifier_ground_truth() {
        // FoodConstants.saturationByModifier(n, mod) = n * mod * 2.
        // Foods values (checked against generated components SNBT):
        assert_eq!(consts::saturation_by_modifier(4, 1.2), 9.6); // golden apple
        assert_eq!(consts::saturation_by_modifier(8, 0.8), 12.8); // porkchop
        assert_eq!(consts::saturation_by_modifier(6, 0.1), 1.2); // honey bottle
        assert_eq!(consts::saturation_by_modifier(2, 0.8), 3.2); // spider eye
    }

    #[test]
    fn eat_clamps_to_food_cap() {
        let mut f = FoodData::default(); // 20 / 5.0
        f.eat(4, 9.6); // golden apple — saturation capped at food_level
        assert_eq!(f.food_level, 20);
        assert_eq!(f.saturation_level, 14.6);
        // below cap, eat raises it
        let mut f = FoodData {
            food_level: 3,
            saturation_level: 0.0,
            exhaustion_level: 0.0,
            tick_timer: 0,
        };
        f.eat(6, 14.4); // golden carrot
        assert_eq!(f.food_level, 9);
        assert_eq!(f.saturation_level, 9.0); // clamped to food_level
    }

    /// Creative `food` accepts `nutrition: i32::MAX` (`NON_NEGATIVE_INT`) and
    /// any `saturation` float (`Codec.FLOAT`, `FoodProperties`).
    /// `FoodData.add` must wrap like Java and never leave a NaN level.
    #[test]
    fn hostile_food_values_wrap_and_stay_finite() {
        let mut f = FoodData::default();
        f.eat(i32::MAX, 0.0);
        assert_eq!(f.food_level, 0, "i32::MAX + 20 wraps negative, then clamps to 0");
        for saturation in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, f32::MAX, f32::MIN] {
            let mut f = FoodData::default();
            f.eat(4, saturation);
            assert!(f.saturation_level.is_finite(), "saturation {saturation:?}");
            assert!((0.0..=f.food_level as f32).contains(&f.saturation_level));
        }
        let mut f = FoodData::default();
        f.eat(i32::MAX, f32::NAN);
        assert_eq!((f.food_level, f.saturation_level), (0, 0.0));
    }

    #[test]
    fn exhaustion_quantum_drains_saturation_then_food() {
        let ctx = NORMAL_REGEN;
        // 4.0+ epsilon drains saturation, not food. The drain is the split
        // `FoodData.drain_exhaustion` (the host calls it first so
        // `FoodLevelChangeEvent` can veto the food write).
        let mut f = FoodData {
            food_level: 15,
            saturation_level: 1.0,
            exhaustion_level: 4.01,
            tick_timer: 0,
        };
        assert!(!f.drain_exhaustion(ctx.difficulty), "saturation absorbed the quantum");
        f.tick(&ctx);
        assert_eq!(f.food_level, 15);
        assert_eq!(f.saturation_level, 0.0);
        // Next drop drains food (saturation at 0), not on peaceful.
        f.exhaustion_level = 4.01;
        assert!(f.drain_exhaustion(ctx.difficulty), "food level must drop");
        f.food_level = (f.food_level - 1).max(0);
        f.tick(&ctx);
        assert_eq!(f.food_level, 14);

        // Peaceful never drains food, still drains saturation.
        let mut f = FoodData {
            food_level: 15,
            saturation_level: 0.5,
            exhaustion_level: 4.01,
            tick_timer: 0,
        };
        assert!(!f.drain_exhaustion(PEACEFUL.difficulty));
        f.tick(&PEACEFUL);
        assert_eq!(f.food_level, 15);
        assert_eq!(f.saturation_level, 0.0);
        f.exhaustion_level = 4.01;
        assert!(!f.drain_exhaustion(PEACEFUL.difficulty));
        f.tick(&PEACEFUL);
        assert_eq!(f.food_level, 15);
    }

    #[test]
    fn natural_regen_off_never_heals() {
        // Meetups: natural_health_regeneration=false — no regen even at 20 food.
        let ctx = FoodTickCtx {
            natural_health_regeneration: false,
            ..NORMAL_REGEN
        };
        let mut f = FoodData::default(); // food 20, sat 5
        for _ in 0..200 {
            assert_ne!(f.tick(&ctx), FoodTickAction::Heal(1.0));
        }
        // Saturated path also gated.
        let mut f = FoodData::default();
        for i in 0..200 {
            if let FoodTickAction::Heal(_) = f.tick(&ctx) {
                panic!("healed on tick {i} with natural_regen off");
            }
        }
    }

    #[test]
    fn saturated_fast_regen() {
        let ctx = FoodTickCtx {
            natural_health_regeneration: true,
            ..NORMAL_REGEN
        };
        let mut f = FoodData::default(); // 20 / 5.0
        // 10 ticks, heal spent/6 = 5/6 ≈ 0.833.
        for _ in 0..9 {
            assert_eq!(f.tick(&ctx), FoodTickAction::Nothing);
        }
        assert_eq!(f.tick(&ctx), FoodTickAction::Heal(5.0 / 6.0));
        // Vanilla only adds exhaustion — saturation drains via the
        // exhaustion>4 quantum on a later tick (`FoodData`).
        assert_eq!(f.saturation_level, 5.0);
        assert_eq!(f.exhaustion_level, 5.0);
    }

    #[test]
    fn slow_regen_80_ticks() {
        let ctx = FoodTickCtx {
            natural_health_regeneration: true,
            ..NORMAL_REGEN
        };
        let mut f = FoodData {
            food_level: 18,
            saturation_level: 0.0,
            exhaustion_level: 0.0,
            tick_timer: 0,
        };
        for _ in 0..79 {
            assert_eq!(f.tick(&ctx), FoodTickAction::Nothing);
        }
        assert_eq!(f.tick(&ctx), FoodTickAction::Heal(1.0));
        assert_eq!(f.exhaustion_level, 6.0);
    }

    #[test]
    fn starvation_gates_by_difficulty() {
        // foodLevel 0 — 80-tick cadence; gate on health/difficulty.
        for (diff, hp, expected) in [
            (Difficulty::Easy, 10.0, false), // health>10 required
            (Difficulty::Easy, 11.0, true),
            (Difficulty::Normal, 1.0, false),
            (Difficulty::Normal, 1.5, true),
            (Difficulty::Hard, 0.5, true), // hard starves to death
            (Difficulty::Peaceful, 1.0, false),
        ] {
            let mut f = FoodData {
                food_level: 0,
                saturation_level: 0.0,
                exhaustion_level: 0.0,
                tick_timer: 79,
            };
            let ctx = FoodTickCtx {
                difficulty: diff,
                natural_health_regeneration: false,
                is_hurt: true,
                health: hp,
            };
            let fired = matches!(f.tick(&ctx), FoodTickAction::Starve);
            assert_eq!(fired, expected, "diff={diff:?} hp={hp}");
        }
    }

    #[test]
    fn peaceful_bonus_regen() {
        let ctx = FoodTickCtx {
            difficulty: Difficulty::Peaceful,
            natural_health_regeneration: true,
            is_hurt: true,
            health: 5.0,
        };
        let mut f = FoodData {
            food_level: 10,
            saturation_level: 0.0,
            exhaustion_level: 0.0,
            tick_timer: 0,
        };
        let r = tick_peaceful_regeneration(&mut f, 20, &ctx, 20.0);
        assert_eq!(r.healed, true);
        assert_eq!(r.saturation, true); // sat 0→1
        assert_eq!(r.food, true); // 20 % 10 == 0 — food also fires
        let r = tick_peaceful_regeneration(&mut f, 30, &ctx, 20.0);
        assert_eq!(r.food, true);
        assert_eq!(f.food_level, 12); // +1 at tick 20 and tick 30
    }

    #[test]
    fn peaceful_regen_cadence_follows_entity_age() {
        // ServerPlayer.tickRegeneration (ServerPlayer): heal and
        // +1 saturation at tickCount % 20 == 0; +1 food at tickCount % 10
        // == 0 while food < 20. The age is the player's own tickCount:
        // a player whose age is 0 heals on its first tick.
        let ctx = FoodTickCtx {
            difficulty: Difficulty::Peaceful,
            natural_health_regeneration: true,
            is_hurt: true,
            health: 5.0,
        };
        let mut f = FoodData {
            food_level: 10,
            saturation_level: 0.0,
            exhaustion_level: 0.0,
            tick_timer: 0,
        };
        let mut heals = Vec::new();
        let mut feeds = Vec::new();
        for age in 0..=60 {
            let r = tick_peaceful_regeneration(&mut f, age, &ctx, 20.0);
            if r.healed {
                heals.push(age);
            }
            if r.food {
                feeds.push(age);
            }
        }
        assert_eq!(heals, vec![0, 20, 40, 60]);
        assert_eq!(feeds, vec![0, 10, 20, 30, 40, 50, 60]);
        assert_eq!(f.food_level, 17);
        assert_eq!(f.saturation_level, 4.0);
    }

    #[test]
    fn peaceful_regen_is_gated_by_difficulty_and_gamerule() {
        let fresh = FoodData {
            food_level: 10,
            saturation_level: 0.0,
            exhaustion_level: 0.0,
            tick_timer: 0,
        };
        let hurt_peaceful = FoodTickCtx {
            difficulty: Difficulty::Peaceful,
            natural_health_regeneration: true,
            is_hurt: true,
            health: 5.0,
        };
        // Non-peaceful difficulty and the gamerule off each switch the whole
        // block off: no heal, no saturation, no food.
        for ctx in [
            FoodTickCtx { difficulty: Difficulty::Normal, ..hurt_peaceful },
            FoodTickCtx { natural_health_regeneration: false, ..hurt_peaceful },
        ] {
            let mut f = fresh;
            for age in 0..=40 {
                assert_eq!(tick_peaceful_regeneration(&mut f, age, &ctx, 20.0), PeacefulRegen::default());
            }
            assert_eq!(f, fresh, "no drift without the gate");
        }
        // Full health: no heal, but the saturation/food feed still runs — vanilla
        // only checks `getHealth() < getMaxHealth()` around `heal`.
        let mut f = fresh;
        let full = FoodTickCtx { health: 20.0, is_hurt: false, ..hurt_peaceful };
        let r = tick_peaceful_regeneration(&mut f, 0, &full, 20.0);
        assert!(!r.healed);
        assert!(r.saturation && r.food);
        // Health 0: `LivingEntity.heal` acts only while health > 0 (LivingEntity).
        let mut f = fresh;
        let zero = FoodTickCtx { health: 0.0, ..hurt_peaceful };
        assert!(!tick_peaceful_regeneration(&mut f, 0, &zero, 20.0).healed);
    }

    #[test]
    fn exhaustion_costs() {
        // FoodConstants ground truth.
        assert_eq!(consts::EXHAUSTION_SPRINT_JUMP, 0.2);
        assert_eq!(consts::EXHAUSTION_JUMP, 0.05);
        assert_eq!(consts::EXHAUSTION_ATTACK, 0.1);
        assert_eq!(consts::EXHAUSTION_MINE, 0.005);
        assert_eq!(consts::EXHAUSTION_SPRINT, 0.1);
        assert_eq!(consts::EXHAUSTION_SWIM, 0.01);
    }

    #[test]
    fn food_table() {
        // Ground truth from Foods + component SNBTs.
        assert_eq!(food_properties("golden_apple"), Some((4, 9.6, true)));
        assert_eq!(
            food_properties("minecraft:cooked_porkchop"),
            Some((8, 12.8, false))
        );
        assert_eq!(food_properties("honey_bottle"), Some((6, 1.2, true)));
        assert_eq!(food_properties("suspicious_stew"), Some((6, 7.2000003, true)));
        assert_eq!(food_properties("stone"), None);
    }
}
