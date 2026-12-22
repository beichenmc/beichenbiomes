//! Jukebox block entity — port of
//! `JukeboxBlockEntity` and the
//! song timer `JukeboxSongPlayer` (26.2), with
//! the song math from `JukeboxSong`.
//!
//! Runtime state lives in [`World::jukeboxes`], the per-level BE list (the
//! beehive convention, `beehive.rs`), and persists through the chunk's stored
//! BE compound (`RecordItem` + `ticks_since_song_started`,
//! `JukeboxBlockEntity`). The level events 1010/1011, the record
//! `ItemEntity` and the neighbour pulse are host-side
//! (`beichen-server`'s `gameplay::jukebox`); this module owns the item slot,
//! the song timer and the NBT shape.

use rustc_hash::FxHashMap;
use std::sync::LazyLock;

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::items_nbt;
use crate::state::World;

/// `JukeboxSongPlayer.PLAY_EVENT_INTERVAL_TICKS` (`JukeboxSongPlayer`).
pub const PLAY_EVENT_INTERVAL_TICKS: i64 = 20;

/// `JukeboxSong.SONG_END_PADDING_TICKS` (`JukeboxSong`).
pub const SONG_END_PADDING_TICKS: i64 = 20;

/// `JukeboxSong` parsed off the `minecraft:jukebox_song` registry entry's
/// network SNBT (`length_in_seconds`, `JukeboxSong`).
#[derive(Clone, Copy, Debug)]
pub struct Song {
    /// `JukeboxSong.lengthInTicks` (`JukeboxSong`):
    /// `Mth.ceil(length_in_seconds * 20.0F)`.
    pub length_in_ticks: i64,
    /// `JukeboxSong.comparatorOutput` (`JukeboxSong`, `comparator_output` 0..=15).
    pub comparator_output: i32,
}

impl Song {
    /// `JukeboxSong.hasFinished` (`JukeboxSong`):
    /// `ticksElapsed >= lengthInTicks() + 20`.
    pub fn has_finished(&self, ticks_elapsed: i64) -> bool {
        ticks_elapsed >= self.length_in_ticks + SONG_END_PADDING_TICKS
    }
}

/// Every `minecraft:jukebox_song` registry entry (26.2 ships 22 discs) keyed
/// by song id — built once from `mc_data::synced`.
static SONGS: LazyLock<FxHashMap<&'static str, Song>> = LazyLock::new(|| {
    let mut out = FxHashMap::default();
    let Some(reg) = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:jukebox_song") else {
        return out;
    };
    for (name, data) in reg.entries.iter().zip(reg.data.iter()) {
        let Ok(tag) = mc_nbt::snbt::parse_compound(data) else {
            continue;
        };
        // `length_in_seconds:71.0f` — `ExtraCodecs.POSITIVE_FLOAT`
        // (`JukeboxSong`).
        let seconds = tag.get("length_in_seconds").and_then(tag_f64).unwrap_or(0.0) as f32;
        let comparator_output = tag.get("comparator_output").and_then(tag_f64).unwrap_or(0.0) as i32;
        out.insert(*name, Song { length_in_ticks: (seconds * 20.0).ceil() as i64, comparator_output });
    }
    out
});

fn tag_f64(t: &Tag) -> Option<f64> {
    match t {
        Tag::Float(v) => Some(*v as f64),
        Tag::Double(v) => Some(*v),
        Tag::Int(v) => Some(*v as f64),
        Tag::Short(v) => Some(*v as f64),
        Tag::Long(v) => Some(*v as f64),
        _ => None,
    }
}

/// The `minecraft:jukebox_song` entry for `song` (e.g. `"minecraft:11"`).
pub fn song(name: &str) -> Option<Song> {
    SONGS.get(name).copied()
}

