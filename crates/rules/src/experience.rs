//! Experience: the player's level bar, orb values and block XP ranges, ported from vanilla 26.3.
//!
//! - [`xp_needed`] — `Player.getXpNeededForNextLevel` (`Player`).
//! - [`ExperienceBar`] — `Player.giveExperiencePoints` (`Player`) and
//!   `Player.giveExperienceLevels` (`Player`) over `experienceLevel`,
//!   `experienceProgress` and `totalExperience`.
//! - [`experience_value`] — `ExperienceOrb.getExperienceValue` (`ExperienceOrb`), the
//!   largest orb denomination not above an award.
//! - [`block_xp_range`] — the `xpRange` of each `DropExperienceBlock` and the sculk/redstone
//!   overrides, sampled by `Block.tryDropExperience` (`Block`).

/// `Player.getXpNeededForNextLevel` (`Player`).
pub fn xp_needed(level: i32) -> i32 {
    if level >= 30 {
        112 + (level - 30) * 9
    } else if level >= 15 {
        37 + (level - 15) * 5
    } else {
        7 + level * 2
    }
}

/// `Player.experienceLevel`, `Player.experienceProgress` (a fraction of the current level's
/// [`xp_needed`]) and `Player.totalExperience`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExperienceBar {
    pub level: i32,
    pub progress: f32,
    pub total: i32,
}

impl ExperienceBar {
    /// `Player.giveExperienceLevels` (`Player`) without the level-up sound: the level
    /// saturates, and a level that goes negative resets progress and the total to zero.
    pub fn give_levels(&mut self, amount: i32) {
        self.level = self.level.saturating_add(amount);
        if self.level < 0 {
            self.level = 0;
            self.progress = 0.0;
            self.total = 0;
        }
    }

    /// `Player.giveExperiencePoints` (`Player`). The total is `int` arithmetic that
    /// wraps, then clamps to `0..=Integer.MAX_VALUE` (`Mth.clamp`). Returns the resulting level of
    /// every `giveExperienceLevels(1)` call, in order, so the caller can run the level-up sound gate
    /// (`Player`) on each one.
    pub fn give_points(&mut self, amount: i32) -> Vec<i32> {
        self.total = self.total.wrapping_add(amount).clamp(0, i32::MAX);
        self.progress += amount as f32 / xp_needed(self.level) as f32;
        while self.progress < 0.0 {
            let remaining = self.progress * xp_needed(self.level) as f32;
            if self.level > 0 {
                self.give_levels(-1);
                self.progress = 1.0 + remaining / xp_needed(self.level) as f32;
            } else {
                self.give_levels(-1);
                self.progress = 0.0;
            }
        }
        let mut levels_after = Vec::new();
        while self.progress >= 1.0 {
            self.progress = (self.progress - 1.0) * xp_needed(self.level) as f32;
            self.give_levels(1);
            levels_after.push(self.level);
            self.progress /= xp_needed(self.level) as f32;
        }
        levels_after
    }

    /// `/xp set points` (`ExperienceCommand`): refused when `amount >= xp_needed(level)`; otherwise
    /// `ServerPlayer.setExperiencePoints` (`ServerPlayer`) sets the progress to `amount / xp_needed`,
    /// clamped to `[0, (limit - 1) / limit]` (`Mth.clamp`). The level and the total are not touched.
    pub fn set_points(&mut self, amount: i32) -> bool {
        let limit = xp_needed(self.level);
        if amount >= limit {
            return false;
        }
        let limit = limit as f32;
        let max = (limit - 1.0) / limit;
        self.progress = (amount as f32 / limit).clamp(0.0, max);
        true
    }

    /// `/xp set levels` (`ExperienceCommand`) → `ServerPlayer.setExperienceLevels`
    /// (`ServerPlayer`): the level is set as given, with no clamp and no reset of progress or total.
    pub fn set_levels(&mut self, amount: i32) {
        self.level = amount;
    }
}

/// `ExperienceOrb.getExperienceValue` (`ExperienceOrb`): the largest orb value not above
/// `max`, with 1 as the floor.
pub fn experience_value(max: i32) -> i32 {
    for threshold in [2477, 1237, 617, 307, 149, 73, 37, 17, 7] {
        if max >= threshold {
            return threshold;
        }
    }
    if max >= 3 { 3 } else { 1 }
}

/// How a block's XP is sampled: `ConstantInt` or `UniformInt` (inclusive), `IntProvider`s of
/// `Block.tryDropExperience` (`Block`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockXp {
    Constant(i32),
    Uniform(i32, i32),
}

