//! The vault's reward tables decode and roll (`minecraft:chests/trial_chambers/reward*`,
//! the `VaultConfig` default table and its ominous variant).

/// A bounded generator: every `next_i32` result is in `[0, bound)`.
struct Lcg(u64);

impl mc_loot::LootRng for Lcg {
    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / 16_777_216.0
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        ((self.next_f32() * bound as f32) as i32).min(bound - 1)
    }
    fn next_bool(&mut self) -> bool {
        self.next_i32(2) == 1
    }
}

#[test]
fn vault_reward_tables_roll() {
    let tables = match mc_loot::LootTables::vanilla() {
        Ok(t) => t,
        Err(e) => panic!("vanilla tables parse: {}", e.0),
    };
    for name in [
        "minecraft:chests/trial_chambers/reward",
        "minecraft:chests/trial_chambers/reward_ominous",
    ] {
        let loot = tables.get(name).unwrap_or_else(|| panic!("{name} embedded"));
        let mut rng = Lcg(7); // u64 seed
        let drops = mc_loot::eval_table_with_tables(loot, &mc_loot::LootContext::default(), Some(tables), &mut rng);
        assert!(!drops.is_empty(), "{name} rolls at least one stack: {drops:?}");
    }
}
