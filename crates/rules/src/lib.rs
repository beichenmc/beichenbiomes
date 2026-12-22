//! `mc-rules` — pure, deterministic ports of vanilla Minecraft 26.1.2 gameplay
//! rules: attributes, enchantments, damage resolution, attacks, effects, food,
//! consumables, projectiles, explosions and fall damage.
//!
//! All functions are pure: world access (world positions, random sources, …) is
//! passed in as plain data or as `&dyn` query traits so callers (the tick
//! thread in `beichen-server`) supply exactly the context vanilla reads.
//! Where vanilla relies on `RandomSource` we take a `Rng` abstraction
//! ([`crate::enchant::Rand`]) — deterministic tests plug in canned values.
//!
//! Vanilla citations point into `vanilla-reference`.

#![forbid(unsafe_code)]

pub mod attributes;
pub mod enchant;
pub mod experience;
pub mod combat_tracker;
pub mod damage;
pub mod durability;
pub mod attack;

// Owned by a sibling task; declared here so the crate compiles as one module
// tree once they land.
pub mod effects;
pub mod food;
pub mod consumables;
pub mod mth;
pub mod projectile;
pub mod explosion;
pub mod fall;
pub mod spear;
pub mod item_entity;