/// The `xpRange` of every `DropExperienceBlock` from `Blocks` — gold/iron/copper ore
/// (`ConstantInt.of(0)`, `Blocks`), coal and nether gold
/// (`UniformInt.of(0, 2)` / `(0, 1)`), lapis (`UniformInt.of(2, 5)`),
/// diamond (`UniformInt.of(3, 7)`), emerald (`UniformInt.of(3, 7)`),
/// nether quartz (`UniformInt.of(2, 5)`) — via `DropExperienceBlock`.
///
/// Redstone ore: `RedStoneOreBlock` (`UniformInt.of(1, 5)`). The sculk family carries
/// its ranges on the class: `SculkBlock`'s constructor `super(ConstantInt.of(1), …)`
/// (`SculkBlock`), and `tryDropExperience(…, ConstantInt.of(5))` for the sensor
/// (`SculkSensorBlock`, inherited by `CalibratedSculkSensorBlock`), the catalyst
/// (`SculkCatalystBlock`) and the shrieker (`SculkShriekerBlock`).
///
/// `None` = no XP override (the plain `BlockBehaviour.spawnAfterBreak` is a no-op).
pub fn block_xp_range(block: &str) -> Option<BlockXp> {
    use BlockXp::*;
    Some(match block {
        "minecraft:gold_ore" | "minecraft:deepslate_gold_ore" | "minecraft:iron_ore"
        | "minecraft:deepslate_iron_ore" => Constant(0),
        "minecraft:coal_ore" | "minecraft:deepslate_coal_ore" => Uniform(0, 2),
        "minecraft:nether_gold_ore" => Uniform(0, 1),
        "minecraft:lapis_ore" | "minecraft:deepslate_lapis_ore" => Uniform(2, 5),
        "minecraft:diamond_ore" | "minecraft:deepslate_diamond_ore" => Uniform(3, 7),
        "minecraft:emerald_ore" | "minecraft:deepslate_emerald_ore" => Uniform(3, 7),
        "minecraft:nether_quartz_ore" => Uniform(2, 5),
        "minecraft:copper_ore" | "minecraft:deepslate_copper_ore" => Constant(0),
        "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore" => Uniform(1, 5),
        "minecraft:sculk" => Constant(1),
        "minecraft:sculk_sensor"
        | "minecraft:calibrated_sculk_sensor"
        | "minecraft:sculk_catalyst"
        | "minecraft:sculk_shrieker" => Constant(5),
        // `SculkVeinBlock` is a `MultifaceBlock` with no XP (`SculkVeinBlock`).
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xp_needed_follows_the_three_bands() {
        assert_eq!(xp_needed(0), 7);
        assert_eq!(xp_needed(14), 35);
        assert_eq!(xp_needed(15), 37);
        assert_eq!(xp_needed(29), 107);
        assert_eq!(xp_needed(30), 112);
        assert_eq!(xp_needed(31), 121);
    }

    #[test]
    fn orb_values_are_the_largest_denomination_not_above_the_award() {
        assert_eq!(experience_value(1), 1);
        assert_eq!(experience_value(2), 1);
        assert_eq!(experience_value(3), 3);
        assert_eq!(experience_value(6), 3);
        assert_eq!(experience_value(7), 7);
        assert_eq!(experience_value(100), 73);
        assert_eq!(experience_value(2477), 2477);
    }

    #[test]
    fn points_cross_levels_and_keep_the_remainder() {
        let mut bar = ExperienceBar::default();
        // 7 points fill level 0 (need 7) exactly: one level gained, progress 0.
        assert_eq!(bar.give_points(7), vec![1]);
        assert_eq!(bar.level, 1);
        assert_eq!(bar.progress, 0.0);
        assert_eq!(bar.total, 7);
    }

    #[test]
    fn negative_points_drop_levels_and_the_last_drop_clears_the_total() {
        let mut bar = ExperienceBar { level: 0, progress: 0.5, total: 3 };
        assert!(bar.give_points(-10).is_empty());
        assert_eq!(bar.level, 0);
        assert_eq!(bar.progress, 0.0);
        assert_eq!(bar.total, 0);
    }

    #[test]
    fn a_level_that_goes_negative_clears_the_total_as_vanilla_does() {
        let mut bar = ExperienceBar { level: 0, progress: 0.25, total: 40 };
        bar.give_levels(-1);
        assert_eq!(bar, ExperienceBar { level: 0, progress: 0.0, total: 0 });
        let mut bar = ExperienceBar { level: 3, progress: 0.25, total: 40 };
        bar.give_levels(-1);
        assert_eq!(bar, ExperienceBar { level: 2, progress: 0.25, total: 40 });
    }

    #[test]
    fn the_total_wraps_then_clamps_like_java_int_arithmetic() {
        // `totalExperience + i` is int arithmetic: (MAX - 1) + 5 wraps negative, then clamps to 0.
        let mut bar = ExperienceBar { level: 0, progress: 0.0, total: i32::MAX - 1 };
        bar.give_points(5);
        assert_eq!(bar.total, 0);
        // (MIN + 2) - 5 wraps to MAX - 2, which stays while the progress stays non-negative: 0.9 - 5/17 at level 5.
        let mut bar = ExperienceBar { level: 5, progress: 0.9, total: i32::MIN + 2 };
        bar.give_points(-5);
        assert_eq!((bar.level, bar.total), (5, i32::MAX - 2));
        // At level 0 the negative progress takes a level below 0, and `giveExperienceLevels` then resets the
        // level, the progress and the total (`Player`, `giveExperiencePoints` → `giveExperienceLevels(-1)`).
        let mut bar = ExperienceBar { level: 0, progress: 0.0, total: i32::MIN + 2 };
        bar.give_points(-5);
        assert_eq!(bar, ExperienceBar { level: 0, progress: 0.0, total: 0 });
    }

    #[test]
    fn spending_down_to_exactly_level_zero_keeps_progress_and_total() {
        // `giveExperienceLevels` resets only when the level goes negative (Player): a level of exactly 0
        // keeps the progress and the total, which the anvil and enchanting-table costs rely on.
        let mut bar = ExperienceBar { level: 5, progress: 0.5, total: 90 };
        bar.give_levels(-5);
        assert_eq!(bar, ExperienceBar { level: 0, progress: 0.5, total: 90 });
    }
}
