//! Temporary, plugin-owned regional fluid physics overrides per loaded level.
//!
//! Each lease is keyed by `(owner, key)` with an inclusive cuboid `[min, max]`
//! and an absolute tick expiry (`expires_at`). Empty stores answer lookups in a
//! single branch with zero allocation.

use mc_data::math::BlockPos;

/// Maximum number of active fluid region leases permitted per loaded level.
pub const MAX_FLUID_REGIONS_PER_LEVEL: usize = 64;

/// Maximum allowed lease TTL in server ticks (1 hour at 20 TPS).
pub const MAX_FLUID_REGION_TICKS: u32 = 72_000;

/// Maximum key length in UTF-8 bytes.
pub const MAX_KEY_BYTES: usize = 128;

/// Maximum lava slope search radius supported by `SpreadContext`'s 9×9 cache.
pub const MAX_LAVA_SLOPE: u8 = 4;

/// Regional physics rules overriding a dimension's default fluid constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidRegionRules {
    pub evaporate_water: bool,
    pub lava_delay: u16,
    pub lava_drop: u8,
    pub lava_slope: u8,
    pub contain_lava: bool,
}

impl FluidRegionRules {
    /// Validate rule values so a plugin cannot trigger zero-delay loops,
    /// non-decaying infinite lava, or out-of-range slope caches.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=600).contains(&self.lava_delay) {
            return Err(format!(
                "lava_delay {} out of range (expected 1..=600)",
                self.lava_delay
            ));
        }
        if !(1..=8).contains(&self.lava_drop) {
            return Err(format!(
                "lava_drop {} out of range (expected 1..=8)",
                self.lava_drop
            ));
        }
        if self.lava_slope > MAX_LAVA_SLOPE {
            return Err(format!(
                "lava_slope {} out of range (expected 0..={MAX_LAVA_SLOPE})",
                self.lava_slope
            ));
        }
        Ok(())
    }
}

/// One inclusive cuboid lease owned by a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FluidRegion {
    pub owner: String,
    pub key: String,
    pub min: BlockPos,
    pub max: BlockPos,
    pub rules: FluidRegionRules,
    pub expires_at: u64,
}

impl FluidRegion {
    #[inline]
    pub fn contains(&self, pos: BlockPos) -> bool {
        pos.x >= self.min.x
            && pos.x <= self.max.x
            && pos.y >= self.min.y
            && pos.y <= self.max.y
            && pos.z >= self.min.z
            && pos.z <= self.max.z
    }
}

/// Per-level store of active fluid region leases.
///
/// Ordered from oldest to most recently `put` / renewed so overlapping lookups
/// deterministically pick the newest lease.
#[derive(Clone, Debug, Default)]
pub struct FluidRegionStore {
    regions: Vec<FluidRegion>,
}