/// `JukeboxPlayable`'s song holder on an item — `JukeboxSong.fromStack`
/// (`JukeboxSong`) over the item's default
/// `minecraft:jukebox_playable` component (a `RegistryFixedCodec` holder
/// string in `components_snbt`, `JukeboxPlayable`). The typed
/// `DataComponent` patch in `mc-protocol` has no `jukebox_playable` variant,
/// so per-stack overrides of the component are not read (documented
/// omission).
pub fn song_of_item(item: Item) -> Option<String> {
    let snbt = item.components_snbt()?;
    let tag = mc_nbt::snbt::parse(snbt).ok()?;
    match tag {
        Tag::Compound(c) => match c.get("minecraft:jukebox_playable") {
            Some(Tag::String(s)) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// `JukeboxSongPlayer` (`JukeboxSongPlayer`) — the song timer.
#[derive(Clone, Debug, Default)]
pub struct SongPlayer {
    /// `JukeboxSongPlayer.song`.
    song: Option<String>,
    /// `JukeboxSongPlayer.ticksSinceSongStarted`.
    ticks_since_song_started: i64,
}

/// What the host owes a [`SongPlayer`] call: the level events and game
/// events the world crate cannot broadcast. (`JUKEBOX_PLAY`,
/// `JUKEBOX_STOP_PLAY`, `BLOCK_CHANGE` are posted by the host from these
/// flags — `gameplay::jukebox::apply_fx`/`apply_set_item`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fx {
    /// `level.levelEvent(null, 1010, pos, songId)` (`JukeboxSongPlayer`)
    /// — the song's `minecraft:jukebox_song` registry id.
    pub play_event: Option<u16>,
    /// `level.levelEvent(1011, pos, 0)`.
    pub stop_event: bool,
    /// `spawnMusicParticles` — the NOTE particle burst.
    pub music_particles: bool,
}

impl SongPlayer {
    /// `JukeboxSongPlayer.isPlaying`.
    pub fn is_playing(&self) -> bool {
        self.song.is_some()
    }

    /// `JukeboxSongPlayer.getTicksSinceSongStarted`.
    pub fn ticks_since_song_started(&self) -> i64 {
        self.ticks_since_song_started
    }

    /// The playing song id, if any.
    pub fn song_id(&self) -> Option<&str> {
        self.song.as_deref()
    }

    /// `JukeboxSongPlayer.setSongWithoutPlaying`: a song that has
    /// already finished is not resumed.
    pub fn set_song_without_playing(&mut self, song_id: &str, ticks_since_song_started: i64) {
        if !song(song_id).is_some_and(|s| s.has_finished(ticks_since_song_started)) {
            self.song = Some(song_id.to_string());
            self.ticks_since_song_started = ticks_since_song_started;
        }
    }

    /// `JukeboxSongPlayer.play`: song set, timer zeroed, then the
    /// 1010 level event. Returns the event payload (`fx.play_event`).
    pub fn play(&mut self, song_id: &str) -> Fx {
        self.song = Some(song_id.to_string());
        self.ticks_since_song_started = 0;
        Fx {
            play_event: mc_data::synced::entry_id("minecraft:jukebox_song", song_id),
            stop_event: false,
            music_particles: false,
        }
    }

    /// `JukeboxSongPlayer.stop`: fires only when a song was
    /// playing (1011 + the `JUKEBOX_STOP_PLAY` game event).
    pub fn stop(&mut self) -> Fx {
        let mut fx = Fx::default();
        if self.song.is_some() {
            self.song = None;
            self.ticks_since_song_started = 0;
            fx.stop_event = true;
        }
        fx
    }

    /// `JukeboxSongPlayer.tick`: a finished song stops; otherwise
    /// the 20-tick `JUKEBOX_PLAY` + NOTE particles pulse
    /// (`shouldEmitJukeboxPlayingEvent`) and the timer advances.
    pub fn tick(&mut self) -> Fx {
        let mut fx = Fx::default();
        let Some(id) = self.song.clone() else {
            return fx;
        };
        if song(&id).is_some_and(|s| s.has_finished(self.ticks_since_song_started)) {
            return self.stop();
        }
        if self.ticks_since_song_started % PLAY_EVENT_INTERVAL_TICKS == 0 {
            fx.music_particles = true;
        }
        self.ticks_since_song_started += 1;
        fx
    }
}

/// [`Jukebox::set_the_item`] outcome (`JukeboxBlockEntity.setTheItem`,
/// + `notifyItemChangedInJukebox`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetItemFx {
    /// `JukeboxBlock.HAS_RECORD` — `wasInserted`.
    pub has_record: bool,
    /// `JukeboxSongPlayer.play` payload.
    pub play: Fx,
    /// `JukeboxSongPlayer.stop` payload.
    pub stop: Fx,
}

/// `JukeboxBlockEntity` runtime state (`item` + `jukeboxSongPlayer`).
#[derive(Clone, Debug)]
pub struct Jukebox {
    /// `JukeboxBlockEntity.item` — the `RecordItem` slot (max stack
    /// size 1).
    pub item: ItemStack,
    /// `JukeboxBlockEntity.jukeboxSongPlayer`.
    pub player: SongPlayer,
}

impl Default for Jukebox {
    fn default() -> Self {
        Self {
            item: ItemStack {
                item: Item::AIR,
                count: 0,
                patch: Default::default(),
            },
            player: SongPlayer::default(),
        }
    }
}

impl Jukebox {
    pub fn empty() -> Self {
        Self::default()
    }

    /// `loadAdditional`: the `RecordItem` stack plus
    /// `ticks_since_song_started`, resumed via `setSongWithoutPlaying`
    /// . The live-reload stop branch compares against
    /// the previous item, which a fresh load never has.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut jb = Self::empty();
        if let Some(compound) = tag.get_compound("RecordItem") {
            if let Some(stack) = items_nbt::stack_from_nbt(compound) {
                jb.item = stack;
            }
        }
        let ticks = tag.get("ticks_since_song_started").and_then(tag_f64).map(|v| v as i64);
        if let Some(ticks) = ticks {
            if let Some(song_id) = song_of_item(jb.item.item) {
                jb.player.set_song_without_playing(&song_id, ticks);
            }
        }
        jb
    }

    /// `saveAdditional`: `RecordItem` while the slot is filled and
    /// `ticks_since_song_started` while a song is loaded.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        if !self.item.is_empty() {
            tag.insert("RecordItem", Tag::Compound(items_nbt::stack_to_nbt(&self.item)));
        }
        if self.player.is_playing() {
            tag.insert(
                "ticks_since_song_started",
                Tag::Long(self.player.ticks_since_song_started()),
            );
        }
        tag
    }

    /// `JukeboxBlockEntity.setTheItem` — the record swap. The
    /// `gameEvent(BLOCK_CHANGE)` half of `notifyItemChangedInJukebox`
    ///  is posted by the host from the [`SetItemFx`]
    /// (`gameplay::jukebox::apply_set_item`).
    pub fn set_the_item(&mut self, item: ItemStack) -> SetItemFx {
        self.item = item;
        let item_was_inserted = !self.item.is_empty();
        let song_id = song_of_item(self.item.item);
        let mut fx = SetItemFx {
            has_record: item_was_inserted,
            play: Fx::default(),
            stop: Fx::default(),
        };
        match (item_was_inserted, song_id) {
            (true, Some(song_id)) => fx.play = self.player.play(&song_id),
            _ => fx.stop = self.player.stop(),
        }
        fx
    }

    /// `JukeboxBlockEntity.popOutTheItem` minus the `ItemEntity`
    /// spawn and the `onSongChanged` pulse: takes the record out through
    /// `removeTheItem` (`ContainerSingleItem` → `setTheItem(EMPTY)`,
    /// ) and hands the popped stack plus the state-change effects
    /// back to the host.
    pub fn pop_out_the_item(&mut self) -> Option<(ItemStack, SetItemFx)> {
        if self.item.is_empty() {
            return None;
        }
        let popped = self.item.clone();
        let fx = self.set_the_item(ItemStack {
            item: Item::AIR,
            count: 0,
            patch: Default::default(),
        });
        Some((popped, fx))
    }
}

