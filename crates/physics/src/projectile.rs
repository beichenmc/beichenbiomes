//! Entity-segment hit test: `ProjectileUtil.getEntityHitResult` (the
//! `Level`-based overload, which is what `getHitResult` uses).
//! (`ProjectileUtil`.)

use mc_data::math::{Aabb, Vec3};

use crate::AabbExt;

/// Segment-vs-entities hit test over caller-supplied candidates.
///
/// For each `(id, box)` the box is inflated by `margin` and clipped against
/// `from → to`; the closest clip point to `from` (strict `<`, squared
/// distance) wins. Returns the winning id and hit location. This is the
/// second `getEntityHitResult` overload in `ProjectileUtil` (nearest
/// `MAX_VALUE`, plain closest-wins, no same-vehicle rule — vehicle filtering
/// is the caller's job via `candidates`).
///
/// Vanilla callers pass `from = projectile.position()`,
/// `to = from` shortened to the block hit when `getHitResult` hit a block,
/// and a search area of `source_box.expandTowards(delta).inflate(1.0)`.
/// `margin` is [`spawn_margin`].
pub fn entity_hit(
    from: Vec3,
    to: Vec3,
    candidates: impl IntoIterator<Item = (u64, Aabb)>,
    margin: f32,
) -> Option<(u64, Vec3)> {
    let mut nearest = f64::INFINITY;
    let mut best: Option<(u64, Vec3)> = None;
    for (id, bb) in candidates {
        let grown = bb.inflated_uniform(margin as f64);
        if let Some(loc) = grown.clip(from, to) {
            let dx = from.x - loc.0.x;
            let dy = from.y - loc.0.y;
            let dz = from.z - loc.0.z;
            let dd = dx * dx + dy * dy + dz * dz;
            if dd < nearest {
                nearest = dd;
                best = Some((id, loc.0));
            }
        }
    }
    best
}

/// Vanilla `ProjectileUtil.computeMargin`:
/// `max(0, min(0.3, (tickCount - 2) / 20))` — the entity AABB inflation used
/// for the first 8 ticks of flight so fast projectiles don't tunnel past
/// their shooter-adjacent targets.
pub fn spawn_margin(tick_count: i32) -> f32 {
    (0.0f32).max((0.3f32).min((tick_count - 2) as f32 / 20.0))
}