impl FluidRegionStore {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.regions.len()
    }

    /// Insert or renew `(owner, key)`. Any validation or capacity error leaves
    /// the previous lease intact.
    #[allow(clippy::too_many_arguments)]
    pub fn put(
        &mut self,
        owner: &str,
        key: &str,
        min: BlockPos,
        max: BlockPos,
        rules: FluidRegionRules,
        ticks: u32,
        now_tick: u64,
    ) -> Result<(), String> {
        if owner.is_empty() {
            return Err("owner must not be empty".to_string());
        }
        if key.is_empty() || key.len() > MAX_KEY_BYTES {
            return Err(format!(
                "key length {} out of range (expected 1..={MAX_KEY_BYTES})",
                key.len()
            ));
        }
        if min.x > max.x || min.y > max.y || min.z > max.z {
            return Err("invalid cuboid bounds: min must be <= max on all axes".to_string());
        }
        rules.validate()?;
        if ticks == 0 || ticks > MAX_FLUID_REGION_TICKS {
            return Err(format!(
                "lease ticks {ticks} out of range (expected 1..={MAX_FLUID_REGION_TICKS})"
            ));
        }

        // Drop already-expired entries before checking capacity.
        self.prune_expired(now_tick);

        let existing = self
            .regions
            .iter()
            .position(|r| r.owner == owner && r.key == key);
        if existing.is_none() && self.regions.len() >= MAX_FLUID_REGIONS_PER_LEVEL {
            return Err(format!(
                "fluid region limit reached ({MAX_FLUID_REGIONS_PER_LEVEL} active leases)"
            ));
        }

        let region = FluidRegion {
            owner: owner.to_owned(),
            key: key.to_owned(),
            min,
            max,
            rules,
            expires_at: now_tick.saturating_add(u64::from(ticks)),
        };
        if let Some(idx) = existing {
            self.regions.remove(idx);
        }
        self.regions.push(region);
        Ok(())
    }

    /// Remove the lease identified by `(owner, key)`. Returns `true` if one existed.
    pub fn remove(&mut self, owner: &str, key: &str) -> bool {
        if let Some(idx) = self
            .regions
            .iter()
            .position(|r| r.owner == owner && r.key == key)
        {
            self.regions.remove(idx);
            true
        } else {
            false
        }
    }

    /// Remove every lease owned by `owner`. Returns how many leases were removed.
    pub fn remove_owner(&mut self, owner: &str) -> usize {
        let before = self.regions.len();
        self.regions.retain(|r| r.owner != owner);
        before - self.regions.len()
    }

    /// Discard leases whose `expires_at <= now_tick`.
    pub fn prune_expired(&mut self, now_tick: u64) -> usize {
        if self.regions.is_empty() {
            return 0;
        }
        let before = self.regions.len();
        self.regions.retain(|r| r.expires_at > now_tick);
        before - self.regions.len()
    }

    /// Highest-priority (most recently updated) lease rules covering `pos`.
    #[inline]
    pub fn rules_at(&self, pos: BlockPos) -> Option<FluidRegionRules> {
        if self.regions.is_empty() {
            return None;
        }
        self.regions
            .iter()
            .rev()
            .find(|r| r.contains(pos))
            .map(|r| r.rules)
    }

    /// Returns `false` if any active `contain_lava` lease covers `from` while
    /// excluding `to`, preventing lava from spilling out past the cuboid border.
    #[inline]
    pub fn lava_flow_allowed(&self, from: BlockPos, to: BlockPos) -> bool {
        if self.regions.is_empty() {
            return true;
        }
        for r in &self.regions {
            if r.rules.contain_lava && r.contains(from) && !r.contains(to) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volcanic_rules() -> FluidRegionRules {
        FluidRegionRules {
            evaporate_water: true,
            lava_delay: 10,
            lava_drop: 1,
            lava_slope: 4,
            contain_lava: true,
        }
    }

    #[test]
    fn inclusive_bounds_and_containment() {
        let mut store = FluidRegionStore::default();
        let min = BlockPos::new(-50, 0, -50);
        let max = BlockPos::new(49, 100, 49);
        store
            .put("uhc", "krakatoa", min, max, volcanic_rules(), 200, 10)
            .unwrap();

        assert!(store.rules_at(min).is_some());
        assert!(store.rules_at(max).is_some());
        assert!(store.rules_at(BlockPos::new(50, 50, 0)).is_none());
        assert!(store.rules_at(BlockPos::new(-51, 50, 0)).is_none());

        // Inside → inside allowed.
        assert!(store.lava_flow_allowed(BlockPos::new(49, 64, 0), BlockPos::new(48, 64, 0)));
        // Inside → outside blocked by contain_lava.
        assert!(!store.lava_flow_allowed(BlockPos::new(49, 64, 0), BlockPos::new(50, 64, 0)));
        assert!(!store.lava_flow_allowed(BlockPos::new(-50, 64, 0), BlockPos::new(-51, 64, 0)));
        // Outside → inside allowed.
        assert!(store.lava_flow_allowed(BlockPos::new(50, 64, 0), BlockPos::new(49, 64, 0)));
        // Outside → outside allowed.
        assert!(store.lava_flow_allowed(BlockPos::new(60, 64, 0), BlockPos::new(61, 64, 0)));
    }

    #[test]
    fn invalid_updates_preserve_existing_lease() {
        let mut store = FluidRegionStore::default();
        let min = BlockPos::new(0, 0, 0);
        let max = BlockPos::new(10, 10, 10);
        store
            .put("uhc", "k", min, max, volcanic_rules(), 100, 50)
            .unwrap();

        let bad_rules = [
            FluidRegionRules { lava_delay: 0, ..volcanic_rules() },
            FluidRegionRules { lava_delay: 601, ..volcanic_rules() },
            FluidRegionRules { lava_drop: 0, ..volcanic_rules() },
            FluidRegionRules { lava_drop: 9, ..volcanic_rules() },
            FluidRegionRules { lava_slope: 5, ..volcanic_rules() },
        ];
        for rules in bad_rules {
            assert!(store.put("uhc", "k", min, max, rules, 100, 50).is_err());
        }
        assert!(store.put("uhc", "k", max, min, volcanic_rules(), 100, 50).is_err());
        assert!(store.put("uhc", "k", min, max, volcanic_rules(), 0, 50).is_err());
        assert!(
            store
                .put("uhc", "k", min, max, volcanic_rules(), MAX_FLUID_REGION_TICKS + 1, 50)
                .is_err()
        );
        assert!(store.put("uhc", "", min, max, volcanic_rules(), 100, 50).is_err());

        assert_eq!(store.len(), 1);
        assert_eq!(store.rules_at(min), Some(volcanic_rules()));
        assert_eq!(store.prune_expired(149), 0);
        assert_eq!(store.prune_expired(150), 1);
        assert!(store.is_empty());
    }

    #[test]
    fn owner_isolation_overlap_priority_and_renewal() {
        let mut store = FluidRegionStore::default();
        let a = FluidRegionRules {
            evaporate_water: true,
            lava_delay: 10,
            lava_drop: 1,
            lava_slope: 4,
            contain_lava: false,
        };
        let b = FluidRegionRules {
            evaporate_water: false,
            lava_delay: 25,
            lava_drop: 2,
            lava_slope: 2,
            contain_lava: true,
        };
        let p = BlockPos::new(5, 5, 5);
        store
            .put("p1", "zone", BlockPos::new(0, 0, 0), BlockPos::new(10, 10, 10), a, 50, 0)
            .unwrap();
        store
            .put("p2", "zone", BlockPos::new(2, 2, 2), BlockPos::new(8, 8, 8), b, 50, 0)
            .unwrap();

        // Newest matching lease wins.
        assert_eq!(store.rules_at(p), Some(b));
        // Owner cannot remove another plugin's lease with the same key.
        assert!(!store.remove("p1", "other"));
        assert!(store.remove("p1", "zone"));
        assert_eq!(store.len(), 1);
        assert_eq!(store.rules_at(p), Some(b));

        // Renewing extends expiry and promotes priority.
        store
            .put("p1", "zone", BlockPos::new(0, 0, 0), BlockPos::new(10, 10, 10), a, 100, 40)
            .unwrap();
        assert_eq!(store.rules_at(p), Some(a));
        assert_eq!(store.prune_expired(50), 1);
        assert_eq!(store.rules_at(p), Some(a));
        assert_eq!(store.remove_owner("p1"), 1);
        assert!(store.is_empty());
    }

    #[test]
    fn capacity_limit_still_allows_renewal() {
        let mut store = FluidRegionStore::default();
        let p = BlockPos::new(0, 0, 0);
        for i in 0..MAX_FLUID_REGIONS_PER_LEVEL {
            store
                .put("p", &format!("k{i}"), p, p, volcanic_rules(), 100, 0)
                .unwrap();
        }
        assert!(store.put("p", "overflow", p, p, volcanic_rules(), 100, 0).is_err());
        assert!(store.put("p", "k0", p, p, volcanic_rules(), 200, 50).is_ok());
        assert_eq!(store.len(), MAX_FLUID_REGIONS_PER_LEVEL);
    }
}