/// Write the `RecordItem` + `ticks_since_song_started` pair into the chunk BE
/// compound (`saveAdditional`, `JukeboxBlockEntity`).
pub fn persist(world: &mut World, pos: BlockPos, jb: &Jukebox, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    let saved = jb.to_nbt();
    match saved.get_compound("RecordItem") {
        Some(item) => {
            tag.insert("RecordItem", Tag::Compound(item.clone()));
        }
        None => {
            tag.remove("RecordItem");
        }
    }
    match saved.get("ticks_since_song_started") {
        Some(t) => {
            tag.insert("ticks_since_song_started", t.clone());
        }
        None => {
            tag.remove("ticks_since_song_started");
        }
    }
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the jukebox BE at `pos` if missing, loading from NBT.
    pub fn ensure_jukebox(&mut self, pos: BlockPos) {
        if self.jukeboxes.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let jb = self.block_entity(pos).map(Jukebox::from_nbt).unwrap_or_else(Jukebox::empty);
        self.jukeboxes.push((pos, jb));
    }

    pub fn remove_jukebox(&mut self, pos: BlockPos) {
        self.jukeboxes.retain(|(p, _)| *p != pos);
    }

    pub fn jukebox(&self, pos: BlockPos) -> Option<&Jukebox> {
        self.jukeboxes.iter().find(|(p, _)| *p == pos).map(|(_, j)| j)
    }

    pub fn jukebox_mut(&mut self, pos: BlockPos) -> Option<&mut Jukebox> {
        self.wake_hoppers_near(pos);
        self.jukeboxes.iter_mut().find(|(p, _)| *p == pos).map(|(_, j)| j)
    }

    /// Scan a freshly loaded chunk for jukebox BEs.
    pub fn register_jukeboxes_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(id, "minecraft:jukebox" | "jukebox")
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.jukeboxes.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.jukeboxes.push((p, Jukebox::from_nbt(&tag)));
        }
    }

    /// Persist + drop jukebox BEs whose chunk is about to unload.
    pub fn unload_jukeboxes_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, Jukebox, String)> = self
            .jukeboxes
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, j)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, j.clone(), id)
            })
            .collect();
        for (p, j, id) in &going {
            persist(self, *p, j, id);
        }
        self.jukeboxes
            .retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}
