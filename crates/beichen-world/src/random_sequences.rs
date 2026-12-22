//! The server's named random sequences (`world/RandomSequences`, `world/RandomSequence`) and the
//! `data/minecraft/random_sequences.dat` store (`RandomSequences.TYPE`).
//!
//! A named sequence is a `XoroshiroRandomSource` keyed by its id: its seed is the world seed (or 0)
//! XOR the salt, upgraded to 128 bits, XORed with the hash of the id when ids are included, then
//! mixed.
//!
//! Lives in `beichen-world` (not the server crate) so the loot parity probe selects its draw stream
//! through the same [`take_loot_stream`] / [`put_loot_stream`] the server uses.

use std::collections::HashMap;

use mc_nbt::{Compound, Tag};
use mc_random::XoroshiroRandomSource;

use crate::access::LootStream;

/// `RandomSequences` (RandomSequences): the named sequences of the server, the salt
/// and flags that new sequences derive their seed with.
pub struct RandomSequences {
    salt: i32,
    include_world_seed: bool,
    include_sequence_id: bool,
    sequences: HashMap<String, XoroshiroRandomSource>,
    /// `SavedData.dirty`.
    dirty: bool,
}

impl Default for RandomSequences {
    fn default() -> Self {
        Self {
            salt: 0,
            include_world_seed: true,
            include_sequence_id: true,
            sequences: HashMap::new(),
            dirty: false,
        }
    }
}

impl RandomSequences {
    /// `RandomSequences.get(key, worldSeed)`: the sequence, created on first use. A hit allocates nothing: the key is
    /// only copied into the map when the sequence is created.
    pub fn get(&mut self, key: &str, world_seed: i64) -> &mut XoroshiroRandomSource {
        if !self.sequences.contains_key(key) {
            let (salt, world, id) = (self.salt, self.include_world_seed, self.include_sequence_id);
            self.dirty = true;
            self.sequences.insert(key.to_string(), mc_random::named_sequence(key, world_seed, salt, world, id));
        }
        self.sequences.get_mut(key).expect("sequence inserted above")
    }

    /// Write a sequence back after it advanced. Vanilla keeps the live
    /// `RandomSequence` in the store, so consecutive draws from the same key
    /// continue the stream (`RandomSequences.get` returns the stored
    /// instance); the port hands out a copy for the draw and stores the
    /// advanced state here. An existing key is overwritten without allocating.
    pub fn put(&mut self, key: &str, rng: XoroshiroRandomSource) {
        match self.sequences.get_mut(key) {
            Some(slot) => *slot = rng,
            None => {
                self.sequences.insert(key.to_string(), rng);
            }
        }
        self.dirty = true;
    }

    /// `RandomSequences.reset(id, worldSeed[, salt, includeWorldSeed, includeSequenceId])`: a fresh
    /// sequence, with the defaults unless `explicit` is given.
    pub fn reset(&mut self, key: &str, world_seed: i64, explicit: Option<(i32, bool, bool)>) {
        let (salt, world, id) =
            explicit.unwrap_or((self.salt, self.include_world_seed, self.include_sequence_id));
        self.sequences.insert(key.to_string(), mc_random::named_sequence(key, world_seed, salt, world, id));
        self.dirty = true;
    }

    /// `RandomSequences.clear()`: drops every sequence, returning how many there were.
    pub fn clear(&mut self) -> usize {
        let count = self.sequences.len();
        self.sequences.clear();
        if count > 0 {
            self.dirty = true;
        }
        count
    }

    /// `RandomSequences.setSeedDefaults`.
    pub fn set_defaults(&mut self, salt: i32, include_world_seed: bool, include_sequence_id: bool) {
        self.salt = salt;
        self.include_world_seed = include_world_seed;
        self.include_sequence_id = include_sequence_id;
        self.dirty = true;
    }
}

/// `LootContext.Builder.create` (`LootContext`): the stream one loot draw uses. A table with a named
/// `random_sequence` takes that sequence (`RandomSequences.get`, copied out for the draw); otherwise the level random,
/// which `level_random` hands over. Pair with [`put_loot_stream`] once the draw is done.
///
/// The sequence key is borrowed from the caller, so a draw allocates nothing: one hash lookup here, one in
/// [`put_loot_stream`].
pub fn take_loot_stream<'k>(
    store: &mut RandomSequences,
    world_seed: i64,
    sequence: Option<&'k str>,
    level_random: impl FnOnce() -> mc_random::LegacyRandomSource,
) -> LootStream<'k> {
    match sequence {
        Some(key) => LootStream::Sequence(key, store.get(key, world_seed).clone()),
        None => LootStream::Level(level_random()),
    }
}

/// Writes back the stream [`take_loot_stream`] handed out: a named sequence goes back into `store` advanced by the
/// draw, the level random goes to `level_slot`.
pub fn put_loot_stream(
    store: &mut RandomSequences,
    stream: LootStream<'_>,
    level_slot: impl FnOnce(mc_random::LegacyRandomSource),
) {
    match stream {
        LootStream::Sequence(key, rng) => store.put(key, rng),
        LootStream::Level(rng) => level_slot(rng),
    }
}

