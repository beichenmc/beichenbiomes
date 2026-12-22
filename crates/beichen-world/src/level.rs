//! `LevelId` — dimension index into the server's level list
//! (`Level.dimension()` / `Registry<Level>` key; vanilla keys levels by
//! `ResourceKey<Level>` — `minecraft:overworld`, `the_nether`, `the_end`).
//!
//! The concrete [`Level`] value lives in `beichen-server`
//! (`crates/server/src/level.rs`): it owns player-crate types
//! (`EntityStore`), which would make it a dependency cycle here. The id
//! itself is a plain value needed by `beichen-player` (`Player.level`,
//! `TrackedEntity.level`), so it lives in this crate.

/// Index into `Server::levels` — `0` is always the overworld.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct LevelId(pub u8);

impl LevelId {
    /// `minecraft:overworld` — `levels[0]`, always present.
    pub const OVERWORLD: LevelId = LevelId(0);
}

impl Default for LevelId {
    fn default() -> Self {
        LevelId::OVERWORLD
    }
}