// ---------------------------------------------------------------------------
// `data/minecraft/random_sequences.dat` (`RandomSequences.TYPE`)
// ---------------------------------------------------------------------------
//
// `RandomSequences.TYPE` has the id `minecraft:random_sequences`
// (`RandomSequences`), so the file is
// `<world>/data/minecraft/random_sequences.dat` (the SERVER-WIDE store,
// `MinecraftServer`). The codec is
// `{salt: int, include_world_seed: bool = true, include_sequence_id: bool =
// true, sequences: {<id>: {source: [lo, hi]}}}` where `source` is
// `Codec.LONG_STREAM` of the two `Xoroshiro128PlusPlus` words
// (`Xoroshiro128PlusPlus`).
//
// Without it a `/random reset` advanced stream resumed from its seed on every
// restart, so the "random" sequence repeated itself.

/// `data/minecraft/random_sequences.dat` relative to the world root.
pub const RANDOM_SEQUENCES_FILE: &str = "data/minecraft/random_sequences.dat";

impl RandomSequences {
    /// `SavedData.dirty` — written on autosave/shutdown/`/save-all` only.
    /// `RandomSequences.forAllSequences` (`RandomSequences`) key set, for
    /// `RandomCommand.suggestRandomSequence` (`RandomCommand`).
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.sequences.keys().cloned().collect();
        keys.sort();
        keys
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Mark the store clean after a successful write.
    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// `RandomSequences.CODEC` -> NBT.
    fn to_nbt(&self) -> Compound {
        let mut out = Compound::new();
        out.put_int("salt", self.salt);
        // `include_world_seed`/`include_sequence_id` are
        // `optionalFieldOf(.., true)` (`RandomSequences`): a value
        // equal to the default is omitted, and vanilla's own file has neither
        // key for a world whose defaults were never changed.
        if !self.include_world_seed {
            out.put_bool("include_world_seed", false);
        }
        if !self.include_sequence_id {
            out.put_bool("include_sequence_id", false);
        }
        let mut seqs = Compound::new();
        // Sorted so two saves of the same state are byte-identical
        // (vanilla's map order is a `HashMap`, but a stable file is free).
        let mut keys: Vec<&String> = self.sequences.keys().collect();
        keys.sort();
        for key in keys {
            let (lo, hi) = self.sequences[key].seed_words();
            let mut s = Compound::new();
            // `Codec.LONG_STREAM` of `[seedLo, seedHi]`.
            s.insert("source", Tag::LongArray(vec![lo, hi]));
            seqs.insert(key.clone(), Tag::Compound(s));
        }
        out.insert("sequences", Tag::Compound(seqs));
        out
    }

    /// NBT -> `RandomSequences` (a fresh store). Sequence entries without a
    /// usable `source` cannot round-trip (the store is marked dirty by the
    /// load and rewritten on the next save), so they are discarded with a
    /// warning instead of silently.
    fn from_nbt(data: &Compound) -> Self {
        let mut out = Self::default();
        if let Some(v) = data.get_int("salt") {
            out.salt = v;
        }
        if let Some(v) = data.get_bool("include_world_seed") {
            out.include_world_seed = v;
        }
        if let Some(v) = data.get_bool("include_sequence_id") {
            out.include_sequence_id = v;
        }
        if let Some(seqs) = data.get_compound("sequences") {
            let mut malformed = 0usize;
            for (key, value) in seqs.iter() {
                let Some(c) = value.as_compound() else {
                    malformed += 1;
                    continue;
                };
                let Some(&[lo, hi, ..]) = c.get_long_array("source") else {
                    malformed += 1;
                    continue;
                };
                out.sequences.insert(
                    key.to_string(),
                    XoroshiroRandomSource::from_lo_hi(lo, hi),
                );
            }
            if malformed > 0 {
                tracing::warn!(
                    "random_sequences: discarded {malformed} malformed sequence entries; they will be absent from the next save"
                );
            }
        }
        out
    }

    /// `SavedDataStorage.save` (`{data, DataVersion}`).
    pub fn save(&mut self, world_dir: &std::path::Path) {
        if !self.dirty {
            return;
        }
        let path = world_dir.join(RANDOM_SEQUENCES_FILE);
        let mut root = Compound::new();
        root.insert("data", Tag::Compound(self.to_nbt()));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        let bytes = match mc_nbt::write_gzip_named("", &root) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("random_sequences: encode failed: {e}");
                return;
            }
        };
        crate::fswriter::write_atomic(path, bytes, "random_sequences");
        self.dirty = false;
    }
}

/// `RandomSequences` `SavedDataStorage.get(TYPE)` at boot.
pub fn load_random_sequences(world_dir: &std::path::Path) -> RandomSequences {
    let path = world_dir.join(RANDOM_SEQUENCES_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!("random_sequences: {} unreadable; starting empty (the next save rewrites it): {e}", path.display());
            None
        }
    };
    let parsed = bytes.as_deref().and_then(|b| mc_nbt::read_gzip_named(b).ok());
    let mut store = match parsed {
        Some((_, root)) => root
            .get_compound("data")
            .map(RandomSequences::from_nbt)
            .unwrap_or_default(),
        None => {
            if bytes.is_some() {
                tracing::warn!("random_sequences: {} undecodable; starting empty (the next save rewrites it)", path.display());
            }
            RandomSequences::default()
        }
    };
    // `computeIfAbsent` -> `set` marks the instance dirty
    // (`SavedDataStorage`), so an empty store still writes once.
    store.dirty = true;
    store
}
